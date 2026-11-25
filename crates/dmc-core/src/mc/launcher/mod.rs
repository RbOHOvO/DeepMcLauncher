//! 独立脱管 Minecraft 子进程启动与生命周期管理（先落盘 `STARTING`、独立进程组停机与 PID 时间戳防复用）。
//!
//! 负责按「先写状态 -> 独立进程组孵化 -> 登记 PID 与启动时间 -> 托管日志与退出看门狗」的严格顺序
//! 启动游戏进程，确保单实例写锁永不出现竞态空窗，也不会在异常时遗留孤儿进程。

/// JVM 参数与启动命令构造。
pub mod command;
mod log_redaction;
/// 游戏日志脱敏与退出监护。
pub mod log_stream;
/// 共享的进程启动身份核验。
pub(crate) mod process_identity;
mod process_signals;
/// 独立启动脚本导出。
pub mod script;
/// 查询指定 PID 的系统启动时间。
pub use process_identity::query_proc_start_time_ns;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex};

use crate::error::{DmcError, DmcResult};
use crate::events::{EventBus, McProcessStateEvent, TOPIC_MC_PROCESS_STATE};
use crate::types::{ActiveRunRecord, LaunchHandle, RunState};

/// 构造游戏启动规格及其参数。
pub use command::{
    build_launch_command, compute_auto_memory_mb, supports_modern_quick_play, LaunchBuildInput,
    LaunchCommandSpec,
};
/// 游戏日志脱敏回调。
pub use log_stream::LogRedactorFn;
/// 脚本生成、持久化与平台枚举。
pub use script::{export_launch_script, write_launch_script_file, ScriptPlatform};

/// 正常运行与自定义调用方使用的日志脱敏器。
pub(crate) use log_redaction::GameLogRedactor;
use log_stream::{spawn_log_and_exit_supervisor, LogSupervisorParams};
use process_signals::{send_force_kill, send_graceful_terminate};

/// 游戏进程生命周期回调接口，用于与 SQLite `active_runs` 表严格同步状态（INV-06）。
#[async_trait]
pub trait RunLifecycleHook: Send + Sync {
    /// 在真正 `spawn` JVM 之前调用：持久化 `STARTING` 占位记录，防止启动瞬间被并发改实例目录。
    async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()>;
    /// 在子进程孵化成功后调用：更新真实 OS `pid` 与进程启动时间戳，转入 `RUNNING` 状态。
    async fn on_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()>;
    /// 在进程退出或启动中止时调用：将记录标记为 `EXITED` 并保存退出码（必须在清理内存表之前完成）。
    async fn on_exited(&self, run_id: &str, exit_code: Option<i32>) -> DmcResult<()>;
    /// 在进程退出或启动中止时调用，并附带是否为受控停机（`stopped_by_user`）标记供副本试跑验真。
    async fn on_exited_with_stop(
        &self,
        run_id: &str,
        exit_code: Option<i32>,
        _stopped_by_user: bool,
    ) -> DmcResult<()> {
        self.on_exited(run_id, exit_code).await
    }
}

/// 空操作生命周期回调，供无数据库挂载的独立单测或轻量调用方使用。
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
/// 内存中追踪的子进程与停机通知。
pub(super) struct ManagedProcessEntry {
    pid: u32,
    kill_tx: Option<oneshot::Sender<Duration>>,
}

/// 脱管 Minecraft 子进程管理器：负责 `STARTING` 预登记顺序、50ms 脱敏日志批推与进程组优雅停机。
#[derive(Clone)]
pub struct ProcessLauncher {
    events: EventBus,
    active: Arc<Mutex<BTreeMap<String, ManagedProcessEntry>>>,
}

impl ProcessLauncher {
    /// 构造绑定到指定 `EventBus` 的进程管理器。
    pub fn new(events: EventBus) -> Self {
        Self {
            events,
            active: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// 启动一个脱管游戏进程，并严格保证以下 5 步顺序：
    /// 1. 在进程存在前先通过 `hook.on_starting` 持久化 `STARTING`（堵住实例写锁竞态窗口）；
    /// 2. 在独立进程组（Unix `process_group(0)` / Windows `CREATE_NEW_PROCESS_GROUP`）中孵化子进程；
    /// 3. 记录 `(pid, proc_start_time_ns)` 进 `hook.on_running`（若失败立即强杀子进程防孤儿）；
    /// 4. 挂接脱敏日志流写入 `.dmc/game_logs/<run_id>.log` 并按 50ms 批发布 `McLogBatch`；
    /// 5. 进程退出时先落盘 `hook.on_exited`，再移出活跃表并广播 `TOPIC_MC_PROCESS_STATE`。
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
        self.launch_with_run_id(
            new_run_id(),
            instance_id,
            clone_id,
            spec,
            secrets_to_scrub,
            GameLogRedactor::Callback(redactor),
            hook,
            &tokio_util::sync::CancellationToken::new(),
            || {},
        )
        .await
    }

    /// 以调用方预分配的运行 ID 启动，供试跑在孵化前登记指纹。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn launch_with_run_id(
        &self,
        run_id: String,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        secrets_to_scrub: Vec<String>,
        redactor: GameLogRedactor,
        hook: Arc<dyn RunLifecycleHook>,
        cancel: &tokio_util::sync::CancellationToken,
        on_spawned: impl FnOnce(),
    ) -> DmcResult<LaunchHandle> {
        crate::storage::validate_id(&run_id)?;
        let started_at = Utc::now().timestamp();

        let logs_dir = spec.working_dir.join(".dmc").join("game_logs");
        tokio::fs::create_dir_all(&logs_dir).await?;
        let log_file = logs_dir.join(format!("{run_id}.log"));

        // 步骤 1：先持久化 `STARTING` 再孵化 OS 进程（INV-06），确保单实例写锁绝不会漏拦正在启动的实例。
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
            exit_code: None,
            stopped_by_user: false,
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

        // 步骤 2：在独立进程组中孵化子进程，使启动器退出不牵连游戏，且主动停机时能整组清理孙进程。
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

        if cancel.is_cancelled() {
            hook.on_exited_with_stop(&run_id, None, false).await?;
            return Err(DmcError::cancelled("Launch cancelled before process spawn"));
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let _ = hook.on_exited_with_stop(&run_id, None, false).await;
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

        on_spawned();
        let pid = child.id().unwrap_or(0);
        let proc_start_time_ns = query_proc_start_time_ns(pid);

        // 步骤 3：写入 `RUNNING`（含 PID + 启动时间戳）；若写库失败必须立刻强杀回收，避免留下脱管孤儿进程。
        if let Err(err) = hook.on_running(&run_id, pid, proc_start_time_ns).await {
            send_force_kill(pid);
            let _ = child.start_kill();
            let exit_code = child.wait().await.ok().and_then(|s| s.code());
            let _ = hook.on_exited_with_stop(&run_id, exit_code, false).await;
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

        // 步骤 4：启动后台日志脱敏读取、50ms 批刷盘与退出状态监控任务。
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

    /// 触发指定运行的优雅停机：先向独立进程组发终止信号，若超过 `grace_timeout` 仍未退则升级强杀。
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

    /// 返回当前内存中仍在追踪的活跃 `run_id` 列表。
    pub async fn active_run_ids(&self) -> Vec<String> {
        self.active.lock().await.keys().cloned().collect()
    }
}

/// 预分配运行标识，供进程拉起前落盘试跑登记。
pub(crate) fn new_run_id() -> String {
    format!("run_{}", ulid::Ulid::new())
}
