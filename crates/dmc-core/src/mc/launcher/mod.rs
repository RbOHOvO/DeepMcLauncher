//! 独立脱管 Minecraft 子进程启动与生命周期管理（锁内 `STARTING` 预登记、进程组停机与 PID 时间戳防复用）。
//! Detached Minecraft subprocess lifecycle manager (`ProcessLauncher` & `RunLifecycleHook`).

pub mod command;
pub mod log_stream;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex};

use crate::error::{DmcError, DmcResult};
use crate::events::{EventBus, McProcessStateEvent, TOPIC_MC_PROCESS_STATE};
use crate::types::{ActiveRunRecord, LaunchHandle, RunState};

pub use command::{
    build_launch_command, compute_auto_memory_mb, supports_modern_quick_play, LaunchBuildInput,
    LaunchCommandSpec,
};
pub use log_stream::LogRedactorFn;

use log_stream::{spawn_log_and_exit_supervisor, LogSupervisorParams};

/// Lifecycle callback trait ensuring `active_runs` persists `STARTING` *before* spawning the JVM.
#[async_trait]
pub trait RunLifecycleHook: Send + Sync {
    async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()>;
    async fn on_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()>;
    async fn on_exited(&self, run_id: &str, exit_code: Option<i32>) -> DmcResult<()>;
}

/// Default no-op lifecycle hook for standalone tests or callers without a database attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRunLifecycleHook;

#[async_trait]
impl RunLifecycleHook for NoopRunLifecycleHook {
    async fn on_starting(&self, _record: &ActiveRunRecord) -> DmcResult<()> {
        Ok(())
    }

    async fn on_running(
        &self,
        _run_id: &str,
        _pid: u32,
        _proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        Ok(())
    }

    async fn on_exited(&self, _run_id: &str, _exit_code: Option<i32>) -> DmcResult<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct ManagedProcessEntry {
    pid: u32,
    kill_tx: Option<oneshot::Sender<Duration>>,
}

/// Manages detached Minecraft subprocesses, `STARTING` persistence ordering,
/// 50ms redacted log batching, and graceful process-group `stop_run`.
#[derive(Clone)]
pub struct ProcessLauncher {
    events: EventBus,
    active: Arc<Mutex<BTreeMap<String, ManagedProcessEntry>>>,
}

impl ProcessLauncher {
    pub fn new(events: EventBus) -> Self {
        Self {
            events,
            active: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Spawns a detached game process with guaranteed ordering:
    /// 1. Persists `STARTING` via `hook.on_starting` *before* spawning;
    /// 2. Spawns process in an isolated process group (`process_group(0)` / `CREATE_NEW_PROCESS_GROUP`);
    /// 3. Records `(pid, proc_start_time_ns)` via `hook.on_running` (force-killing + cleaning up on error);
    /// 4. Streams redacted stdout/stderr lines to `.dmc/game_logs/<run_id>.log` and 50ms `McLogBatch` events;
    /// 5. Reports `EXITED` via `hook.on_exited` and `TOPIC_MC_PROCESS_STATE`.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_process(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        secrets_to_scrub: Vec<String>,
        redactor: LogRedactorFn,
        hook: Arc<dyn RunLifecycleHook>,
    ) -> DmcResult<LaunchHandle> {
        let run_id = format!("run_{}", ulid::Ulid::new());
        let started_at = Utc::now().timestamp();

        let logs_dir = spec.working_dir.join(".dmc").join("game_logs");
        tokio::fs::create_dir_all(&logs_dir).await?;
        let log_file = logs_dir.join(format!("{run_id}.log"));

        // Step 1: Persist STARTING *before* OS process exists (INV-06 / M1 mandatory guarantee).
        let starting_record = ActiveRunRecord {
            run_id: run_id.clone(),
            instance_id: instance_id.to_string(),
            is_clone: clone_id.is_some(),
            clone_id: clone_id.map(str::to_string),
            state: RunState::Starting,
            pid: None,
            proc_start_time_ns: None,
            started_at,
            updated_at: started_at,
        };
        hook.on_starting(&starting_record).await?;
        self.events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id: run_id.clone(),
                instance_id: instance_id.to_string(),
                state: RunState::Starting,
                exit_code: None,
                message: None,
            },
        );

