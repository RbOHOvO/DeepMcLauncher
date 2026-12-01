//! 游戏子进程非 UTF-8 容错日志流读取、超 64 KiB 整行脱敏截断、50ms 批刷盘与无竞态退出看门狗。
//!
//! 守住 INV-04（游戏日志与事件流出口 100% 脱敏）与 INV-08（50ms 批打包防高频刷屏卡死 UI），
//! 并在进程退出时保证先写库再移除内存活跃表，避免并发实例写锁出现状态窗口。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::Instant;

/// 游戏日志自定义脱敏回调。
pub use super::log_redaction::LogRedactorFn;

use super::log_redaction::{pipe_reader_lossy, GameLogRedactor, OVERSIZED};
use super::{send_force_kill, send_graceful_terminate, ManagedProcessEntry, RunLifecycleHook};
use crate::events::{
    EventBus, LaunchStage, McLogBatch, McProcessStateEvent, TOPIC_MC_LOG_BATCH,
    TOPIC_MC_PROCESS_STATE,
};
use crate::types::RunState;

const LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
const LOG_BATCH_MAX_LINES: usize = 200;
// 主进程退出后的管道排空上限：防止孙进程继承 stdout/stderr 写端导致管道永不 EOF 而卡死 `active_runs`。
const POST_EXIT_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// 日志任务独占的子进程、输出管道、脱敏状态与生命周期句柄。
pub(super) struct LogSupervisorParams {
    /// 运行记录标识。
    pub(super) run_id: String,
    /// 实例标识。
    pub(super) instance_id: String,
    pub(super) clone_id: Option<String>,
    /// 被托管的子进程。
    pub(super) child: Child,
    /// 标准输出管道。
    pub(super) stdout: Option<ChildStdout>,
    /// 标准错误管道。
    pub(super) stderr: Option<ChildStderr>,
    /// 日志写入路径。
    pub(super) log_file: PathBuf,
    /// 额外需遮蔽的启动凭据。
    pub(super) secrets_to_scrub: Vec<String>,
    /// 全局或自定义日志脱敏器。
    pub(super) redactor: GameLogRedactor,
    /// 事件总线。
    pub(super) events: EventBus,
    /// 内存中的活跃进程表。
    pub(super) active_map: Arc<Mutex<BTreeMap<String, ManagedProcessEntry>>>,
    /// 持久化生命周期回调。
    pub(super) hook: Arc<dyn RunLifecycleHook>,
    /// 受控停机通知。
    pub(super) kill_rx: oneshot::Receiver<Duration>,
    /// 正式实例的窗口就绪兜底时间；副本不探测。
    pub(super) ready_deadline: Option<Instant>,
}

