//! 操作系统原生拖放整合包与模组/资源包/光影包导入命令：原子消费一次性票据、L3 展示原始路径并统一走 60s 审批（P0-2 & P1-11 & P1-R1）。

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use dmc_core::commands::{DispatchChannel, L3ApprovalHandler, L3ApprovalRequest, L3Decision};
use dmc_core::mc::InstanceSubdirKind;
use dmc_core::security::RedactionExit;
use dmc_core::storage::validate_id;
use dmc_core::{CallResponse, DmcError, DmcResult, ErrorCode};
use tauri::State;

use crate::commands::register_call_guard;
use crate::DesktopState;

/// 仅对持有有效原生拖放票据的整合包创建私有暂存副本并执行只读预检。
#[tauri::command]
pub(crate) async fn dmc_inspect_dropped_modpack(
    state: State<'_, DesktopState>,
    path: String,
) -> Result<dmc_core::mc::modpack::ModpackPreview, String> {
    let candidate = PathBuf::from(path.trim());
    let tickets = Arc::clone(&state.drop_tickets);
    let redactor = state.bridge.core().redactor().clone();
    tokio::task::spawn_blocking(move || {
        let staged = tickets
            .stage_for_inspect(&candidate)
            .map_err(|err| redactor.redact_for_exit(RedactionExit::ToolResult, &err.message))?;
        dmc_core::mc::modpack::inspect_modpack_archive(&staged.staged_path)
            .map_err(|err| redactor.redact_for_exit(RedactionExit::ToolResult, &err.message))
    })
    .await
    .map_err(|_| "整合包预检任务异常退出。".to_owned())?
}

/// 原子消费原生拖放票据后，L3 展示原拖放路径并读取私有暂存副本执行整合包导入（支持 `call_id` 精确取消）。
#[tauri::command(async)]
pub(crate) fn dmc_import_dropped_modpack(
    state: State<'_, DesktopState>,
    path: String,
    name: Option<String>,
    call_id: Option<String>,
) -> impl Future<Output = CallResponse> + 'static {
    let candidate = PathBuf::from(path.trim());
    let consumed = state.drop_tickets.consume_one(&candidate);
    let staging_root = state.drop_tickets.staging_root().to_owned();
    let cancel = state.shutdown.child_token();
    let guard = register_call_guard(&state.in_flight, call_id, &cancel);
    let dispatcher = Arc::clone(state.bridge.desktop_dispatcher());
    state.run_webview_task("dropped_modpack_import", async move {
        if cancel.is_cancelled() {
            return CallResponse::failure(DmcError::cancelled("已取消整合包导入。"));
        }
        let tracked_id = guard.as_ref().map(|g| g.id.as_str());
        let ticket = match consumed {
            Ok(t) => t,
            Err(err) => return CallResponse::failure(err),
        };
        let display_path = ticket.display_path().to_path_buf();
        let staged = match tokio::task::spawn_blocking(move || ticket.materialize(&staging_root))
            .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(mut err)) => {
                let redactor = dispatcher.core().redactor();
                err.message = redactor.redact_for_exit(RedactionExit::ToolResult, &err.message);
                return CallResponse::failure(err);
            }
            Err(_) => return CallResponse::failure(DmcError::internal("整合包暂存任务异常退出。")),
        };
        let res = dispatcher
            .import_os_dropped_modpack_with_display(
                staged.staged_path.clone(),
                &display_path,
                name,
                true,
                cancel,
                tracked_id,
            )
            .await;
        drop(staged);
        drop(guard);
        match res {
            Ok(report) => match serde_json::to_value(report) {
                Ok(val) => CallResponse::success(val),
                Err(err) => CallResponse::failure(DmcError::internal(err.to_string())),
            },
            Err(err) => redact_failure(dispatcher.core(), err),
        }
    })
}

