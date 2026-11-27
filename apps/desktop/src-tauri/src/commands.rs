//! 将受信任的 WebView 调用映射到桌面桥接、调用取消、交互决议和原生目录入口。

use std::collections::HashMap;
use std::future::Future;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use dmc_ai::{DesktopAiFeedbackEvent, DesktopL3ApprovalEvent, FeedbackDecision};
use dmc_core::{
    mc::InstanceSubdirKind, security::RedactionExit, CallRequest, CallResponse, L3Decision,
};
use serde::Serialize;
use serde_json::Value;
use tauri::State;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::DesktopState;

const MAX_CALL_ID_LEN: usize = 128;

/// 在异步命令退出或被丢弃时自动移除在途取消令牌，防止映射泄漏。
struct CallGuard {
    map: Arc<Mutex<HashMap<String, CancellationToken>>>,
    id: String,
    token: CancellationToken,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&self.id)
            .is_some_and(|stored| stored.is_cancelled() == self.token.is_cancelled())
        {
            guard.remove(&self.id);
        }
    }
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
    let trimmed = call_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let token = state
        .in_flight
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(trimmed);
    if let Some(token) = token {
        token.cancel();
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
    let guard = call_id
        .map(|raw| raw.trim().to_owned())
        .filter(|id| !id.is_empty() && id.len() <= MAX_CALL_ID_LEN)
        .map(|id| {
            let map = Arc::clone(&state.in_flight);
            if let Some(prev) = map
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), cancel.clone())
            {
                prev.cancel();
            }
            CallGuard {
                map,
                id,
                token: cancel.clone(),
            }
        });
    let bridge = state.bridge.clone();
    async move {
        let _guard = guard;
        let result = match session_id {
            Some(id) => {
                bridge
                    .invoke_desktop_for_session(request, &id, cancel)
                    .await
            }
            None => bridge.invoke_desktop(request, cancel).await,
        };
        match result {
            Ok(value) => CallResponse::success(value),
            Err(err) => CallResponse::failure(err),
        }
    }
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
pub(crate) fn dmc_pending_approvals(state: State<'_, DesktopState>) -> PendingApprovalsSnapshot {
    PendingApprovalsSnapshot {
        l3: state.bridge.pending_l3_approvals(),
        ai_feedback: state.bridge.pending_ai_feedbacks(),
    }
}

#[tauri::command]
pub(crate) async fn dmc_open_instance_subdir(
    state: State<'_, DesktopState>,
    instance_id: String,
    kind: InstanceSubdirKind,
) -> Result<String, String> {
    let redactor = state.bridge.core().redactor();
    let path = state
        .bridge
        .resolve_instance_subdir_host(&instance_id, kind)
        .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
    if !path.is_dir() {
        return Err("目录不存在。".into());
    }

    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(windows)]
    let opener = "explorer";
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";

    let mut child = Command::new(opener)
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动系统文件管理器。")?;
    // Explorer 可能复用已有进程，成功打开也可能返回非零值。
    #[cfg(windows)]
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    #[cfg(not(windows))]
    if !child
        .wait()
        .await
        .map_err(|_| "无法获取文件管理器状态。")?
        .success()
    {
        return Err("系统文件管理器未能打开目录。".into());
    }
    Ok(redactor.redact_for_exit(RedactionExit::ToolResult, &path.to_string_lossy()))
}

pub(crate) fn validate_external_url(raw: &str) -> Result<&str, &'static str> {
    let url = raw.trim();
    if url.len() > 512 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("链接格式无效。");
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or("仅允许打开官方 HTTPS 页面。")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') || url.contains('\\') {
        return Err("链接包含非法字符。");
    }
    let allowed = match authority {
        "www.mcmod.cn" | "modrinth.com" => !path.is_empty(),
        "www.microsoft.com" => {
            path == "link" || path.starts_with("link?") || path.starts_with("link/")
        }
        "microsoft.com" => {
            path == "devicelogin"
                || path.starts_with("devicelogin?")
                || path.starts_with("devicelogin/")
        }
        "login.live.com" => path.starts_with("oauth20_remoteconnect.srf"),
        _ => false,
    };
    if !allowed {
        return Err("仅允许打开 MC 百科、Modrinth 或微软官方授权页面。");
    }
    Ok(url)
}

