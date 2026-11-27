//! 管理桌面核心、WebView 命令与回环服务的生命周期。

mod commands;
mod events;
mod local_api;
mod screenshots;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dmc_ai::DesktopBridge;
use dmc_core::{storage::FsPaths, AppCore};
use tauri::{AppHandle, Manager, RunEvent};
use tokio_util::sync::CancellationToken;

use local_api::LocalApiHandle;

struct DesktopState {
    bridge: DesktopBridge,
    shutdown: CancellationToken,
    local_api: Mutex<Option<LocalApiHandle>>,
    in_flight: Arc<Mutex<HashMap<String, CancellationToken>>>,
    dropped_pack_paths: Arc<Mutex<Vec<PathBuf>>>,
}

impl DesktopState {
    fn stop(&self) {
        self.shutdown.cancel();
        let server = self
            .local_api
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(server) = server {
            if let Err(error) = tauri::async_runtime::block_on(server.shutdown()) {
                tracing::error!(code = error.code.as_str(), "关闭本机 API 失败");
            }
        }
    }
}

fn bootstrap_backend(app: &AppHandle) -> Result<DesktopState, Box<dyn Error>> {
    let paths = FsPaths::detect()?;
    let app_dir = paths.app_dir.clone();
    let core = Arc::new(AppCore::open(paths)?);
    let bridge = DesktopBridge::new(Arc::clone(&core));
    let shutdown = CancellationToken::new();
    // 发布发现文件前先订阅，外部 CLI 的首条审批事件也能进入队列。
    let receiver = core.events().subscribe();
    let server = tauri::async_runtime::block_on(local_api::spawn_local_api_server(
        &app_dir,
        bridge.local_http_dispatcher(),
    ))?;
    events::spawn_event_forwarder(app.clone(), bridge.clone(), receiver, shutdown.clone());
    Ok(DesktopState {
        bridge,
        shutdown,
        local_api: Mutex::new(Some(server)),
        in_flight: Arc::new(Mutex::new(HashMap::new())),
        dropped_pack_paths: Arc::new(Mutex::new(Vec::new())),
    })
}

fn register_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        commands::dmc_call,
        commands::dmc_call_session,
        commands::dmc_cancel_call,
        commands::dmc_resolve_l3_approval,
        commands::dmc_resolve_ai_feedback,
        commands::dmc_pending_approvals,
        commands::dmc_open_instance_subdir,
        commands::dmc_open_external_url,
        commands::dmc_inspect_dropped_modpack,
        commands::dmc_import_dropped_modpack,
        screenshots::dmc_list_screenshots,
        screenshots::dmc_read_screenshot,
    ])
}

fn desktop_context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("dmc_desktop_lib=warn")
        .with_writer(std::io::stderr)
        .try_init();
    let app = register_commands(tauri::Builder::default())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                if let Some(state) = window.try_state::<DesktopState>() {
                    let mut guard = state
                        .dropped_pack_paths
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for path in paths {
                        if !guard.contains(path) {
                            guard.push(path.clone());
                        }
                    }
                    if guard.len() > 8 {
                        let excess = guard.len() - 8;
                        guard.drain(0..excess);
                    }
                }
            }
        })
        .setup(|app| {
            match bootstrap_backend(app.handle()) {
                Ok(state) => {
                    app.manage(state);
                }
                Err(err) => {
                    let code = err
                        .downcast_ref::<dmc_core::DmcError>()
                        .map(|e| e.code.as_str())
                        .unwrap_or("INTERNAL_ERROR");
                    tracing::error!(code, "初始化桌面核心失败");
                    app.handle().exit(1);
                }
            }
            Ok(())
        })
        .build(desktop_context());
    match app {
        Ok(app) => app.run(|handle, event| {
            if let RunEvent::Exit = event {
                if let Some(state) = handle.try_state::<DesktopState>() {
                    state.stop();
                }
            }
        }),
        Err(_) => {
            tracing::error!("初始化 Tauri 桌面宿主失败");
            std::process::exit(1);
        }
    }
}
