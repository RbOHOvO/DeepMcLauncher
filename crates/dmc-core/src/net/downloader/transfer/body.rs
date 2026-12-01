//! 将 HTTP 正文流写入已绑定的暂存句柄，保留切源检查点并累计流式指纹。

use std::io::SeekFrom;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::Response;
use tokio::fs::File;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::time::Instant;

use super::{AttemptError, FileProgress, MirrorAttempt};
use crate::error::{DmcError, ErrorCode};
use crate::net::downloader::verify::StreamingHasher;
use crate::net::sanitize_reqwest_error;

const WRITE_BUFFER_BYTES: usize = 64 * 1024;
const IDLE_FLUSH_INTERVAL: Duration = Duration::from_millis(25);
const SLOW_MIRROR_GRACE_SECS: u64 = 10;
const MIN_MIRROR_BYTES_PER_SEC: u64 = 16 * 1024;

impl MirrorAttempt<'_> {
    pub(super) async fn write_body(
        &self,
        staged: &mut File,
        response: Response,
        write_offset: u64,
        progress: &mut FileProgress<'_>,
    ) -> Result<(u64, Option<String>), AttemptError> {
        if write_offset == 0 {
            staged.set_len(0).await?;
        }
        staged.seek(SeekFrom::Start(write_offset)).await?;
        let mut writer = BufWriter::with_capacity(WRITE_BUFFER_BYTES, staged);
        // 续传的哈希必须包含已有前缀，因此只对从零开始的下载使用流式哈希。
        let mut hasher = if write_offset == 0 && self.plan.item.allow_mirrors {
            self.plan.item.hash.as_ref().map(StreamingHasher::from_spec)
        } else {
            None
        };
        let mut written = 0;
        let started = Instant::now();
        let check_speed = !self.mirror.mirror.is_official()
            && self.downloader.mirrors.has_multiple_active_mirrors()
            && self
                .downloader
                .client
                .limiter()
                .limit_bytes_per_sec()
                .is_none();

        let mut stream = response.bytes_stream();
        loop {
            let Some(chunk) = self.next_chunk(&mut stream, &mut writer).await? else {
                break;
            };
            if chunk.is_empty() {
                continue;
            }
            if let Err(reason) = self.throttle(chunk.len()).await {
                let _ = writer.flush().await;
                return Err(reason);
            }
            writer.write_all(&chunk).await?;
            if let Some(hasher) = &mut hasher {
                hasher.update(&chunk);
            }

            let bytes = chunk.len() as u64;
            written += bytes;
            progress.accounted_bytes += bytes;
            progress.metrics.add_completed_bytes(bytes);

            if check_speed && is_slow(written, started.elapsed()) {
                let _ = writer.flush().await;
                return Err(DmcError::network(format!(
                    "Mirror {} stalled below 16 KiB/s; failing over",
                    self.mirror.mirror.id()
                ))
                .into());
            }
        }
        writer.flush().await?;
        Ok((written, hasher.map(StreamingHasher::finalize_hex)))
    }

    async fn next_chunk(
        &self,
        stream: &mut (impl Stream<Item = reqwest::Result<Bytes>> + Unpin),
        writer: &mut BufWriter<&mut File>,
    ) -> Result<Option<Bytes>, AttemptError> {
        loop {
            let next = tokio::select! {
                biased;
                reason = self.cancelled() => {
                    let _ = writer.flush().await;
                    return Err(reason);
                }
                result = tokio::time::timeout(self.downloader.config.chunk_idle_timeout, stream.next()) => result,
                // 慢连接在关闭镜像前也要留下可续传的字节，不能等缓冲区写满。
                () = tokio::time::sleep(IDLE_FLUSH_INTERVAL), if !writer.buffer().is_empty() => {
                    writer.flush().await?;
                    continue;
                }
            };
            let reason = match next {
                Ok(Some(Ok(chunk))) => return Ok(Some(chunk)),
                Ok(None) => return Ok(None),
                Ok(Some(Err(err))) => sanitize_reqwest_error("Stream read interrupted", &err),
                Err(_) => DmcError::network(format!(
                    "Stream idle timeout on mirror {}",
                    self.mirror.mirror.id()
                )),
            };
            let _ = writer.flush().await;
            return Err(reason.into());
        }
    }

    async fn throttle(&self, bytes: usize) -> Result<(), AttemptError> {
        let limiter = self.downloader.client.limiter();
        let result = tokio::select! {
            biased;
            reason = self.cancelled() => return Err(reason),
            result = limiter.acquire(bytes, self.global_cancel) => result,
        };
        result.map_err(|error| match error.code {
            ErrorCode::Cancelled => AttemptError::GlobalCancelled,
            _ => AttemptError::UpstreamFailed(error),
        })
    }
}

fn is_slow(bytes_written: u64, elapsed: Duration) -> bool {
    let seconds = elapsed.as_secs();
    seconds >= SLOW_MIRROR_GRACE_SECS && bytes_written / seconds < MIN_MIRROR_BYTES_PER_SEC
}
