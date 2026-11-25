//! 桌面端会话生命周期、流式消息与取消守卫、连续修订撤回及副本 Diff 勾选评估实现。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use dmc_core::security::resolve_in_sandbox;
use dmc_core::storage::validate_id;
use dmc_core::{DmcError, DmcResult, SandboxAccessMode};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::*;
use crate::diary::{DiaryEvent, SessionScope};
use crate::runtime::RunTurnRequest;
use crate::undo::evaluate_can_undo;

struct ActiveTurnGuard {
    map: Arc<StdMutex<BTreeMap<String, CancellationToken>>>,
    session_id: String,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.session_id);
    }
}

fn scope_sessions_dir(bridge: &DesktopBridge, scope: &SessionScope) -> DmcResult<PathBuf> {
    let paths = bridge.core.paths()?;
    let (root, rel) = match scope {
        SessionScope::Global => (&paths.app_dir, "global_sessions".to_owned()),
        SessionScope::Instance { instance_id } => {
            validate_id(instance_id)?;
            (
                &paths.data_root,
                format!("instances/{instance_id}/.dmc/sessions"),
            )
        }
    };
    let physical = resolve_in_sandbox(root, &rel, SandboxAccessMode::CoreInternal)?;
    if root.canonicalize()?.join(&rel) != physical {
        return Err(DmcError::sandbox_violation("会话目录包含符号链接别名"));
    }
    Ok(physical)
}

/// 按作用域列出会话摘要。
pub(super) async fn session_list(
    bridge: &DesktopBridge,
    p: AiSessionListParams,
) -> DmcResult<Value> {
    let bridge = bridge.clone();
    let items = crate::blocking::run(move || {
        let dir = scope_sessions_dir(&bridge, &p.scope)?;
        bridge.summaries.list(&dir, &p.scope)
    })
    .await?;
    Ok(json!({ "sessions": items }))
}

/// 打开会话并返回最新撤回状态。
pub(super) async fn session_open(
    bridge: &DesktopBridge,
    p: AiSessionOpenParams,
) -> DmcResult<Value> {
    let id = match p
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(existing) => {
            validate_id(existing)?;
            existing.to_owned()
        }
        None => format!("ses_{}", Ulid::new()),
    };
    let mut resumed = bridge
        .workbench
        .open_with_host_async(&p.scope, &id, p.host_summary.as_ref())
        .await?;
    let latest = resumed
        .events
        .iter()
        .enumerate()
        .rev()
        .find_map(|(seq, event)| match event {
            DiaryEvent::TurnSnapshotRef(anchor) => Some((seq, anchor.clone())),
            _ => None,
        });
    let mut can_undo = false;
    let mut latest_ref = None;
    if let Some((seq, mut anchor)) = latest {
        if !anchor.interrupted_by_external_write && is_local_turn(&resumed.events, seq) {
            match evaluate_can_undo(&bridge.core, &anchor).await {
                Ok(true) => can_undo = true,
                Ok(false) => {
                    anchor.interrupted_by_external_write = true;
                    let event = DiaryEvent::TurnSnapshotRef(anchor.clone());
                    resumed = crate::blocking::run(move || {
                        let (_, record) = resumed.diary.append_record(&event)?;
                        resumed.diary.sync_data()?;
                        resumed.events.push(serde_json::from_value(record)?);
                        Ok(resumed)
                    })
                    .await?;
                }
                Err(_) => {}
            }
        }
        latest_ref = Some(anchor);
    }
    Ok(json!({
        "session_id": id,
        "scope": p.scope,
        "events": resumed.events,
        "latest_turn_snapshot_ref": latest_ref,
        "can_undo": can_undo,
    }))
}

/// 从已保存的历史节点创建分支。
pub(super) async fn session_fork(
    bridge: &DesktopBridge,
    p: AiSessionForkParams,
) -> DmcResult<Value> {
    validate_id(&p.source_session_id)?;
    let new_id = match p
        .new_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            validate_id(id)?;
            id.to_owned()
        }
        None => format!("ses_{}", Ulid::new()),
    };
    let forked = bridge
        .workbench
        .fork_session(&p.scope, &p.source_session_id, p.from_seq, &new_id)
        .await?;
    let events = forked.events;
    drop(forked.diary);
    Ok(json!({
        "session_id": new_id,
        "scope": p.scope,
        "source_session_id": p.source_session_id,
        "from_seq": p.from_seq,
        "events": events,
    }))
}

