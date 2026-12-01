//! 从宿主请求与当前分支日记恢复崩溃排错副本约束。

use dmc_core::{AppCore, DmcError, DmcResult};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::types::RepairAwareTurnRequest;
use super::AiWorkbench;
use crate::cards::{AiCard, BlueprintCard, CloneDiffCard, FeedbackReply};
#[cfg(test)]
use crate::diary::ToolResultStatus;
use crate::diary::{DiaryEvent, SessionScope};
use crate::diary_resume::ResumedSession;
#[cfg(test)]
use crate::llm_sse::StreamToolCall;
use crate::scheduler::{feedback, CrashRepair};
use crate::undo::{execute_turn_undo, TurnSnapshotRefRecord, TurnUndoOutcome};

impl AiWorkbench {
    /// 持锁复核并撤回一段连续的正式实例写入。
    pub async fn undo_turn(
        &self,
        turn_ref: &mut TurnSnapshotRefRecord,
    ) -> DmcResult<TurnUndoOutcome> {
        execute_turn_undo(&self.core, turn_ref).await
    }

    /// 对比副本并重新评估玩家勾选后的试跑验证状态。
    pub async fn evaluate_clone_diff_card(
        &self,
        clone_id: &str,
        selected_paths: Option<&[String]>,
    ) -> DmcResult<CloneDiffCard> {
        let mut card = CloneDiffCard::new(self.core.diff_instance_clone(clone_id).await?);
        card.selection = card.evaluate_selection(selected_paths);
        Ok(card)
    }

    /// 在打开的会话中请求玩家确认整合包蓝图。
    pub async fn confirm_blueprint(
        &self,
        session: &mut ResumedSession,
        turn_id: &str,
        blueprint: BlueprintCard,
        cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let Some(DiaryEvent::SessionMeta { session_id, .. }) = session.events.first() else {
            return Err(DmcError::invalid_params("会话封面缺失"));
        };
        let req = feedback::make_request(session_id, turn_id, AiCard::Blueprint(blueprint));
        let reply = feedback::request(
            &self.core,
            &Mutex::new(&mut session.diary),
            self.feedback.as_ref(),
            req,
            &cancel,
        )
        .await;
        session.refresh_events()?;
        reply
    }
}

/// 从本轮意图或当前会话分支的历史恢复持续生效的排错保护。
pub(super) fn repair_context(
    core: &AppCore,
    turn: &RepairAwareTurnRequest,
    events: &[DiaryEvent],
) -> DmcResult<Option<CrashRepair>> {
    let request = &turn.request;
    let prior = historical_repair(events);
    if !turn.repair_mode && request.attached_run_id.is_none() && prior.is_none() {
        return Ok(None);
    }
    let lookup_run = |id: &str| -> DmcResult<Option<String>> {
        dmc_core::storage::validate_id(id)?;
        Ok(core.db()?.get_run(id)?.map(|run| run.instance_id))
    };
    let attached = request
        .attached_run_id
        .as_deref()
        .map(lookup_run)
        .transpose()?
        .flatten();
    let instance_id = match &request.scope {
        SessionScope::Instance { instance_id } => {
            if attached.as_ref().is_some_and(|id| id != instance_id) {
                return Err(DmcError::sandbox_violation(
                    "附带的运行记录不属于当前实例。",
                ));
            }
            Some(instance_id.clone())
        }
        SessionScope::Global => {
            let target = match (attached, prior) {
                (Some(instance), _) => Some(instance),
                (_, Some(RepairTarget::Instance(id))) => Some(id.to_owned()),
                (_, Some(RepairTarget::Run(id))) => lookup_run(id)?,
                _ => None,
            };
            if turn.repair_mode && target.is_none() {
                return Err(DmcError::invalid_params(
                    "全局会话排错需要可识别的目标版本。",
                ));
            }
            target
        }
    };
    let clone_ids = super::branch_clones(events)
        .into_iter()
        .filter(|(_, source)| instance_id.as_ref() == Some(source))
        .map(|(id, _)| id)
        .collect();
    Ok(Some(CrashRepair {
        instance_id,
        clone_ids,
    }))
}

enum RepairTarget<'a> {
    Instance(&'a str),
    Run(&'a str),
    Unknown,
}

/// A retry forks immediately before the user input, so the host marker itself must retain
/// the guard. Legacy diaries may only have the associated run recorded on the input.
fn historical_repair(events: &[DiaryEvent]) -> Option<RepairTarget<'_>> {
    let mut prior = None;
    let mut marked_turn = None;
    for event in events {
        match event {
            DiaryEvent::RepairModeEnabled {
                instance_id,
                turn_id,
                ..
            } => {
                marked_turn = Some(turn_id);
                prior = Some(
                    instance_id
                        .as_deref()
                        .map_or(RepairTarget::Unknown, RepairTarget::Instance),
                );
            }
            DiaryEvent::UserInput {
                turn_id,
                attached_run_id: Some(run),
                ..
            } if marked_turn != Some(turn_id)
                || !matches!(prior, Some(RepairTarget::Instance(_))) =>
            {
                prior = Some(RepairTarget::Run(run));
            }
            _ => {}
        }
    }
    prior
}

/// 构造任务轮数上限或连续无进展熔断交互卡。
pub(super) fn circuit_breaker_card(
    reason: crate::compaction::LoopStopReason,
) -> crate::cards::AiCard {
    let is_limit = reason == crate::compaction::LoopStopReason::SoftTurnLimit;
    crate::cards::AiCard::CircuitBreaker(crate::cards::CircuitBreakerCard {
        message: if is_limit {
            "本轮工具批次或调用次数已达预算，请选择继续或总结。"
        } else {
            "连续四轮出现相同工具错误或二分试跑没有进展，已暂停操作。"
        }
        .into(),
        extra_turns: is_limit.then_some(30),
    })
}

#[cfg(test)]
#[path = "../tests/workflow.rs"]
mod tests;
