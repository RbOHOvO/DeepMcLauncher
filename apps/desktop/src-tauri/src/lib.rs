//! 管理桌面核心、WebView 命令、一次性拖放票据与回环服务的生命周期。
//!
//! Copyright (C) 2026 RbOH_OvO. Licensed under GPL-3.0-only with Section 7
//! Additional Terms (see `LICENSE` and `ADDITIONAL_TERMS.md`).

mod commands;
mod drop_tickets;
mod dropped_files;
mod events;
mod file_picker;
mod fs_nofollow;
mod lifecycle;
mod local_api;
mod logging;
mod modpack_opens;
mod native_open;
mod screenshots;
mod theme_icon;

#[cfg(test)]
mod mc_harness_boundary_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{atomic::AtomicBool, Arc, Mutex};

use dmc_ai::DesktopBridge;
use dmc_core::{storage::FsPaths, AppCore};
use tauri::{AppHandle, Manager, RunEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use commands::InFlightCall;
use drop_tickets::DropTicketStore;
use local_api::LocalApiHandle;

struct DesktopState {
    bridge: DesktopBridge,
    picked_dirs: file_picker::PickedDirTickets,
    webview_tasks: TaskTracker,
    active_work: lifecycle::ActiveWork,
    allow_close: Arc<AtomicBool>,
    shutdown: CancellationToken,
    local_api: Mutex<Option<LocalApiHandle>>,
    in_flight: Arc<Mutex<HashMap<String, InFlightCall>>>,
    drop_tickets: Arc<DropTicketStore>,
}

impl DesktopState {
    fn record_dropped_paths(&self, paths: &[PathBuf]) -> bool {
        self.drop_tickets.record_dropped_paths(paths)
    }
}

fn bootstrap_backend(
    app: &AppHandle,
    logging: &logging::Logging,
) -> dmc_core::DmcResult<DesktopState> {
    let paths = FsPaths::detect()?;
    let app_dir = paths.app_dir.clone();
    let core = Arc::new(AppCore::open(paths)?);
    logging.use_redactor(Arc::clone(core.redactor()));
    let shutdown = CancellationToken::new();
    // 发布发现文件前先订阅，外部 CLI 的首条审批事件也能进入队列。
    let receiver = core.events().subscribe();
    let initial_ui = tauri::async_runtime::block_on(core.config_snapshot()).ui;
    theme_icon::apply_from_ui(app, &initial_ui);
    let bridge = DesktopBridge::new(core);
    let server = tauri::async_runtime::block_on(local_api::spawn_local_api_server(
        &app_dir,
        bridge.clone(),
    ))?;
    events::spawn_event_forwarder(app.clone(), bridge.clone(), receiver, shutdown.clone());
    let drop_tickets = Arc::new(DropTicketStore::new(&app_dir));
    drop_tickets.spawn_sweeper(shutdown.clone());
    let picked_dirs = file_picker::PickedDirTickets::default();
    picked_dirs.spawn_sweeper(shutdown.clone(), std::time::Duration::from_secs(30));
    Ok(DesktopState {
        bridge,
        shutdown,
        active_work: server.active_work(),
        local_api: Mutex::new(Some(server)),
        webview_tasks: TaskTracker::new(),
        allow_close: Default::default(),
        picked_dirs,
        in_flight: Arc::new(Mutex::new(HashMap::new())),
        drop_tickets,
    })
}

fn register_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .manage(modpack_opens::ModpackOpens::default())
        .invoke_handler(tauri::generate_handler![
            file_picker::dmc_pick_path,
            file_picker::dmc_apply_picked_data_root,
            lifecycle::dmc_confirm_close,
            commands::dmc_call,
            commands::dmc_call_session,
            commands::dmc_cancel_call,
            commands::dmc_resolve_l3_approval,
            commands::dmc_resolve_ai_feedback,
            commands::dmc_pending_approvals,
            native_open::dmc_open_instance_subdir,
            native_open::dmc_open_external_url,
            dropped_files::dmc_inspect_dropped_modpack,
            dropped_files::dmc_import_dropped_modpack,
            dropped_files::dmc_import_dropped_files,
            screenshots::dmc_list_screenshots,
            screenshots::dmc_read_screenshot,
            theme_icon::dmc_set_theme_icon,
        ])
}

