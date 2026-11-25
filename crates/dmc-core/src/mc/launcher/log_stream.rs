//! 游戏子进程非 UTF-8 容错日志流读取、50ms / 200 行缓冲刷盘与无死锁优雅停机看门狗。
//! Lossy byte-line stdout/stderr reader, 50ms / 200-line `BufWriter` batching, and deadlock-free exit supervisor.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aho_corasick::{AhoCorasick, MatchKind};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::Instant;

use super::{send_force_kill, send_graceful_terminate, ManagedProcessEntry, RunLifecycleHook};
use crate::events::{
    EventBus, McLogBatch, McProcessStateEvent, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE,
};
use crate::types::RunState;

const LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
const LOG_BATCH_MAX_LINES: usize = 200;
/// Cap individual raw log lines at 64 KiB so pathological single-line dumps cannot OOM.
const MAX_LOG_LINE_BYTES: usize = 64 * 1024;
/// Post-exit pipe drain ceiling so a grandchild inheriting stdout/stderr never wedges `active_runs`.
const POST_EXIT_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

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

/// Reads raw byte lines (bounded to 64 KiB each) and decodes via `String::from_utf8_lossy`
/// so GBK / CP936 or arbitrary non-UTF-8 bytes never kill the log reader or block the JVM pipe.
async fn pipe_reader_lossy<R: AsyncRead + Unpin>(reader: R, tx: mpsc::Sender<String>) {
    let mut buf_reader = BufReader::with_capacity(16 * 1024, reader);
    let mut line_buf: Vec<u8> = Vec::with_capacity(512);

    loop {
        line_buf.clear();
        let mut hit_newline = false;
        let mut eof = false;

        while line_buf.len() < MAX_LOG_LINE_BYTES {
            let available = match buf_reader.fill_buf().await {
                Ok([]) => {
                    eof = true;
                    break;
                }
                Ok(chunk) => chunk,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    eof = true;
                    break;
                }
            };

            let remaining_cap = MAX_LOG_LINE_BYTES - line_buf.len();
            if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
                let copy_len = nl_pos.min(remaining_cap);
                line_buf.extend_from_slice(&available[..copy_len]);
                buf_reader.consume(nl_pos + 1);
                hit_newline = true;
                break;
            } else {
                let consume_len = available.len().min(remaining_cap);
                line_buf.extend_from_slice(&available[..consume_len]);
                buf_reader.consume(consume_len);
                if line_buf.len() >= MAX_LOG_LINE_BYTES {
                    break;
                }
            }
        }

        if eof && line_buf.is_empty() {
            break;
        }

        if line_buf.last() == Some(&b'\n') {
            line_buf.pop();
        }
        if line_buf.last() == Some(&b'\r') {
            line_buf.pop();
        }

        let decoded = String::from_utf8_lossy(&line_buf).into_owned();
        if tx.send(decoded).await.is_err() {
            break;
        }

        if eof && !hit_newline {
            break;
        }
    }
}

fn build_unregistered_secret_matcher(
    secrets_to_scrub: Vec<String>,
    redactor: &LogRedactorFn,
) -> Option<(AhoCorasick, Vec<&'static str>)> {
    let mut filtered: Vec<String> = secrets_to_scrub
        .into_iter()
        .filter(|s| !s.is_empty() && redactor(s).contains(s.as_str()))
        .collect();
    if filtered.is_empty() {
        return None;
    }
    filtered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    filtered.dedup();
    let replacements = vec!["<REDACTED:mc_token>"; filtered.len()];
    let ac = AhoCorasick::builder()
        .match_kind(MatchKind::LeftmostLongest)
        .build(&filtered)
        .ok()?;
    Some((ac, replacements))
}

/// Spawns background tasks that read stdout/stderr, scrub credentials, buffer-append to `log_file`,
/// publish 50ms `McLogBatch` events, and observe exit / non-blocking graceful termination.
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
        tokio::spawn(pipe_reader_lossy(out, tx));
    }
    if let Some(err) = stderr {
        let tx = line_tx.clone();
        tokio::spawn(pipe_reader_lossy(err, tx));
    }
    drop(line_tx);

    let extra_matcher = build_unregistered_secret_matcher(secrets_to_scrub, &redactor);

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
                            let scrubbed = scrub_line(&raw_line, extra_matcher.as_ref(), &redactor);
                            if let Some(ref mut writer) = file {
                                let _ = writer.write_all(scrubbed.as_bytes()).await;
                                let _ = writer.write_all(b"\n").await;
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
                    kill_deadline = None;
                    if !log_closed {
                        post_exit_drain_deadline = Some(Instant::now() + POST_EXIT_PIPE_DRAIN_TIMEOUT);
                    }
                }
                Ok(grace) = &mut kill_rx, if !stop_requested && !child_exited => {
                    stop_requested = true;
                    send_graceful_terminate(pid);
                    kill_deadline = Some(Instant::now() + grace);
                }
                _ = sleep_until_opt(kill_deadline), if kill_deadline.is_some() && !child_exited => {
                    kill_deadline = None;
                    send_force_kill(pid);
                    let _ = child.start_kill();
                }
                _ = sleep_until_opt(post_exit_drain_deadline), if post_exit_drain_deadline.is_some() && !log_closed => {
                    break;
                }
            }
        }

        flush_log_batch(&events, &run_id, &mut seq, &mut batch, &mut file).await;
        drop(line_rx);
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

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

fn scrub_line(
    raw: &str,
    extra_matcher: Option<&(AhoCorasick, Vec<&'static str>)>,
    redactor: &LogRedactorFn,
) -> String {
    let line = redactor(raw);
    match extra_matcher {
        Some((ac, replacements)) if ac.is_match(&line) => ac.replace_all(&line, replacements),
        _ => line,
    }
}

async fn flush_log_batch(
    events: &EventBus,
    run_id: &str,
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
