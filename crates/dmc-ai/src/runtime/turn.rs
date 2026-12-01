//! 执行玩家的一轮对话，依次准备请求、结账工具批次，并在撤权或无进展时停止。

mod model;
mod tools;

use dmc_core::{DmcResult, ErrorCode};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use self::model::{ModelStep, ReplyHistory, TurnModel};
use self::tools::{AfterBatch, TurnTools};
use super::{memory, types, workflow, AiWorkbench, HarnessMode, RunTurnOutcome, RunTurnStatus};
use crate::diary::{now, DiaryEvent, FeedbackDecision, SessionDiary};
use crate::llm::ChatTurn;
use crate::scheduler::feedback;
use crate::undo::TurnUndoTracker;

impl AiWorkbench {
    /// 在拥有会话登记的任务内执行并完整结账。
    pub(crate) async fn run_turn(
        &self,
        request: types::RepairAwareTurnRequest,
        cancel: CancellationToken,
    ) -> DmcResult<RunTurnOutcome> {
        let req = &request.request;
        let (profile, key) =
            crate::profile_credentials::active_profile(&self.core, req.profile_id.as_deref())
                .await?;
        let session = self
            .open_with_host_async(&req.scope, &req.session_id, req.host_summary.as_ref())
            .await?;
        let repair = workflow::repair_context(&self.core, &request, &session.events)?;
        let types::RepairAwareTurnRequest {
            request: mut req,
            preset,
            ..
        } = request;
        let (prompt, mut session) = self
            .freeze_prompt_for_turn_async(&req.scope, req.host_summary.as_ref(), session)
            .await?;
        let turn_scheduler = self.scheduler.with_tools(prompt.frozen_tools().clone());
        let client = self.shared_llm_client().await?;
        let turn_id = format!("turn_{}", Ulid::new());
        self.journal_input(
            &mut session.diary,
            &turn_id,
            &mut req,
            &profile.id,
            repair.as_ref(),
            preset,
        )
        .await?;
        let model = TurnModel {
            core: &self.core,
            profile,
            key,
            client,
            prompt,
            scope: &req.scope,
            effort: req.effort,
            cancel: &cancel,
        };
        let mut tools = TurnTools {
            workbench: self,
            session_id: &req.session_id,
            turn_id: &turn_id,
            mode: req.mode,
            scheduler: turn_scheduler,
            guard: Default::default(),
            tracker: TurnUndoTracker::new(&turn_id),
            repair,
            cancel: &cancel,
        };
        let (history, status) = run_generation(&mut session, &model, &mut tools).await?;
        Ok(RunTurnOutcome {
            turn_snapshot_refs: tools.tracker.anchors().cloned().collect(),
            turn_id,
            status,
            text: history.text,
            usage: history.usage,
        })
    }

    async fn journal_input(
        &self,
        diary: &mut SessionDiary,
        turn_id: &str,
        req: &mut types::RunTurnRequest,
        profile_id: &str,
        repair: Option<&crate::scheduler::CrashRepair>,
        preset: Option<crate::presets::StoredPreset>,
    ) -> DmcResult<()> {
        let saved_images = if req.images.is_empty() {
            Vec::new()
        } else {
            let paths = self.core.paths()?.clone();
            let sid = req.session_id.clone();
            let raw_images = std::mem::take(&mut req.images);
            crate::blocking::run(move || {
                crate::image_store::save_session_images(&paths, &sid, &raw_images)
            })
            .await?
        };
        let created_at = now();
        diary.append(&DiaryEvent::TurnProfileSelected {
            turn_id: turn_id.into(),
            profile_id: profile_id.into(),
        })?;
        if let Some(repair) = repair {
            diary.append(&DiaryEvent::RepairModeEnabled {
                instance_id: repair.instance_id.clone(),
                turn_id: turn_id.to_owned(),
                created_at,
            })?;
        }
        if let Some(preset) = preset {
            diary.append(&preset.activation(turn_id))?;
        }
        diary.append(&DiaryEvent::UserInput {
            turn_id: turn_id.to_owned(),
            text: std::mem::take(&mut req.text),
            attached_run_id: req.attached_run_id.take(),
            mode: (req.mode != HarnessMode::Default).then_some(req.mode),
            images: saved_images,
            created_at,
        })?;
        Ok(())
    }
}

async fn run_generation(
    session: &mut crate::diary_resume::ResumedSession,
    model: &TurnModel<'_>,
    tools: &mut TurnTools<'_>,
) -> DmcResult<(ReplyHistory, RunTurnStatus)> {
    let mut history = ReplyHistory {
        last_prompt_tokens: memory::latest_prompt_tokens(&session.events),
        ..Default::default()
    };
    let status = generate(session, model, tools, &mut history)
        .await
        .inspect_err(|error| {
            if error.code != ErrorCode::Cancelled {
                feedback::record_turn_error(
                    model.core,
                    &mut session.diary,
                    tools.session_id,
                    tools.turn_id,
                    error,
                );
            }
        })?;
    Ok((history, status))
}

async fn generate(
    session: &mut crate::diary_resume::ResumedSession,
    model: &TurnModel<'_>,
    tools: &mut TurnTools<'_>,
    history: &mut ReplyHistory,
) -> DmcResult<RunTurnStatus> {
    let turn_id = tools.turn_id;
    let mut facts = super::repair_facts::RepairFacts::default();
    let mut summary_only = false;
    loop {
        if model.cancel.is_cancelled() {
            return record_cancellation(&mut session.diary, turn_id);
        }
        session.refresh_events()?;
        facts.refresh_verified(&session.events, session.diary.history_revision);
        if let Some(repair) = &mut tools.repair {
            repair.clone_ids = facts.owned_ids(repair.instance_id.as_deref());
        }
        let live = facts.live_tail(model.core, tools.session_id).await;
        let progress = model::progress(&session.events, live, summary_only);
        let turn = ChatTurn {
            session_id: tools.session_id,
            turn_id,
            diary_events: &session.events,
            goal_progress: progress.as_deref(),
        };
        let calls = match model
            .next_step(&turn, summary_only, history.last_prompt_tokens)
            .await?
        {
            ModelStep::Checkpoint(checkpoint) => {
                session.diary.append(&checkpoint)?;
                history.last_prompt_tokens = None;
                continue;
            }
            ModelStep::Cancelled => return record_cancellation(&mut session.diary, turn_id),
            ModelStep::Reply(completion, duration) => {
                history.record(&mut session.diary, turn_id, completion, duration)?
            }
        };
        if let Some(status) = history.incomplete {
            return Ok(status);
        }
        if summary_only {
            return Ok(RunTurnStatus::StoppedTurnLimit);
        }
        if calls.is_empty() {
            return Ok(RunTurnStatus::Completed);
        }
        match tools.dispatch(&calls, &mut session.diary).await? {
            AfterBatch::Continue => {}
            AfterBatch::Summarize => summary_only = true,
            AfterBatch::Stop(status) => return Ok(status),
        }
    }
}

fn record_cancellation(diary: &mut SessionDiary, turn_id: &str) -> DmcResult<RunTurnStatus> {
    feedback::record_batch_stop(diary, turn_id, FeedbackDecision::Cancelled)?;
    Ok(RunTurnStatus::Cancelled)
}
