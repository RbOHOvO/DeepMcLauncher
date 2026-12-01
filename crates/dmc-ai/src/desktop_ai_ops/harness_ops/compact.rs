//! 在会话维护守卫内压缩闭合历史，复用冻结前缀并持久化检查点。

use std::sync::Arc;

use dmc_core::storage::validate_id;
use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::compaction::KEEP_RECENT_USER_TURNS;
use crate::desktop_ai_ops::sessions::acquire_session_op;
use crate::desktop_bridge::{DesktopBridge, SessionOpState};
use crate::desktop_schema::AiSessionCompactParams;
use crate::diary::DiaryEvent;
use crate::diary_resume::ResumedSession;
use crate::AiWorkbench;

pub(in crate::desktop_ai_ops) async fn session_compact(
    bridge: &DesktopBridge,
    params: AiSessionCompactParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    validate_id(&params.session_id)?;
    let op_guard = acquire_session_op(bridge, &params.session_id, SessionOpState::Maintenance)?;
    let workbench = Arc::clone(&bridge.workbench);
    let core = Arc::clone(&bridge.core);
    let cancel = cancel.child_token();
    let waiter = cancel.clone().drop_guard();
    let joined = tokio::spawn(async move {
        let _op_guard = op_guard;
        compact_session(workbench, core, params, cancel).await
    })
    .await;
    waiter.disarm();
    joined.map_err(|_| DmcError::internal("会话压缩任务异常结束"))?
}

async fn compact_session(
    workbench: Arc<AiWorkbench>,
    core: Arc<AppCore>,
    params: AiSessionCompactParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    let keep = params
        .keep_recent_turns
        .unwrap_or(KEEP_RECENT_USER_TURNS)
        .max(1);
    let (scope, id) = (params.scope.clone(), params.session_id.clone());
    let opener = Arc::clone(&workbench);
    let session = crate::blocking::run(move || opener.open_session(&scope, &id)).await?;
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消上下文压缩。"));
    }
    let event_count = session.events.len();
    let (mut session, checkpoint) =
        prepare_checkpoint(workbench, core, session, &params, keep, &cancel).await?;
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消上下文压缩。"));
    }
    let Some(checkpoint) = checkpoint else {
        return Ok(json!({
            "session_id": params.session_id,
            "compacted": false,
            "event_count": event_count,
            "message": "当前可压缩的历史轮次不足（至少需多于保留轮次）。"
        }));
    };
    let summary_card = crate::blocking::run(move || {
        let (_, record) = session.diary.append_record(&checkpoint)?;
        session.diary.sync_data()?;
        let _: DiaryEvent = serde_json::from_value(record)?;
        Ok(match checkpoint {
            DiaryEvent::Compaction { summary_card, .. } => Some(summary_card),
            _ => None,
        })
    })
    .await?;
    Ok(json!({
        "session_id": params.session_id,
        "compacted": true,
        "event_count": event_count + 1,
        "summary_card": summary_card,
        "message": "已完成上下文压缩并写入检查点。"
    }))
}

async fn prepare_checkpoint(
    workbench: Arc<AiWorkbench>,
    core: Arc<AppCore>,
    mut session: ResumedSession,
    params: &AiSessionCompactParams,
    keep: usize,
    cancel: &CancellationToken,
) -> DmcResult<(ResumedSession, Option<DiaryEvent>)> {
    let scope = params.scope.clone();
    if let Some((profile, key)) =
        checkpoint_profile(&core, &session.events, params.profile_id.as_deref()).await
    {
        // Move the writer into the blocking task so prompt replay can borrow even a long diary.
        let reader = Arc::clone(&workbench);
        let prompt_scope = scope.clone();
        let (returned, prompt) = crate::blocking::run(move || {
            let prompt = reader.freeze_prompt_readonly(&prompt_scope, &session.events);
            Ok((session, prompt))
        })
        .await?;
        session = returned;
        if let (Ok(prompt), Ok(client)) = (prompt, workbench.shared_llm_client().await) {
            let checkpoint = crate::runtime::compact_with_prefix_replay(
                &core,
                &client,
                &profile,
                key.as_ref(),
                &prompt,
                &params.session_id,
                "compact_manual",
                &session.events,
                &scope,
                keep,
                crate::ReasoningEffort::Auto,
                cancel,
            )
            .await?;
            return Ok((session, checkpoint));
        }
    }
    let events = std::mem::take(&mut session.events);
    let checkpoint =
        crate::blocking::run(move || crate::runtime::compact_now(&core, &events, &scope, keep))
            .await?;
    Ok((session, checkpoint))
}

/// Resolve exactly one profile before constructing any network request.
async fn checkpoint_profile(
    core: &AppCore,
    events: &[DiaryEvent],
    requested: Option<&str>,
) -> Option<(dmc_core::AiProfileMeta, Option<dmc_core::RedactedSecret>)> {
    // A crash or a fork can cut the diary between selection and UserInput.
    // Only a selection committed to its matching turn can change the history's destination.
    let mut pending = None;
    let mut recorded = None;
    for event in events {
        match event {
            DiaryEvent::TurnProfileSelected {
                turn_id,
                profile_id,
            } => {
                pending = Some((turn_id, profile_id.as_str()));
            }
            DiaryEvent::UserInput { turn_id, .. } => {
                if let Some((_, id)) = pending.take().filter(|(turn, _)| *turn == turn_id) {
                    recorded = Some(id);
                }
            }
            _ => {}
        }
    }
    let profile_id = requested.or(recorded);
    crate::profile_credentials::active_profile(core, profile_id)
        .await
        .ok()
}

#[cfg(test)]
mod tests;
