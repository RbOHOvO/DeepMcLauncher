//! 正式运行与副本试启动的预登记、孵化及失败清理。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::storage::locks::InstanceGuard;
use tokio_util::sync::CancellationToken;

use crate::events::TOPIC_MC_PROCESS_STATE;
use crate::mc::launcher::GameLogRedactor;
use crate::mc::{clones, LaunchCommandSpec, RunLifecycleHook};
use crate::{DmcError, DmcResult, ErrorCode, LaunchHandle, RunState};

use super::super::adapters::DbRunLifecycleHook;
use super::{AppCore, PersistentState};

const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(2);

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
    pub(super) async fn spawn_tracked_process_with_run_id(
        &self,
        p: &PersistentState,
        run_id: String,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: LaunchCommandSpec,
        extra_secrets: Vec<String>,
        instance_guard: InstanceGuard,
        cancel: CancellationToken,
        has_isolated_natives: bool,
        mut progress: Option<super::LaunchProgress>,
    ) -> DmcResult<LaunchHandle> {
        let data_root = p.paths.data_root.clone();
        let instance_id = instance_id.to_owned();
        let clone_id = clone_id.map(str::to_owned);
        let hook: Arc<dyn RunLifecycleHook> = if clone_id.is_some() {
            Arc::new(
                DbRunLifecycleHook::with_data_root(Arc::clone(&p.db), data_root.clone())
                    .with_redactor(self.redactor.as_ref().clone()),
            )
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
                if has_isolated_natives {
                    crate::mc::cleanup_isolated_natives_dir_async(spec.working_dir.clone(), run_id)
                        .await;
                }
                return Err(DmcError::cancelled("Launch cancelled before process spawn"));
            }
            let working_dir = spec.working_dir.clone();
            let rid_for_cleanup = run_id.clone();
            let result = core
                .process_manager
                .launch_with_run_id(
                    run_id,
                    &instance_id,
                    clone_id.as_deref(),
                    &spec,
                    extra_secrets,
                    GameLogRedactor::Shared(redactor),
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
                if has_isolated_natives {
                    crate::mc::cleanup_isolated_natives_dir_async(working_dir, rid_for_cleanup)
                        .await;
                }
                if let Some(pending) = &mut pending {
                    pending.armed = true;
                }
            }
            if let Some(progress) = &mut progress {
                progress.complete = result.is_ok();
            }
            result
        })
        .await
        .map_err(|err| DmcError::internal(format!("Launch task failed: {err}")))?
    }

    /// 使用默认宽限期（2 秒）优雅停止运行中的游戏进程，并等待退出状态落库。
    pub async fn stop_run(&self, run_id: &str) -> DmcResult<()> {
        self.stop_run_with_timeout(run_id, DEFAULT_STOP_GRACE_TIMEOUT)
            .await
    }

    /// 在指定宽限期内停止进程并确认 SQLite `active_runs` 已持久化为 `EXITED`：
    /// 仅把事件总线作为即时唤醒信号，数据库报错如实向上透传，必要时触发 OS 进程重对账。
    pub async fn stop_run_with_timeout(
        &self,
        run_id: &str,
        grace_timeout: Duration,
    ) -> DmcResult<()> {
        let mut rx = self.events.subscribe();
        match self.process_manager.stop_run(run_id, grace_timeout).await {
            Ok(()) => {}
            Err(err) if err.code == ErrorCode::ProcessNotFound => {
                let Some(p) = &self.persistent else {
                    return Err(err);
                };
                let (db, run_id_owned) = (Arc::clone(&p.db), run_id.to_owned());
                return tokio::task::spawn_blocking(move || {
                    db.stop_detached_run(&run_id_owned, grace_timeout)
                })
                .await
                .map_err(|err| DmcError::internal(format!("Detached stop task failed: {err}")))?;
            }
            Err(err) => return Err(err),
        }

        let deadline = tokio::time::Instant::now() + grace_timeout + Duration::from_secs(3);
        loop {
            if self.is_run_fully_exited(run_id).await? {
                return Ok(());
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(DmcError::internal(format!(
                    "Timed out waiting for run '{run_id}' to exit and persist EXITED state"
                )));
            }

            let slice_end = (now + Duration::from_millis(50)).min(deadline);
            while let Ok(recv) = tokio::time::timeout_at(slice_end, rx.recv()).await {
                match recv {
                    Ok(env) if env.topic == TOPIC_MC_PROCESS_STATE => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
        }
    }

    async fn is_run_fully_exited(&self, run_id: &str) -> DmcResult<bool> {
        if self
            .process_manager
            .active_run_ids()
            .await
            .iter()
            .any(|id| id == run_id)
        {
            return Ok(false);
        }

        if let Some(p) = &self.persistent {
            let db = Arc::clone(&p.db);
            let rid = run_id.to_owned();
            let exited = tokio::task::spawn_blocking(move || -> DmcResult<bool> {
                let mut record = db.get_run(&rid)?;
                if record.as_ref().is_some_and(|r| r.state != RunState::Exited) {
                    db.reconcile_active_runs()?;
                    record = db.get_run(&rid)?;
                }
                Ok(!record.is_some_and(|r| r.state != RunState::Exited))
            })
            .await
            .map_err(|err| DmcError::internal(format!("DB get_run task failed: {err}")))??;
            if !exited {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
#[path = "launch_trial_tests.rs"]
mod tests;
