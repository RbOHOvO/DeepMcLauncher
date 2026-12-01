//! 原生选择框及绑定到所选目录的一次性短期授权。

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dmc_core::{
    security::RedactionExit, AppConfig, CallResponse, DispatchChannel, DmcError, DmcResult,
    ErrorCode, L3ApprovalHandler, L3ApprovalRequest, L3Decision,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::fs_nofollow::{open_bound_dir_under_root, validate_single_segment, BoundDirChain};
use crate::DesktopState;

const TTL: Duration = Duration::from_secs(300);
const CAPACITY: usize = 32;

struct PickedDirTicket {
    id: String,
    expires: Instant,
    dir: BoundDirChain,
}

#[derive(Default, Clone)]
pub(crate) struct PickedDirTickets(Arc<Mutex<VecDeque<PickedDirTicket>>>);

impl PickedDirTickets {
    pub(crate) fn spawn_sweeper(&self, shutdown: CancellationToken, interval: Duration) {
        let store = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(interval) => {
                        let now = Instant::now();
                        store.0.lock().unwrap_or_else(|e| e.into_inner())
                            .retain(|ticket| ticket.expires > now);
                    }
                }
            }
        });
    }

    pub(crate) fn issue(&self, path: &Path, now: Instant) -> DmcResult<String> {
        if !path.is_absolute() {
            return Err(invalid_ticket());
        }
        let dir = open_bound_dir_under_root(path, &[]).map_err(|_| invalid_ticket())?;
        let id = Ulid::new().to_string();
        let mut tickets = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|ticket| ticket.expires > now);
        if tickets.len() >= CAPACITY {
            tickets.pop_front();
        }
        tickets.push_back(PickedDirTicket {
            id: id.clone(),
            expires: now + TTL,
            dir,
        });
        Ok(id)
    }

    pub(crate) fn consume(&self, id: &str, now: Instant) -> DmcResult<BoundDirChain> {
        let ticket = {
            let mut tickets = self.0.lock().unwrap_or_else(|e| e.into_inner());
            tickets.retain(|ticket| ticket.expires > now);
            let pos = tickets
                .iter()
                .position(|ticket| ticket.id == id)
                .ok_or_else(invalid_ticket)?;
            tickets.remove(pos).ok_or_else(invalid_ticket)?
        };
        ticket.dir.verify_path().map_err(|_| invalid_ticket())?;
        Ok(ticket.dir)
    }
}

fn invalid_ticket() -> DmcError {
    DmcError::sandbox_violation("目录选择票据无效、已过期或目录已更换。")
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PickPathKind {
    ModpackFile,
    JavaExecutable,
    Directory,
    CrashZipSave,
}

#[derive(Serialize)]
pub(crate) struct PickedPathResult {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
}

pub(super) fn modpack_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mrpack") || ext.eq_ignore_ascii_case("zip"))
}

#[tauri::command]
pub(crate) async fn dmc_pick_path<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, DesktopState>,
    kind: PickPathKind,
    default_name: Option<String>,
) -> Result<Option<PickedPathResult>, String> {
    let window = app.get_webview_window("main").ok_or("主窗口不可用。")?;
    let picker = app.dialog().file().set_parent(&window);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let selected = move |path| {
        let _ = tx.send(path);
    };
    match kind {
        PickPathKind::ModpackFile => picker
            .add_filter("整合包", &["mrpack", "zip"])
            .pick_file(selected),
        PickPathKind::JavaExecutable => picker.pick_file(selected),
        PickPathKind::Directory => picker.pick_folder(selected),
        PickPathKind::CrashZipSave => {
            let name = default_name
                .as_deref()
                .and_then(|name| validate_single_segment(name).ok())
                .unwrap_or("deepmc-crash.zip");
            picker
                .add_filter("ZIP", &["zip"])
                .set_file_name(name)
                .save_file(selected);
        }
    }
    let Some(selected) = rx.await.map_err(|_| "原生选择框已关闭。")? else {
        return Ok(None);
    };
    let path = selected.into_path().map_err(|_| "请选择本机路径。")?;
    let display = path
        .to_str()
        .ok_or("所选路径无法用 UTF-8 表示。")?
        .to_owned();
    let ticket_id = match kind {
        PickPathKind::Directory => Some(
            state
                .picked_dirs
                .issue(&path, Instant::now())
                .map_err(|err| err.message)?,
        ),
        PickPathKind::ModpackFile => {
            if !modpack_path(&path) || !state.record_dropped_paths(&[path]) {
                return Err("无法为所选整合包签发票据。".into());
            }
            None
        }
        _ => None,
    };
    Ok(Some(PickedPathResult {
        path: display,
        ticket_id,
    }))
}

#[tauri::command(async)]
pub(crate) fn dmc_apply_picked_data_root(
    state: State<'_, DesktopState>,
    ticket_id: String,
) -> impl Future<Output = CallResponse> + 'static {
    let dir = state.picked_dirs.consume(&ticket_id, Instant::now());
    let cancel = state.shutdown.child_token();
    let bridge = state.bridge.clone();
    state.run_webview_task("apply_picked_data_root", async move {
        let dir = match dir {
            Ok(dir) => dir,
            Err(err) => return CallResponse::failure(err),
        };
        match apply_bound_data_root(&bridge, &dir, cancel).await {
            Ok(config) => match serde_json::to_value(config) {
                Ok(mut value) => {
                    bridge
                        .core()
                        .redactor()
                        .redact_json_value_for_exit(RedactionExit::ToolResult, &mut value);
                    CallResponse::success(value)
                }
                Err(_) => CallResponse::failure(DmcError::internal("无法序列化配置。")),
            },
            Err(err) => crate::dropped_files::redact_failure(bridge.core(), err),
        }
    })
}

// Verify inside the serialized mutation, after the human decision and any wait for the lock.
async fn apply_bound_data_root(
    bridge: &dmc_ai::DesktopBridge,
    dir: &BoundDirChain,
    cancel: CancellationToken,
) -> DmcResult<AppConfig> {
    let core = bridge.core();
    let baseline = core.config_snapshot().await.data_root;
    let request = L3ApprovalRequest {
        channel: DispatchChannel::DesktopUi,
        command: "config.update".into(),
        target_summary: dir.resolved_path.display().to_string(),
        risk_summary: "更改游戏数据根目录（重启后生效）。".into(),
        fixed_timeout_secs: 60,
        origin_session_id: None,
        origin_turn_id: None,
        require_typed_confirmation: dmc_core::commands::command_requires_typed_confirmation(
            "config.update",
        ),
    };
    let cancelled = || DmcError::cancelled("已取消数据根目录更改。");
    let decision = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        result = bridge.approval_hub().request_approval(request) => result?,
    };
    match decision {
        L3Decision::Approved => {}
        L3Decision::Denied => return Err(DmcError::approval_denied("玩家拒绝了本次审批。")),
        L3Decision::Timeout => return Err(DmcError::approval_timeout("桌面审批已超时（60 秒）。")),
    }
    core.mutate_config(|config| {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        if config.data_root != baseline {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "审批期间数据根目录已变更，请重新发起。",
            ));
        }
        dir.verify_path().map_err(|_| invalid_ticket())?;
        config.data_root = Some(dir.resolved_path.clone());
        Ok(())
    })
    .await
}

#[cfg(test)]
#[path = "file_picker_tests.rs"]
mod tests;