fn desktop_context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

fn second_instance<R: tauri::Runtime>(app: &AppHandle<R>, argv: Vec<String>, cwd: String) {
    app.state::<modpack_opens::ModpackOpens>().enqueue(
        app,
        modpack_opens::argv_paths(argv, std::path::Path::new(&cwd)),
    );
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn startup_failure(
    app: &AppHandle,
    logging: &logging::Logging,
    dir: Option<PathBuf>,
    err: dmc_core::DmcError,
) {
    let detail = logging.redact(&err.message);
    let cause = match err.code {
        dmc_core::ErrorCode::CredentialsInsecurePermissions => "凭据文件的权限或归属不符合安全要求",
        dmc_core::ErrorCode::DiskFull => "磁盘可用空间不足",
        dmc_core::ErrorCode::InvalidParams => "应用配置或数据路径无效",
        dmc_core::ErrorCode::InstanceBusy => "启动器或数据目录正被使用",
        dmc_core::ErrorCode::NotFound => "缺少启动所需的文件或目录",
        _ => "未能完成桌面核心或本机服务的初始化",
    };
    let reason = format!("{cause}（{}）\n{detail}", err.code.as_str());
    logging.startup_error(&reason);
    let location = dir
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "无法定位系统用户数据目录".into());
    let handle = app.clone();
    app.dialog()
        .message(format!("{reason}\n日志目录：{location}"))
        .title("DeepMinecraft 启动失败")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "打开日志目录".into(),
            "退出".into(),
        ))
        .show(move |open| {
            tauri::async_runtime::spawn(async move {
                if let Some(dir) = dir.filter(|_| open) {
                    if native_open::open_directory(&dir).await.is_err() {
                        tracing::error!("无法打开启动器日志目录");
                    }
                }
                handle.exit(1);
            });
        });
}

pub fn run() {
    let logging = logging::Logging::install();
    let app = register_commands(
        tauri::Builder::default()
            .plugin(tauri_plugin_single_instance::init(second_instance))
            .plugin(tauri_plugin_dialog::init()),
    )
    .on_page_load(|webview, payload| {
        if webview.label() == "main"
            && matches!(payload.event(), tauri::webview::PageLoadEvent::Started)
        {
            webview.state::<modpack_opens::ModpackOpens>().loading();
        }
    })
    .on_window_event(lifecycle::window_event)
    .setup(move |app| {
        // 在加载 config.toml 前确定日志位置，以便配置损坏时也能记录原因。
        let dir = app.path().data_dir().ok().map(|base| {
            let name = if cfg!(target_os = "linux") {
                "deep-minecraft"
            } else {
                "DeepMinecraft"
            };
            base.join(name).join("logs")
        });
        if let Some(dir) = &dir {
            if logging.attach(dir).is_err() {
                tracing::warn!("无法写入启动器日志目录");
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            app.state::<modpack_opens::ModpackOpens>().enqueue(
                app.handle(),
                modpack_opens::argv_paths(std::env::args_os(), &cwd),
            );
        }
        match bootstrap_backend(app.handle(), &logging) {
            Ok(state) => {
                app.manage(state);
                app.state::<modpack_opens::ModpackOpens>()
                    .drain(app.handle());
                tracing::info!("桌面核心已启动");
            }
            Err(err) => startup_failure(app.handle(), &logging, dir, err),
        }
        Ok(())
    })
    .build(desktop_context());
    match app {
        Ok(app) => app.run(|handle, event| {
            #[cfg(target_os = "macos")]
            if let RunEvent::Opened { urls } = &event {
                handle.state::<modpack_opens::ModpackOpens>().enqueue(
                    handle,
                    urls.iter().filter_map(|url| url.to_file_path().ok()),
                );
            }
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