/// 登记工作台轮次并等待其结账。
pub(super) async fn send_message(
    bridge: &DesktopBridge,
    p: AiSendMessageParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    if p.text.trim().is_empty() {
        return Err(DmcError::invalid_params("发送消息内容不能为空"));
    }
    let turn_cancel = cancel.child_token();
    {
        let mut active = bridge
            .active_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&p.session_id) {
            return Err(DmcError::instance_busy("该会话已有正在执行的轮次"));
        }
        active.insert(p.session_id.clone(), turn_cancel.clone());
    }
    let active = ActiveTurnGuard {
        map: Arc::clone(&bridge.active_turns),
        session_id: p.session_id.clone(),
    };
    let req = RunTurnRequest {
        session_id: p.session_id,
        scope: p.scope,
        text: p.text,
        attached_run_id: p.attached_run_id,
        profile_id: p.profile_id,
        host_summary: p.host_summary,
    };
    let workbench = Arc::clone(&bridge.workbench);
    let outcome = await_turn(active, turn_cancel.clone(), async move {
        workbench.run_turn(req, turn_cancel).await
    })
    .await?;
    Ok(serde_json::to_value(outcome)?)
}

async fn await_turn<T: Send + 'static>(
    active: ActiveTurnGuard,
    cancel: CancellationToken,
    turn: impl std::future::Future<Output = DmcResult<T>> + Send + 'static,
) -> DmcResult<T> {
    let waiter = cancel.drop_guard();
    let result = tokio::spawn(async move {
        let _active = active;
        turn.await
    })
    .await;
    waiter.disarm();
    result.map_err(|_| DmcError::internal("工作台任务异常结束"))?
}

#[cfg(test)]
#[path = "../tests/active_turn.rs"]
mod tests;

/// 取消该会话正在执行的轮次。
pub(super) async fn cancel_session(bridge: &DesktopBridge, p: AiCancelParams) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    let cancelled = if let Some(token) = bridge
        .active_turns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&p.session_id)
    {
        token.cancel();
        true
    } else {
        false
    };
    Ok(json!({ "session_id": p.session_id, "cancelled": cancelled }))
}

/// 从锁定的日记查找权威锚点并执行撤回。
pub(super) async fn undo_turn(bridge: &DesktopBridge, p: AiUndoTurnParams) -> DmcResult<Value> {
    validate_id(&p.turn_id)?;
    validate_id(&p.instance_id)?;
    let workbench = Arc::clone(&bridge.workbench);
    tokio::spawn(async move {
        let opener = Arc::clone(&workbench);
        let (scope, id) = (p.scope, p.session_id.clone());
        let mut session = crate::blocking::run(move || opener.open_session(&scope, &id)).await?;
        let (seq, mut anchor) = session
            .events
            .iter()
            .enumerate()
            .rev()
            .find_map(|(seq, event)| match event {
                DiaryEvent::TurnSnapshotRef(anchor)
                    if anchor.turn_id == p.turn_id && anchor.instance_id == p.instance_id =>
                {
                    Some((seq, anchor.clone()))
                }
                _ => None,
            })
            .ok_or_else(|| DmcError::not_found("该会话中没有匹配的撤回记录。"))?;
        if !is_local_turn(&session.events, seq) {
            return Err(DmcError::conflict(
                "分叉继承的历史记录须在原会话或快照历史中恢复。",
            ));
        }
        let was_interrupted = anchor.interrupted_by_external_write;
        let outcome = workbench.undo_turn(&mut anchor).await;
        if anchor.interrupted_by_external_write && !was_interrupted {
            let event = DiaryEvent::TurnSnapshotRef(anchor.clone());
            session = crate::blocking::run(move || {
                session.diary.append(&event)?;
                session.diary.sync_data()?;
                Ok(session)
            })
            .await?;
        }
        let outcome = outcome?;
        workbench.publish_undo_anchor(&p.session_id, &anchor, false);
        drop(session);
        Ok(json!({
            "outcome": outcome,
            "turn_snapshot_ref": anchor,
        }))
    })
    .await
    .map_err(|_| DmcError::internal("会话撤回任务异常结束"))?
}

fn is_local_turn(events: &[DiaryEvent], seq: usize) -> bool {
    !matches!(events.first(), Some(DiaryEvent::SessionMeta { forked_from: Some(fork), .. })
        if seq as u64 <= fork.from_seq)
}

/// 重新评估副本差异的勾选状态。
pub(super) async fn evaluate_diff(
    bridge: &DesktopBridge,
    p: AiEvaluateCloneDiffParams,
) -> DmcResult<Value> {
    let card = bridge
        .workbench
        .evaluate_clone_diff_card(&p.clone_id, p.selected_paths.as_deref())
        .await?;
    Ok(serde_json::to_value(card)?)
}
