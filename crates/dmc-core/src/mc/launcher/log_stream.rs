//! 游戏子进程实时日志流读取、50ms / 200 行防卡顿批聚合广播与 `.dmc/game_logs/<run_id>.log` 全量脱敏落盘。
//! Subprocess stdout/stderr reader, 50ms / 200-line log batching, and redacted disk persistence.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::fs::OpenOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::{mpsc, oneshot, Mutex};

use super::{send_graceful_terminate, ManagedProcessEntry, RunLifecycleHook};
use crate::events::{
    EventBus, McLogBatch, McProcessStateEvent, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE,
};
use crate::types::RunState;

const LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
const LOG_BATCH_MAX_LINES: usize = 200;

/// Redaction hook applied to every stdout/stderr line before writing to disk or EventBus (INV-04).
pub type LogRedactorFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

pub(super) struct LogSupervisorParams {
    pub run_id: String,
    pub instance_id: String,
    pub pid: u32,
    pub child: Child,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    pub log_file: PathBuf,
    pub secrets_to_scrub: Vec<String>,
    pub redactor: LogRedactorFn,
    pub events: EventBus,
    pub active_map: Arc<Mutex<BTreeMap<String, ManagedProcessEntry>>>,
    pub hook: Arc<dyn RunLifecycleHook>,
    pub kill_rx: oneshot::Receiver<Duration>,
}

/// Spawns background tasks that read stdout/stderr, scrub credentials, append to `log_file`,
/// publish 50ms `McLogBatch` events, and observe exit / graceful termination.
pub(super) fn spawn_log_and_exit_supervisor(params: LogSupervisorParams) {
    let LogSupervisorParams {
        run_id,
        instance_id,
        pid,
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
    } = params;

    let (line_tx, mut line_rx) = mpsc::channel::<String>(1024);

    if let Some(out) = stdout {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = stderr {
        let tx = line_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(line_tx);

    tokio::spawn(async move {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
            .await
            .ok();

        let mut batch: Vec<String> = Vec::with_capacity(LOG_BATCH_MAX_LINES);
        let mut seq: u64 = 0;
        let mut ticker = tokio::time::interval(LOG_BATCH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut log_closed = false;
        let mut exit_code: Option<i32> = None;
        let mut child_exited = false;

        loop {
            if child_exited && log_closed {
                break;
            }

            tokio::select! {
                maybe_line = line_rx.recv(), if !log_closed => {
                    match maybe_line {
                        Some(raw_line) => {
                            let scrubbed = scrub_line(&raw_line, &secrets_to_scrub, &redactor);
                            if let Some(ref mut f) = file {
                                let _ = f.write_all(scrubbed.as_bytes()).await;
                                let _ = f.write_all(b"\n").await;
                            }
                            batch.push(scrubbed);
                            if batch.len() >= LOG_BATCH_MAX_LINES {
                                flush_log_batch(&events, &run_id, &mut seq, &mut batch, &mut file).await;
                            }
                        }
                        None => {
                            log_closed = true;
                            flush_log_batch(&events, &run_id, &mut seq, &mut batch, &mut file).await;
                        }
                    }
                }
                _ = ticker.tick(), if !batch.is_empty() => {
                    flush_log_batch(&events, &run_id, &mut seq, &mut batch, &mut file).await;
                }
                status_res = child.wait(), if !child_exited => {
                    exit_code = status_res.ok().and_then(|s| s.code());
                    child_exited = true;
                }
                Ok(grace) = &mut kill_rx, if !child_exited => {
                    send_graceful_terminate(pid);
                    match tokio::time::timeout(grace, child.wait()).await {
                        Ok(status_res) => {
                            exit_code = status_res.ok().and_then(|s| s.code());
                            child_exited = true;
                        }
                        Err(_) => {
                            let _ = child.kill().await;
                            exit_code = child.wait().await.ok().and_then(|s| s.code());
                            child_exited = true;
                        }
                    }
                }
            }
        }

        flush_log_batch(&events, &run_id, &mut seq, &mut batch, &mut file).await;
        {
            let mut active = active_map.lock().await;
            active.remove(&run_id);
        }

        let _ = hook.on_exited(&run_id, exit_code).await;
        events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id,
                instance_id,
                state: RunState::Exited,
                exit_code,
                message: None,
            },
        );
    });
}

fn scrub_line(raw: &str, secrets: &[String], redactor: &LogRedactorFn) -> String {
    let mut line = redactor(raw);
    for secret in secrets {
        if !secret.is_empty() && line.contains(secret) {
            line = line.replace(secret, "<REDACTED:mc_token>");
        }
    }
    line
}

async fn flush_log_batch(
    events: &EventBus,
    run_id: &str,
    seq: &mut u64,
    batch: &mut Vec<String>,
    file: &mut Option<tokio::fs::File>,
) {
    if let Some(ref mut f) = file {
        let _ = f.flush().await;
    }
    if batch.is_empty() {
        return;
    }
    *seq += 1;
    let lines = std::mem::take(batch);
    events.publish_typed(
        TOPIC_MC_LOG_BATCH,
        &McLogBatch {
            run_id: run_id.to_string(),
            seq: *seq,
            dropped_frames: 0,
            lines,
        },
    );
}