#[tauri::command]
pub(crate) async fn dmc_open_external_url(url: String) -> Result<(), String> {
    let safe = validate_external_url(&url).map_err(str::to_owned)?;
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(safe);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("explorer");
        c.arg(safe);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(safe);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动系统浏览器。")?;
    #[cfg(windows)]
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    #[cfg(not(windows))]
    if !child
        .wait()
        .await
        .map_err(|_| "无法获取浏览器启动状态。")?
        .success()
    {
        return Err("系统浏览器未能打开该链接。".into());
    }
    Ok(())
}

/// 仅对经操作系统原生拖放至桌面主窗口的整合包路径执行只读预检，禁止任意宿主机路径探测。
#[tauri::command]
pub(crate) async fn dmc_inspect_dropped_modpack(
    state: State<'_, DesktopState>,
    path: String,
) -> Result<dmc_core::mc::modpack::ModpackPreview, String> {
    let candidate = std::path::PathBuf::from(path.trim());
    let authorized = {
        let guard = state
            .dropped_pack_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.iter().any(|allowed| allowed == &candidate)
    };
    if !authorized {
        return Err("仅允许预检通过系统拖放进入窗口的整合包文件。".into());
    }
    let redactor = state.bridge.core().redactor();
    tokio::task::spawn_blocking(move || dmc_core::mc::modpack::inspect_modpack_archive(&candidate))
        .await
        .map_err(|_| "整合包预检任务异常退出。".to_owned())?
        .map_err(|err| redactor.redact_for_exit(RedactionExit::ToolResult, &err.message))
}

/// 仅对经操作系统原生拖放至桌面主窗口的整合包路径执行即时导入（支持 `call_id` 取消），绝不暴露于 HTTP/CLI/AI。
#[tauri::command(async)]
pub(crate) fn dmc_import_dropped_modpack(
    state: State<'_, DesktopState>,
    path: String,
    name: Option<String>,
    call_id: Option<String>,
) -> impl Future<Output = CallResponse> + 'static {
    let candidate = std::path::PathBuf::from(path.trim());
    let authorized = {
        let guard = state
            .dropped_pack_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.iter().any(|allowed| allowed == &candidate)
    };
    let cancel = state.shutdown.child_token();
    let guard = call_id
        .map(|raw| raw.trim().to_owned())
        .filter(|id| !id.is_empty() && id.len() <= MAX_CALL_ID_LEN)
        .map(|id| {
            let map = Arc::clone(&state.in_flight);
            if let Some(prev) = map
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), cancel.clone())
            {
                prev.cancel();
            }
            CallGuard {
                map,
                id,
                token: cancel.clone(),
            }
        });
    let dispatcher = Arc::clone(state.bridge.desktop_dispatcher());
    async move {
        let _guard = guard;
        if !authorized {
            return CallResponse::failure(dmc_core::DmcError::sandbox_violation(
                "仅允许直接导入通过系统拖放进入窗口的整合包文件。",
            ));
        }
        match dispatcher
            .import_os_dropped_modpack(candidate, name, true, cancel)
            .await
        {
            Ok(report) => match serde_json::to_value(report) {
                Ok(val) => CallResponse::success(val),
                Err(err) => CallResponse::failure(dmc_core::DmcError::internal(err.to_string())),
            },
            Err(mut err) => {
                let redactor = dispatcher.core().redactor();
                err.message = redactor.redact_for_exit(RedactionExit::ToolResult, &err.message);
                err.hint = err
                    .hint
                    .map(|h| redactor.redact_for_exit(RedactionExit::ToolResult, &h));
                CallResponse::failure(err)
            }
        }
    }
}
