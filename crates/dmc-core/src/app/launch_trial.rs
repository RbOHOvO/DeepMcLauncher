//! 正式运行与副本试启动的预登记、孵化及失败清理。

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use crate::mc::{clones, launcher::new_run_id, LaunchCommandSpec, RunLifecycleHook};
use crate::security::RedactionExit;
use crate::{DmcError, DmcResult, LaunchHandle};

use super::super::adapters::DbRunLifecycleHook;
use super::{AppCore, PersistentState};

struct PendingTrialGuard {
    root: PathBuf,
    clone_id: String,
    run_id: String,
    armed: bool,
}

impl PendingTrialGuard {
    fn register(
        root: PathBuf,
        instance_id: &str,
        clone_id: String,
        run_id: String,
    ) -> DmcResult<Self> {
        let fingerprints = clones::snapshot_clone_fingerprints(&root, &clone_id)?;
        let pending = Self {
            root,
            clone_id,
            run_id,
            armed: true,
        };
        clones::record_pending_trial(
            &pending.root,
            instance_id,
            &pending.clone_id,
            &pending.run_id,
            fingerprints,
        )?;
        Ok(pending)
    }

    fn defuse(&mut self) {
        self.armed = false;
    }

    fn clear(&self) {
        if let Err(error) = clones::cancel_pending_trial(&self.root, &self.clone_id, &self.run_id) {
            tracing::warn!(code = %error.code, "Failed to clear pending clone trial");
        }
    }
}

impl Drop for PendingTrialGuard {
    fn drop(&mut self) {
        if self.armed {
            self.clear();
        }
    }
}

impl AppCore {
    /// 持有实例或副本锁时启动，调用方退出后仍完成已孵化进程的登记和监督。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn spawn_tracked_process(
        &self,
        p: &PersistentState,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: LaunchCommandSpec,
        extra_secrets: Vec<String>,
        instance_guard: OwnedMutexGuard<()>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        let run_id = new_run_id();
        let data_root = p.paths.data_root.clone();
        let instance_id = instance_id.to_owned();
        let clone_id = clone_id.map(str::to_owned);
        let hook: Arc<dyn RunLifecycleHook> = if clone_id.is_some() {
            Arc::new(DbRunLifecycleHook::with_data_root(
                Arc::clone(&p.db),
                data_root.clone(),
            ))
        } else {
            Arc::clone(&p.run_hook) as Arc<dyn RunLifecycleHook>
        };
        let redactor = Arc::clone(&self.redactor);
        let core = self.clone();
        // 同步接收调用方取消，同时在等待任务的 Future 被直接丢弃时停止未孵化的启动。
        let cancel = cancel.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        tokio::spawn(async move {
            let _instance_guard = instance_guard;
            let mut pending = if let Some(id) = &clone_id {
                let (id, run_id, source) = (id.clone(), run_id.clone(), instance_id.clone());
                Some(
                    tokio::task::spawn_blocking(move || {
                        PendingTrialGuard::register(data_root, &source, id, run_id)
                    })
                    .await
                    .map_err(|err| {
                        DmcError::internal(format!("Record pending trial task failed: {err}"))
                    })??,
                )
            } else {
                None
            };
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled("Launch cancelled before process spawn"));
            }
            let result = core
                .process_manager
                .launch_with_run_id(
                    run_id,
                    &instance_id,
                    clone_id.as_deref(),
                    &spec,
                    extra_secrets,
                    Arc::new(move |line| redactor.redact_for_exit(RedactionExit::GameLog, line)),
                    hook,
                    &cancel,
                    || {
                        if let Some(pending) = &mut pending {
                            pending.defuse();
                        }
                    },
                )
                .await;
            if result.is_err() {
                if let Some(pending) = &mut pending {
                    pending.armed = true;
                }
            }
            result
        })
        .await
        .map_err(|err| DmcError::internal(format!("Launch task failed: {err}")))?
    }
}

#[cfg(test)]
#[path = "launch_trial_tests.rs"]
mod tests;