/// 启动后台看门狗：并发读取并脱敏 stdout/stderr、50ms 批刷盘推送事件、非阻塞处理停机宽限期并有序落盘退出态。
pub(super) fn spawn_log_and_exit_supervisor(params: LogSupervisorParams) {
    let LogSupervisorParams {
        run_id,
        instance_id,
        clone_id,
        mut child,
        stdout,
        stderr,
        log_file,
        secrets_to_scrub,
        redactor,
        events,
        active_map,
        hook,
        mut kill_rx,
        mut ready_deadline,
    } = params;

    let (line_tx, mut line_rx) = mpsc::channel::<String>(1024);

    let dictionary = redactor.pipe_dictionary(&secrets_to_scrub);
    if let Some(out) = stdout {
        let tx = line_tx.clone();
        tokio::spawn(pipe_reader_lossy(out, tx, dictionary.clone()));
    }
    if let Some(err) = stderr {
        let tx = line_tx.clone();
        tokio::spawn(pipe_reader_lossy(err, tx, dictionary));
    }
    drop(line_tx);

    tokio::spawn(async move {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
            .await
            .ok()
            .map(|f| BufWriter::with_capacity(64 * 1024, f));

        let mut batch: Vec<String> = Vec::with_capacity(LOG_BATCH_MAX_LINES);
        let mut seq: u64 = 0;
        let mut ticker = tokio::time::interval(LOG_BATCH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut log_closed = false;
        let mut exit_code: Option<i32> = None;
        let mut child_exited = false;
        let mut stop_requested = false;
        let mut kill_deadline: Option<Instant> = None;
        let mut post_exit_drain_deadline: Option<Instant> = None;

        loop {
            if child_exited && log_closed {
                break;
            }

            tokio::select! {
                maybe_line = line_rx.recv(), if !log_closed => {
                    match maybe_line {
                        Some(raw_line) => {
                            if ready_deadline.is_some() && has_window_ready_marker(&raw_line) {
                                ready_deadline = None;
                                publish_window_ready_if_running(&mut child, &events, &instance_id, &run_id);
                            }
                            let scrubbed = if raw_line == OVERSIZED {
                                raw_line
                            } else {
                                match redactor.redact(&raw_line) {
                                    std::borrow::Cow::Borrowed(_) => raw_line,
                                    std::borrow::Cow::Owned(clean) => clean,
                                }
                            };
                            if let Some(ref mut writer) = file {
                                let _ = writer.write_all(scrubbed.as_bytes()).await;
                                let _ = writer.write_all(b"\n").await;
                            }
                            batch.push(scrubbed);
                            if batch.len() >= LOG_BATCH_MAX_LINES {
                                flush_log_batch(&events, &run_id, clone_id.as_deref(), &mut seq, &mut batch, &mut file).await;
                            }
                        }
                        None => {
                            log_closed = true;
                            flush_log_batch(&events, &run_id, clone_id.as_deref(), &mut seq, &mut batch, &mut file).await;
                        }
                    }
                }
                _ = ticker.tick(), if !batch.is_empty() => {
                    flush_log_batch(&events, &run_id, clone_id.as_deref(), &mut seq, &mut batch, &mut file).await;
                }
                status_res = child.wait(), if !child_exited => {
                    exit_code = status_res.ok().and_then(|s| s.code());
                    child_exited = true;
                    kill_deadline = None;
                    ready_deadline = None;
                    if !log_closed {
                        post_exit_drain_deadline = Some(Instant::now() + POST_EXIT_PIPE_DRAIN_TIMEOUT);
                    }
                }
                _ = sleep_until_opt(ready_deadline), if ready_deadline.is_some() => {
                    ready_deadline = None;
                    publish_window_ready_if_running(&mut child, &events, &instance_id, &run_id);
                }
                Ok(grace) = &mut kill_rx, if !stop_requested && !child_exited => {
                    // 非阻塞优雅停机：仅发终止信号并登记强杀截止时间，宽限期内继续抽干日志并实时响应提前退出。
                    stop_requested = true;
                    ready_deadline = None;
                    send_graceful_terminate(&mut child);
                    kill_deadline = Some(Instant::now() + grace);
                }
                _ = sleep_until_opt(kill_deadline), if kill_deadline.is_some() && !child_exited => {
                    kill_deadline = None;
                    send_force_kill(&mut child);
                }
                _ = sleep_until_opt(post_exit_drain_deadline), if post_exit_drain_deadline.is_some() && !log_closed => {
                    break;
                }
            }
        }

        flush_log_batch(
            &events,
            &run_id,
            clone_id.as_deref(),
            &mut seq,
            &mut batch,
            &mut file,
        )
        .await;
        drop(line_rx);

        // 严格顺序：必须先调 `hook.on_exited_with_stop` 把 `EXITED`、退出码与受控停机标记落盘，
        // 再从内存 `active_map` 移除，消除并发写锁竞态并让副本试跑验证在停机返回前完成。
        if let Err(err) = hook
            .on_exited_with_stop(&run_id, exit_code, stop_requested)
            .await
        {
            tracing::warn!(
                run_id = %run_id,
                error = %err,
                "RunLifecycleHook::on_exited_with_stop failed while finalizing exited process"
            );
        }
        {
            let mut active = active_map.lock().await;
            active.remove(&run_id);
        }
        if let Some(game_dir) = log_file
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            let gd = game_dir.to_path_buf();
            let rid = run_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                super::natives::cleanup_isolated_natives_dir(&gd, &rid);
            })
            .await;
        }

        events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id,
                instance_id,
                clone_id,
                stop_reason: Some(
                    if stop_requested {
                        "user_stop"
                    } else if exit_code == Some(0) {
                        "normal_exit"
                    } else {
                        "crash"
                    }
                    .into(),
                ),
                state: RunState::Exited,
                exit_code,
                message: None,
            },
        );
    });
}

fn has_window_ready_marker(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    [
        "backend library: lwjgl",
        "sound engine started",
        "openal initialized",
        "created: ",
        "setting user:",
    ]
    .iter()
    .any(|marker| line.contains(marker))
}

fn publish_window_ready_if_running(
    child: &mut Child,
    events: &EventBus,
    instance_id: &str,
    run_id: &str,
) {
    // 日志或计时器与退出同时就绪时，先确认 JVM 仍存活。
    if matches!(child.try_wait(), Ok(None)) {
        events.publish_launch_stage(instance_id, Some(run_id), LaunchStage::WindowReady);
    }
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

async fn flush_log_batch(
    events: &EventBus,
    run_id: &str,
    clone_id: Option<&str>,
    seq: &mut u64,
    batch: &mut Vec<String>,
    file: &mut Option<BufWriter<File>>,
) {
    if let Some(ref mut writer) = file {
        let _ = writer.flush().await;
    }
    if batch.is_empty() {
        return;
    }
    if events.receiver_count() == 0 {
        batch.clear();
        return;
    }
    *seq += 1;
    let lines = std::mem::replace(batch, Vec::with_capacity(LOG_BATCH_MAX_LINES));
    events.publish_typed(
        TOPIC_MC_LOG_BATCH,
        &McLogBatch {
            clone_id: clone_id.map(str::to_owned),
            run_id: run_id.to_string(),
            seq: *seq,
            dropped_frames: 0,
            lines,
        },
    );
}
