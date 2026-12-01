//! 列出、打开与分叉会话，并核对历史撤回锚点及副本差异。

mod active;
pub(super) use active::{acquire_session_op, cancel_session, send_message};

use std::path::PathBuf;
use std::sync::Arc;

use dmc_core::security::resolve_in_sandbox;
use dmc_core::storage::{validate_id, FsPaths};
use dmc_core::{AppCore, DmcError, DmcResult, SandboxAccessMode};
use serde_json::{json, Value};
use ulid::Ulid;

use crate::desktop_bridge::{DesktopBridge, SessionOpState};
use crate::desktop_schema::*;
use crate::diary::{DiaryEvent, SessionScope};
use crate::diary_resume::ResumedSession;
use crate::undo::{evaluate_can_undo, TurnSnapshotRef};

pub(super) fn scope_sessions_dir(paths: &FsPaths, scope: &SessionScope) -> DmcResult<PathBuf> {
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
        let dir = scope_sessions_dir(bridge.core.paths()?, &p.scope)?;
        bridge.summaries.list(&dir, &p.scope)
    })
    .await?;
    Ok(json!({ "sessions": items }))
}

fn session_id_or_new(raw: Option<&str>) -> DmcResult<String> {
    match raw.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => {
            validate_id(id)?;
            Ok(id.to_owned())
        }
        None => Ok(format!("ses_{}", Ulid::new())),
    }
}

/// 打开会话并返回最新撤回状态。
pub(super) async fn session_open(
    bridge: &DesktopBridge,
    p: AiSessionOpenParams,
) -> DmcResult<Value> {
    if p.create_if_missing == Some(false)
        && p.session_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err(DmcError::invalid_params(
            "仅打开已有会话时必须提供 session_id。",
        ));
    }
    let id = session_id_or_new(p.session_id.as_deref())?;
    let op_guard = acquire_session_op(bridge, &id, SessionOpState::Maintenance)?;
    let workbench = Arc::clone(&bridge.workbench);
    let core = Arc::clone(&bridge.core);
    tokio::spawn(async move {
        let _op_guard = op_guard;
        let resumed = if p.create_if_missing == Some(false) {
            let (scope, existing) = (p.scope.clone(), id.clone());
            crate::blocking::run(move || workbench.open_session(&scope, &existing)).await?
        } else {
            workbench
                .open_with_host_async(&p.scope, &id, p.host_summary.as_ref())
                .await?
        };
        let (resumed, latest_ref, can_undo) = refresh_undo_anchor(&core, resumed).await?;
        Ok(json!({
            "session_id": id,
            "scope": p.scope,
            "events": resumed.events,
            "latest_turn_snapshot_ref": latest_ref,
            "can_undo": can_undo,
        }))
    })
    .await
    .map_err(|_| DmcError::internal("会话打开任务异常结束"))?
}

fn latest_anchor(events: &[DiaryEvent]) -> Option<(usize, TurnSnapshotRef)> {
    events
        .iter()
        .enumerate()
        .rev()
        .find_map(|(seq, event)| match event {
            DiaryEvent::TurnSnapshotRef(anchor) => Some((seq, anchor.clone())),
            _ => None,
        })
}

/// Poll the durable anchor without acquiring a diary writer or changing recovery state.
pub(super) async fn undo_status(bridge: &DesktopBridge, p: AiUndoStatusParams) -> DmcResult<Value> {
    let summaries = bridge.summaries.clone();
    let core = bridge.core.clone();
    let (anchor, local) = crate::blocking::run(move || {
        let path = crate::diary::session_path(core.paths()?, &p.scope, &p.session_id)?;
        summaries.undo_anchor.read(&path, &p.scope, &p.session_id)
    })
    .await?;
    let can_undo = match &anchor {
        Some(anchor) if local && !anchor.undone && !anchor.interrupted_by_external_write => {
            evaluate_can_undo(&bridge.core, anchor)
                .await
                .unwrap_or(false)
        }
        _ => false,
    };
    Ok(json!({"latest_turn_snapshot_ref":anchor,"can_undo":can_undo}))
}

async fn refresh_undo_anchor(
    core: &AppCore,
    mut session: ResumedSession,
) -> DmcResult<(ResumedSession, Option<TurnSnapshotRef>, bool)> {
    let latest = latest_anchor(&session.events);
    let Some((seq, mut anchor)) = latest else {
        return Ok((session, None, false));
    };
    if anchor.undone || anchor.interrupted_by_external_write || !is_local_turn(&session.events, seq)
    {
        return Ok((session, Some(anchor), false));
    }
    let can_undo = match evaluate_can_undo(core, &anchor).await {
        Ok(true) => true,
        Err(_) => false,
        Ok(false) => {
            anchor.interrupted_by_external_write = true;
            let event = DiaryEvent::TurnSnapshotRef(anchor.clone());
            session = crate::blocking::run(move || {
                let (_, record) = session.diary.append_record(&event)?;
                session.diary.sync_data()?;
                session.events.push(serde_json::from_value(record)?);
                Ok(session)
            })
            .await?;
            false
        }
    };
    Ok((session, Some(anchor), can_undo))
}

/// 从已保存的历史节点创建分支。
pub(super) async fn session_fork(
    bridge: &DesktopBridge,
    p: AiSessionForkParams,
) -> DmcResult<Value> {
    validate_id(&p.source_session_id)?;
    let new_id = session_id_or_new(p.new_session_id.as_deref())?;
    if p.source_session_id.eq_ignore_ascii_case(&new_id) {
        return Err(DmcError::invalid_params("分叉会话必须是独立会话。"));
    }
    let src_guard = acquire_session_op(bridge, &p.source_session_id, SessionOpState::Maintenance)?;
    let dst_guard = acquire_session_op(bridge, &new_id, SessionOpState::Maintenance)?;
    let workbench = Arc::clone(&bridge.workbench);
    tokio::spawn(async move {
        let (_src_guard, _dst_guard) = (src_guard, dst_guard);
        let forked = workbench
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
    })
    .await
    .map_err(|_| DmcError::internal("会话分叉任务异常结束"))?
}

/// 从锁定的日记查找权威锚点并执行撤回（持有会话维护排他守卫直至完成）。
pub(super) async fn undo_turn(bridge: &DesktopBridge, p: AiUndoTurnParams) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    validate_id(&p.turn_id)?;
    validate_id(&p.instance_id)?;
    let op_guard = acquire_session_op(bridge, &p.session_id, SessionOpState::Maintenance)?;
    let workbench = Arc::clone(&bridge.workbench);
    tokio::spawn(async move {
        let _op_guard = op_guard;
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
        let was_undone = anchor.undone;
        let outcome = workbench.undo_turn(&mut anchor).await;
        if matches!(&outcome, Ok(crate::undo::TurnUndoOutcome::RolledBack)) {
            anchor.undone = true;
        }
        if (anchor.interrupted_by_external_write && !was_interrupted)
            || (anchor.undone && !was_undone)
        {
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
