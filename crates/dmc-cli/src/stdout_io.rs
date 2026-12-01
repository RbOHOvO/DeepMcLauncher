//! `dmc` 命令行可取消标准输出流与非阻塞退出辅助（防慢/满管道死锁、残行拼接与运行时挂起）。

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dmc_cli::client::DmcClient;
use dmc_core::{CallResponse, DmcError, DmcResult};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const SSE_OUTPUT_BUFFER: usize = 64;

/// 订阅桌面 SSE 事件并经有界通道与可取消后台写线程逐行输出 NDJSON。
pub(crate) async fn stream_events_async(
    client: &DmcClient,
    topics: Option<&str>,
    cancel: &CancellationToken,
    stdout_tainted: &Arc<AtomicBool>,
) -> DmcResult<()> {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(SSE_OUTPUT_BUFFER);
    let writer_cancel = cancel.clone();
    let writer_tainted = Arc::clone(stdout_tainted);
    let writer = tokio::task::spawn_blocking(move || -> DmcResult<()> {
        while let Some(line) = rx.blocking_recv() {
            write_stdout_cancellable(&line, &writer_cancel, &writer_tainted)?;
        }
        Ok(())
    });
    let stream_cancel = cancel.child_token();
    let producer = client.stream_events(topics, &stream_cancel, tx);
    finish_stream(producer, writer, &stream_cancel, stdout_tainted).await
}

async fn finish_stream(
    producer: impl std::future::Future<Output = DmcResult<()>>,
    mut writer: tokio::task::JoinHandle<DmcResult<()>>,
    cancel: &CancellationToken,
    stdout_tainted: &AtomicBool,
) -> DmcResult<()> {
    tokio::pin!(producer);
    let recv_res = tokio::select! {
        result = &mut producer => result,
        result = &mut writer => {
            let result = result.map_err(|_| DmcError::internal("事件输出任务异常结束。"))?;
            if result.is_err() {
                cancel.cancel();
                return result;
            }
            return producer.await;
        }
    };
    let write_res = tokio::select! {
        res = &mut writer => {
            res.map_err(|_| DmcError::internal("事件输出任务异常结束。"))?
        }
        () = async {
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(120)).await;
        } => {
            stdout_tainted.store(true, Ordering::SeqCst);
            Err(DmcError::cancelled("已取消命令行等待。"))
        }
    };
    write_res.and(recv_res)
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix::write_stdout_cancellable;

#[cfg(not(unix))]
pub(crate) fn write_stdout_cancellable(
    bytes: &[u8],
    cancel: &CancellationToken,
    stdout_tainted: &AtomicBool,
) -> DmcResult<()> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消命令行等待。"));
    }
    let mut stdout = io::stdout().lock();
    if let Err(err) = stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        stdout_tainted.store(true, Ordering::SeqCst);
        return Err(err.into());
    }
    Ok(())
}

/// 统一编码命令终态退出码；若后台写线程仍滞留或曾写出半行残帧，改向 `stderr` 报错并立即终止进程。
pub(crate) fn finish(
    result: DmcResult<Option<Value>>,
    non_blocking_exit: bool,
    stdout_tainted: &AtomicBool,
) -> ExitCode {
    let (response, code) = match result {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(value)) => (CallResponse::success(value), 0),
        Err(error) => {
            let code = error.exit_code() as u8;
            (CallResponse::failure(error), code)
        }
    };
    if non_blocking_exit {
        if let Ok(mut line) = serde_json::to_vec(&response) {
            line.push(b'\n');
            let line: Arc<[u8]> = line.into();
            if stdout_tainted.load(Ordering::SeqCst)
                || !write_before_exit(io::stdout(), Arc::clone(&line))
            {
                write_before_exit(io::stderr(), line);
                std::process::exit(i32::from(code));
            }
        }
        return ExitCode::from(code);
    }
    match write_json(&response) {
        Ok(()) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

// A full pipe can block inside write_all or flush. Only the detached writer waits on I/O.
fn write_before_exit(mut output: impl Write + Send + 'static, line: Arc<[u8]>) -> bool {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let written = output.write_all(&line).and_then(|()| output.flush());
        let _ = done.send(written.is_ok());
    });
    result
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or(false)
}

fn write_json(value: &impl Serialize) -> DmcResult<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut stdout = io::stdout().lock();
    stdout.write_all(&line)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_event_stream_exits_on_original_writer_error() {
        let writer = tokio::spawn(async { Err(DmcError::internal("broken pipe from writer")) });
        let token = CancellationToken::new();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            finish_stream(
                std::future::pending(),
                writer,
                &token,
                &AtomicBool::new(false),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().message, "broken pipe from writer");
        assert!(token.is_cancelled());
    }

    #[test]
    fn final_status_deadline_expires_while_writer_is_blocked() {
        struct BlockedWriter(std::sync::mpsc::Receiver<()>);
        impl Write for BlockedWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.recv().unwrap();
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (release, blocked) = std::sync::mpsc::channel();
        assert!(!write_before_exit(
            BlockedWriter(blocked),
            Arc::from(&b"status"[..])
        ));
        release.send(()).unwrap();
    }
}
