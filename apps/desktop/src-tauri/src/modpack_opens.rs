//! Queue OS file opens until the main WebView has subscribed and requested its startup snapshot.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Manager, Runtime};

use crate::{events, file_picker, DesktopState};

#[derive(Default)]
pub(super) struct ModpackOpens {
    inner: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    listening: bool,
    paths: VecDeque<PathBuf>,
    delivering: bool,
}

impl ModpackOpens {
    pub(super) fn enqueue<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        paths: impl IntoIterator<Item = PathBuf>,
    ) {
        let mut pending = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for path in paths {
            if path.is_absolute()
                && file_picker::modpack_path(&path)
                && !pending.paths.contains(&path)
            {
                pending.paths.push_back(path);
            }
        }
        drop(pending);
        self.drain(app);
    }

    pub(super) fn listening<R: Runtime>(&self, app: &AppHandle<R>) {
        let mut pending = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        pending.listening = true;
        drop(pending);
        self.drain(app);
    }

    pub(super) fn loading(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .listening = false;
    }

    pub(super) fn drain<R: Runtime>(&self, app: &AppHandle<R>) {
        let Some(state) = app.try_state::<DesktopState>() else {
            return;
        };
        let mut pending = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if pending.delivering {
            return;
        }
        pending.delivering = true;
        while pending.listening {
            let Some(path) = pending.paths.pop_front() else {
                break;
            };
            // WebView emission can wait for the UI thread, which also receives OS-open events.
            drop(pending);
            let delivered = !state.record_dropped_paths(std::slice::from_ref(&path))
                || events::main_event(
                    app,
                    "desktop.open_modpack",
                    serde_json::json!({ "path": path }),
                );
            pending = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !delivered {
                pending.paths.push_front(path);
                break;
            }
        }
        pending.delivering = false;
    }
}

pub(super) fn argv_paths<S: AsRef<std::ffi::OsStr>>(
    argv: impl IntoIterator<Item = S>,
    cwd: &Path,
) -> Vec<PathBuf> {
    argv.into_iter()
        .skip(1)
        .map(move |arg| cwd.join(Path::new(&arg)))
        .collect()
}