/// 核验并原子消费全部原生拖放票据，先以原拖放路径完成 60s L3 人类审批，批准后再落地私有暂存副本导入实例。
#[tauri::command(async)]
pub(crate) fn dmc_import_dropped_files(
    state: State<'_, DesktopState>,
    instance_id: String,
    kind: String,
    paths: Vec<String>,
) -> impl Future<Output = CallResponse> + 'static {
    let cancel = state.shutdown.child_token();
    let subdir_kind = parse_import_kind(&kind);
    let candidates: Vec<PathBuf> = paths
        .into_iter()
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let id_ok = validate_id(&instance_id);
    let consumed = if id_ok.is_ok() && subdir_kind.is_some() && !candidates.is_empty() {
        Some(state.drop_tickets.consume_batch(&candidates))
    } else {
        None
    };
    let staging_root = state.drop_tickets.staging_root().to_owned();
    let bridge = state.bridge.clone();

    state.run_webview_task("dropped_files_import", async move {
        if cancel.is_cancelled() {
            return CallResponse::failure(DmcError::cancelled("桌面后端正在关闭。"));
        }
        if let Err(err) = id_ok {
            return CallResponse::failure(err);
        }
        let Some(subdir_kind) = subdir_kind else {
            return CallResponse::failure(DmcError::invalid_params(format!(
                "不支持的拖放导入类型：{kind}"
            )));
        };
        if candidates.is_empty() {
            return CallResponse::failure(DmcError::invalid_params("至少需要拖放一个文件。"));
        }
        let tickets = match consumed {
            Some(Ok(list)) => list,
            Some(Err(err)) => return CallResponse::failure(err),
            None => return CallResponse::failure(DmcError::invalid_params("拖放导入参数无效。")),
        };

        let preview = tickets
            .iter()
            .take(5)
            .map(|t| t.display_path().display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let target_summary = if tickets.len() > 5 {
            format!("{preview} (共 {} 个文件)", tickets.len())
        } else {
            preview
        };
        let decision = tokio::select! {
            () = cancel.cancelled() => {
                return CallResponse::failure(DmcError::cancelled("已取消拖放文件导入。"));
            }
            res = bridge.approval_hub().request_approval(L3ApprovalRequest {
                channel: DispatchChannel::DesktopUi,
                command: "content.import_local".into(),
                target_summary,
                risk_summary: "从宿主机读取本地内容文件并导入至正式版本目录，同名旧文件会先快照并移入回收区。".into(),
                fixed_timeout_secs: 60,
                origin_session_id: None,
                origin_turn_id: None,
                require_typed_confirmation: false,
            }) => match res {
                Ok(d) => d,
                Err(err) => return redact_failure(bridge.core(), err),
            }
        };
        match decision {
            L3Decision::Approved => {}
            L3Decision::Denied => {
                return CallResponse::failure(DmcError::approval_denied(
                    "用户取消了拖放内容文件导入确认。",
                ));
            }
            L3Decision::Timeout => {
                return CallResponse::failure(DmcError::new(
                    ErrorCode::ApprovalTimeout,
                    "拖放内容文件导入 60 秒确认已超时。",
                ));
            }
        }

        let staged_guards = match tokio::task::spawn_blocking(move || -> DmcResult<Vec<_>> {
            let mut guards = Vec::with_capacity(tickets.len());
            for ticket in &tickets {
                guards.push(ticket.materialize(&staging_root)?);
            }
            Ok(guards)
        })
        .await
        {
            Ok(Ok(guards)) => guards,
            Ok(Err(err)) => return redact_failure(bridge.core(), err),
            Err(_) => {
                return CallResponse::failure(DmcError::internal("拖放文件暂存任务异常退出。"))
            }
        };

        if cancel.is_cancelled() {
            return CallResponse::failure(DmcError::cancelled("已取消拖放文件导入。"));
        }
        let staged_paths: Vec<PathBuf> = staged_guards
            .iter()
            .map(|g| g.staged_path.clone())
            .collect();
        let result = bridge
            .core()
            .import_local_content_files(&instance_id, subdir_kind, &staged_paths)
            .await;
        drop(staged_guards);

        match result {
            Ok(report) => match serde_json::to_value(report) {
                Ok(mut val) => {
                    dmc_core::security::Redactor::redact_json_value_for_exit(
                        bridge.core().redactor(),
                        RedactionExit::ToolResult,
                        &mut val,
                    );
                    CallResponse::success(val)
                }
                Err(err) => CallResponse::failure(DmcError::internal(err.to_string())),
            },
            Err(err) => redact_failure(bridge.core(), err),
        }
    })
}

pub(crate) fn redact_failure(core: &dmc_core::AppCore, mut err: DmcError) -> CallResponse {
    let redactor = core.redactor();
    err.message = redactor.redact_for_exit(RedactionExit::ToolResult, &err.message);
    err.hint = err
        .hint
        .map(|h| redactor.redact_for_exit(RedactionExit::ToolResult, &h));
    CallResponse::failure(err)
}

fn parse_import_kind(raw: &str) -> Option<InstanceSubdirKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mods" | "mod" => Some(InstanceSubdirKind::Mods),
        "resource_packs" | "resourcepacks" | "resourcepack" => {
            Some(InstanceSubdirKind::ResourcePacks)
        }
        "shader_packs" | "shaderpacks" | "shaderpack" | "shader" => {
            Some(InstanceSubdirKind::ShaderPacks)
        }
        _ => None,
    }
}