        // Step 2: Spawn detached child process.
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.working_dir)
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let _ = hook.on_exited(&run_id, None).await;
                self.events.publish_typed(
                    TOPIC_MC_PROCESS_STATE,
                    &McProcessStateEvent {
                        run_id: run_id.clone(),
                        instance_id: instance_id.to_string(),
                        state: RunState::Exited,
                        exit_code: None,
                        message: Some(format!("failed to spawn process: {err}")),
                    },
                );
                return Err(DmcError::internal(format!(
                    "failed to spawn {}: {err}",
                    spec.program.display()
                )));
            }
        };

        let pid = child.id().unwrap_or(0);
        let proc_start_time_ns = query_proc_start_time_ns(pid);

        // Step 3: Record RUNNING with OS PID + start time; on failure, kill orphan and mark EXITED.
        if let Err(err) = hook.on_running(&run_id, pid, proc_start_time_ns).await {
            send_force_kill(pid);
            let _ = child.start_kill();
            let exit_code = child.wait().await.ok().and_then(|s| s.code());
            let _ = hook.on_exited(&run_id, exit_code).await;
            self.events.publish_typed(
                TOPIC_MC_PROCESS_STATE,
                &McProcessStateEvent {
                    run_id,
                    instance_id: instance_id.to_string(),
                    state: RunState::Exited,
                    exit_code,
                    message: Some(format!("aborted launch after on_running failure: {err}")),
                },
            );
            return Err(err);
        }

        self.events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id: run_id.clone(),
                instance_id: instance_id.to_string(),
                state: RunState::Running,
                exit_code: None,
                message: None,
            },
        );

        let (kill_tx, kill_rx) = oneshot::channel::<Duration>();
        {
            let mut active = self.active.lock().await;
            active.insert(
                run_id.clone(),
                ManagedProcessEntry {
                    pid,
                    kill_tx: Some(kill_tx),
                },
            );
        }

        // Step 4: Spawn stdout/stderr reader + 50ms redacted log batcher + exit watcher.
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        spawn_log_and_exit_supervisor(LogSupervisorParams {
            run_id: run_id.clone(),
            instance_id: instance_id.to_string(),
            pid,
            child,
            stdout,
            stderr,
            log_file: log_file.clone(),
            secrets_to_scrub,
            redactor,
            events: self.events.clone(),
            active_map: Arc::clone(&self.active),
            hook,
            kill_rx,
        });

        Ok(LaunchHandle {
            run_id,
            instance_id: instance_id.to_string(),
            pid,
            log_file,
            started_at,
        })
    }

    /// Gracefully stops a running process (process-group SIGTERM -> force kill after `grace_timeout`).
    pub async fn stop_run(&self, run_id: &str, grace_timeout: Duration) -> DmcResult<()> {
        let (pid, kill_tx) = {
            let mut active = self.active.lock().await;
            let entry = active.get_mut(run_id).ok_or_else(|| {
                DmcError::process_not_found(format!("no active run found for '{run_id}'"))
            })?;
            (entry.pid, entry.kill_tx.take())
        };

        if let Some(tx) = kill_tx {
            let _ = tx.send(grace_timeout);
            Ok(())
        } else {
            send_graceful_terminate(pid);
            Ok(())
        }
    }

    /// Returns currently tracked live run IDs.
    pub async fn active_run_ids(&self) -> Vec<String> {
        self.active.lock().await.keys().cloned().collect()
    }
}

#[cfg(unix)]
fn send_unix_process_group_signal(pid: u32, sig: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid <= 1 || pid > i32::MAX as u32 {
        return;
    }
    let pid_i32 = pid as i32;
    // SAFETY: `kill` is an async-signal-safe POSIX libc syscall; child was spawned with
    // `process_group(0)` so `-pid_i32` targets its isolated process group (`pid > 1`).
    unsafe {
        if kill(-pid_i32, sig) != 0 {
            let _ = kill(pid_i32, sig);
        }
    }
}

pub(super) fn send_graceful_terminate(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        const SIGTERM: i32 = 15;
        send_unix_process_group_signal(pid, SIGTERM);
    }
    #[cfg(not(unix))]
    {
        use sysinfo::Signal;
        let mut sys = System::new();
        let sys_pid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::new(),
        );
        if let Some(proc_ref) = sys.process(sys_pid) {
            if proc_ref.kill_with(Signal::Term).is_none() {
                let _ = proc_ref.kill();
            }
        }
    }
}

pub(super) fn send_force_kill(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        const SIGKILL: i32 = 9;
        send_unix_process_group_signal(pid, SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let mut sys = System::new();
        let sys_pid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::new(),
        );
        if let Some(proc_ref) = sys.process(sys_pid) {
            let _ = proc_ref.kill();
        }
    }
}

/// Queries OS process creation time in nanoseconds using lightweight metadata refresh.
pub fn query_proc_start_time_ns(pid: u32) -> Option<i64> {
    if pid == 0 {
        return None;
    }
    let mut sys = System::new();
    let sys_pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[sys_pid]),
        true,
        ProcessRefreshKind::new(),
    );
    sys.process(sys_pid)
        .filter(|p| p.start_time() > 0)
        .map(|p| (p.start_time() as i64).saturating_mul(1_000_000_000))
}
