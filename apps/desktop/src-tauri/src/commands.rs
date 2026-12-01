//! Dispatch trusted WebView calls, track cancellation, and resolve pending desktop approvals.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use dmc_ai::{DesktopAiFeedbackEvent, DesktopL3ApprovalEvent, FeedbackDecision};
use dmc_core::{CallRequest, CallResponse, L3Decision};
use serde::Serialize;
use serde_json::Value;
use tauri::State;
use tokio_util::sync::CancellationToken;

use crate::DesktopState;

const MAX_CALL_ID_LEN: usize = 128;

static NEXT_CALL_GEN: AtomicU64 = AtomicU64::new(1);

/// 带单调代际标识的在途取消令牌，确保旧调用释放时绝不误删同名新调用。
pub(crate) struct InFlightCall {
    pub(crate) gen: u64,
    pub(crate) token: CancellationToken,
}

/// 在异步命令退出或被丢弃时自动移除本代在途取消令牌，防止映射泄漏与误删新调用。
pub(crate) struct CallGuard {
    map: Arc<Mutex<HashMap<String, InFlightCall>>>,
    pub(crate) id: String,
    gen: u64,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&self.id)
            .is_some_and(|stored| stored.gen == self.gen)
        {
            guard.remove(&self.id);
        }
    }
}

pub(crate) fn register_call_guard(
    in_flight: &Arc<Mutex<HashMap<String, InFlightCall>>>,
    call_id: Option<String>,
    cancel: &CancellationToken,
) -> Option<CallGuard> {
    let id = call_id
        .map(|raw| raw.trim().to_owned())
        .filter(|id| !id.is_empty() && id.len() <= MAX_CALL_ID_LEN)?;
    let gen = NEXT_CALL_GEN.fetch_add(1, Ordering::Relaxed);
    let map = Arc::clone(in_flight);
    let prev = map.lock().unwrap_or_else(|e| e.into_inner()).insert(
        id.clone(),
        InFlightCall {
            gen,
            token: cancel.clone(),
        },
    );
    if let Some(prev) = prev {
        prev.token.cancel();
    }
    Some(CallGuard { map, id, gen })
}

#[tauri::command(async)]
pub(crate) fn dmc_call(
    state: State<'_, DesktopState>,
    command: String,
    params: Option<Value>,
    confirm_token: Option<String>,
    call_id: Option<String>,
) -> impl Future<Output = CallResponse> + 'static {
    dispatch(state.inner(), command, params, confirm_token, None, call_id)
}

#[tauri::command(async)]
pub(crate) fn dmc_call_session(
    state: State<'_, DesktopState>,
    command: String,
    session_id: String,
    params: Option<Value>,
    confirm_token: Option<String>,
) -> impl Future<Output = CallResponse> + 'static {
    dispatch(
        state.inner(),
        command,
        params,
        confirm_token,
        Some(session_id),
        None,
    )
}

#[tauri::command]
pub(crate) fn dmc_cancel_call(state: State<'_, DesktopState>, call_id: String) -> bool {
    let entry = state
        .in_flight
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(call_id.trim());
    if let Some(entry) = entry {
        entry.token.cancel();
        return true;
    }
    false
}

fn dispatch(
    state: &DesktopState,
    command: String,
    params: Option<Value>,
    confirm_token: Option<String>,
    session_id: Option<String>,
    call_id: Option<String>,
) -> impl Future<Output = CallResponse> + 'static {
    let request = CallRequest {
        command,
        params: params.unwrap_or_else(|| Value::Object(Default::default())),
        confirm_token,
    };
    let cancel = state.shutdown.child_token();
    let guard = register_call_guard(&state.in_flight, call_id, &cancel);
    let bridge = state.bridge.clone();
    let label = request.command.clone();
    state.run_webview_task(&label, async move {
        let tracked_id = guard.as_ref().map(|g| g.id.as_str());
        let result = match session_id {
            Some(id) => {
                bridge
                    .invoke_desktop_for_session_with_call_id(request, &id, cancel, tracked_id)
                    .await
            }
            None => {
                bridge
                    .invoke_desktop_with_call_id(request, cancel, tracked_id)
                    .await
            }
        };
        drop(guard);
        match result {
            Ok(value) => CallResponse::success(value),
            Err(err) => CallResponse::failure(err),
        }
    })
}

#[tauri::command]
pub(crate) fn dmc_resolve_l3_approval(
    state: State<'_, DesktopState>,
    request_id: String,
    decision: L3Decision,
) -> Result<bool, String> {
    state
        .bridge
        .resolve_l3_approval(&request_id, decision)
        .map_err(|e| e.message)
}

#[tauri::command]
pub(crate) fn dmc_resolve_ai_feedback(
    state: State<'_, DesktopState>,
    request_id: String,
    decision: FeedbackDecision,
    selected_items: Option<Vec<String>>,
) -> Result<bool, String> {
    state
        .bridge
        .resolve_ai_feedback(&request_id, decision, selected_items)
        .map_err(|e| e.message)
}

#[derive(Serialize)]
pub(crate) struct PendingApprovalsSnapshot {
    pub l3: Vec<DesktopL3ApprovalEvent>,
    pub ai_feedback: Vec<DesktopAiFeedbackEvent>,
}

#[tauri::command]
pub(crate) fn dmc_pending_approvals<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, DesktopState>,
) -> PendingApprovalsSnapshot {
    use tauri::Manager;
    // useDesktopConnection requests this snapshot after registering the WebView event listener.
    app.state::<crate::modpack_opens::ModpackOpens>()
        .listening(&app);
    PendingApprovalsSnapshot {
        l3: state.bridge.pending_l3_approvals(),
        ai_feedback: state.bridge.pending_ai_feedbacks(),
    }
}
