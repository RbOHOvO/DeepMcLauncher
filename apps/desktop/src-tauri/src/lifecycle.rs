//! 跟踪桌面提交与可见后台工作，处理主窗口关闭确认和双通道排空。

use std::collections::HashMap;
use std::future::Future;
use std::sync::{atomic::Ordering, Arc, Mutex};
use std::time::Duration;

use dmc_core::{CallResponse, DmcError};
use serde::Deserialize;
use serde_json::json;
use tauri::{AppHandle, Manager, Runtime, State};
use ulid::Ulid;

use crate::DesktopState;

pub(crate) type ActiveWork = Arc<Mutex<HashMap<String, String>>>;

pub(crate) struct WorkGuard {
    work: ActiveWork,
    id: String,
}

impl WorkGuard {
    pub(crate) fn register(work: &ActiveWork, label: &str) -> Option<Self> {
        if !matches!(
            label,
            "mc.install_instance"
                | "mc.change_loader"
                | "mc.verify_instance"
                | "mc.launch"
                | "instance.import"
                | "instance.import_url"
                | "instance.import_external_mc"
                | "instance.export"
                | "instance.clone"
                | "instance.apply_clone"
                | "instance.delete"
                | "java.install"
                | "mod.install"
                | "mod.batch_update"
                | "mod.install_missing_deps"
                | "content.import_local"
                | "content.install"
                | "crash.export_bundle"
                | "snapshot.rollback"
                | "saves.backup"
                | "saves.restore"
                | "saves.delete"
                | "ai.send_message"
                | "dropped_modpack_import"
                | "dropped_files_import"
                | "apply_picked_data_root"
        ) {
            return None;
        }
        let id = Ulid::new().to_string();
        work.lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), label.to_owned());
        Some(Self {
            work: work.clone(),
            id,
        })
    }
}

impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl DesktopState {
    pub(crate) fn active_work_labels(&self) -> Vec<String> {
        let mut labels: Vec<_> = self
            .active_work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        labels.sort_unstable();
        labels
    }

    pub(crate) fn run_webview_task(
        &self,
        label: &str,
        job: impl Future<Output = CallResponse> + Send + 'static,
    ) -> impl Future<Output = CallResponse> + Send + 'static {
        // 先领取 tracker token 再检查 shutdown。排空开始后到达的调用不会进入核心。
        let token = self.webview_tasks.token();
        let task = if self.shutdown.is_cancelled() {
            None
        } else {
            let work = WorkGuard::register(&self.active_work, label);
            Some(tauri::async_runtime::spawn(async move {
                let (_token, _work) = (token, work);
                job.await
            }))
        };
        async move {
            match task {
                Some(task) => task.await.unwrap_or_else(|_| {
                    CallResponse::failure(DmcError::internal("桌面任务异常退出。"))
                }),
                None => CallResponse::failure(DmcError::cancelled("桌面后端正在关闭。")),
            }
        }
    }

    fn cancel_calls(&self) {
        self.shutdown.cancel();
        if let Some(server) = self
            .local_api
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            server.cancel();
        }
    }

    pub(crate) fn stop(&self) {
        self.cancel_calls();
        self.webview_tasks.close();
        let server = self
            .local_api
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        tauri::async_runtime::block_on(async {
            let webview = async {
                if tokio::time::timeout(Duration::from_secs(5), self.webview_tasks.wait())
                    .await
                    .is_err()
                {
                    tracing::warn!("等待桌面任务排空超时");
                }
            };
            let http = async {
                if let Some(server) = server {
                    if let Err(error) = server.shutdown().await {
                        tracing::error!(code = error.code.as_str(), "关闭本机 API 失败");
                    }
                }
            };
            tokio::join!(webview, http);
        });
        self.drop_tickets.clear();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CloseAction {
    CancelAndExit,
    ContinueInBackground,
}

#[tauri::command]
pub(crate) fn dmc_confirm_close<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, DesktopState>,
    action: CloseAction,
) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("主窗口不可用。")?;
    match action {
        CloseAction::CancelAndExit => {
            state.cancel_calls();
            state.allow_close.store(true, Ordering::Release);
            window.close().map_err(|_| "无法关闭主窗口。".into())
        }
        CloseAction::ContinueInBackground => {
            window.minimize().map_err(|_| "无法最小化主窗口。".into())
        }
    }
}

pub(crate) fn window_event<R: Runtime>(window: &tauri::Window<R>, event: &tauri::WindowEvent) {
    if window.label() != "main" {
        return;
    }
    let Some(state) = window.try_state::<DesktopState>() else {
        return;
    };
    match event {
        tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
            state.record_dropped_paths(paths);
        }
        tauri::WindowEvent::CloseRequested { api, .. }
            if !state.allow_close.load(Ordering::Acquire) =>
        {
            let labels = state.active_work_labels();
            if !labels.is_empty() {
                api.prevent_close();
                crate::events::main_event(
                    window.app_handle(),
                    "desktop.close_requested",
                    json!({ "active_count": labels.len(), "labels": labels }),
                );
            }
        }
        _ => {}
    }
}
