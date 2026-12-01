//! 登记互斥的会话操作，并在流式轮次结账后释放槽位。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex};

use dmc_core::storage::validate_id;
use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::desktop_bridge::{DesktopBridge, SessionOpState};
use crate::desktop_schema::{AiCancelParams, AiSendMessageParams};
use crate::runtime::RunTurnRequest;

/// 会话级统一排他守卫（释放前阻止同会话的并发运行、维护或删除）。
pub(in crate::desktop_ai_ops) struct ActiveTurnGuard {
    map: Arc<StdMutex<BTreeMap<String, SessionOpState>>>,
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

/// 在释放互斥锁前原子抢占会话操作槽位，并将守卫交由实际执行任务持有。
pub(in crate::desktop_ai_ops) fn acquire_session_op(
    bridge: &DesktopBridge,
    session_id: &str,
    state: SessionOpState,
) -> DmcResult<ActiveTurnGuard> {
    let mut ops = bridge.session_ops.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = ops.get(session_id) {
        let msg = match existing {
            SessionOpState::Running(_) => "该会话已有正在执行的轮次，请先取消后再操作。",
            SessionOpState::Maintenance => "该会话正在执行压缩或撤回维护，请稍候再试。",
            SessionOpState::Deleting => "该会话正在清理删除中，无法继续操作。",
        };
        return Err(DmcError::instance_busy(msg));
    }
    ops.insert(session_id.to_owned(), state);
    Ok(ActiveTurnGuard {
        map: Arc::clone(&bridge.session_ops),
        session_id: session_id.to_owned(),
    })
}

/// 登记工作台轮次并等待其结账。
pub(in crate::desktop_ai_ops) async fn send_message(
    bridge: &DesktopBridge,
    p: AiSendMessageParams,
    cancel: CancellationToken,
) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    let turn_cancel = cancel.child_token();
    let active = acquire_session_op(
        bridge,
        &p.session_id,
        SessionOpState::Running(turn_cancel.clone()),
    )?;
    let preset = bridge
        .workbench
        .resolve_turn_preset(p.preset_id, p.scope.clone())
        .await?;
    let text = if p.text.trim().is_empty()
        || preset
            .as_ref()
            .is_some_and(|v| p.text.trim() == format!("/{}", v.preset.cmd))
    {
        if let Some(preset) = &preset {
            format!("请执行「{}」工作流。", preset.preset.name)
        } else if !p.images.is_empty() {
            "请查看附带的图片并结合当前上下文分析。".to_owned()
        } else {
            return Err(DmcError::invalid_params("发送消息内容不能为空"));
        }
    } else {
        p.text
    };
    let repair_mode = p.repair_mode || preset.as_ref().is_some_and(|v| v.repair_workflow());
    let mode = if preset.as_ref().is_some_and(|v| v.planning_workflow()) {
        crate::runtime::HarnessMode::Plan
    } else {
        p.mode
    };
    let mut req = RunTurnRequest {
        session_id: p.session_id,
        scope: p.scope,
        text,
        images: p.images,
        attached_run_id: p.attached_run_id,
        profile_id: p.profile_id,
        host_summary: p.host_summary,
        mode,
        effort: p.effort,
    }
    .with_repair_mode(repair_mode);
    req.preset = preset;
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

/// 取消该会话正在执行的轮次。
pub(in crate::desktop_ai_ops) async fn cancel_session(
    bridge: &DesktopBridge,
    p: AiCancelParams,
) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    let cancelled = match bridge
        .session_ops
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&p.session_id)
    {
        Some(SessionOpState::Running(token)) => {
            token.cancel();
            true
        }
        _ => false,
    };
    Ok(json!({ "session_id": p.session_id, "cancelled": cancelled }))
}

#[cfg(test)]
#[path = "../../tests/active_turn.rs"]
mod tests;
