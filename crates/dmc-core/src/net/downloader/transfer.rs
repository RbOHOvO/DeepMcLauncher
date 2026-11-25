//! 单镜像 HTTP 流式传输引擎：`206 Partial Content` 强校验续传、64 KiB 缓冲静默刷盘与 `429` 释锁退避。
//!
//! 负责单个文件在选定镜像源上的具体落盘过程：支持 `Range` 断点续传、全量下载时边写盘边做内存流式哈希、
//! 25ms 空闲自动刷盘（保证慢连接被热切源时 `.part` 字节已落盘可供下一源续传）以及 `429` 睡眠前主动归还并发信号量。

use std::io::SeekFrom;
use std::sync::atomic::Ordering;

use futures_util::StreamExt;
use reqwest::header::{RANGE, RETRY_AFTER};
use reqwest::StatusCode;
use tokio::fs::File;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, ErrorCode};
use crate::net::downloader::progress::SharedBatchMetrics;
use crate::net::downloader::verify::{
    validate_206_content_range, verify_staged_file, StreamingHasher,
};
use crate::net::downloader::MultiSourceDownloader;
use crate::net::mirrors::{ActiveMirrorSnapshot, BmclapiMirror};
use crate::net::{redact_url_for_diagnostics, sanitize_reqwest_error};
use crate::types::DownloadItem;

/// 下载检查点路径与完整性校验接口。
pub use crate::net::downloader::verify::{part_path_for, verify_file_hash};

/// 单个镜像尝试可能达到的传输状态。
pub(crate) enum AttemptOutcome {
    /// 文件已完整接收并通过校验。
    Downloaded,
    /// 本次尝试使用的镜像已关闭。
    MirrorDisabled,
    /// 调用者已取消下载。
    GlobalCancelled,
    /// 当前下载批次已停止。
    BatchStopped,
    /// 镜像或传输过程出错，可以尝试下一个来源。
    UpstreamFailed(DmcError),
}

impl MultiSourceDownloader {
    #[allow(clippy::too_many_arguments)]
    /// 从一个镜像续传到已绑定的暂存句柄，并检查最终内容。
    pub(crate) async fn attempt_on_mirror(
        &self,
        item: &DownloadItem,
        staged: &mut File,
        target_url: &str,
        mirror_snap: &ActiveMirrorSnapshot,
        metrics: &SharedBatchMetrics,
        accounted_bytes: &mut u64,
        added_dynamic_total: &mut bool,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> AttemptOutcome {
        let mut rate_limit_attempt = 0_u32;
        let mut retried_after_416 = false;

        loop {
            let global_sem = self.current_global_semaphore();
            let global_permit = tokio::select! {
                biased;
                _ = global_cancel.cancelled() => return AttemptOutcome::GlobalCancelled,
                _ = batch_stop.cancelled() => return AttemptOutcome::BatchStopped,
                _ = mirror_snap.cancel_token.cancelled() => return AttemptOutcome::MirrorDisabled,
                p = global_sem.acquire_owned() => match p {
                    Ok(guard) => guard,
                    Err(_) => return AttemptOutcome::BatchStopped,
                },
            };

            let mirror_permit = tokio::select! {
                biased;
                _ = global_cancel.cancelled() => return AttemptOutcome::GlobalCancelled,
                _ = batch_stop.cancelled() => return AttemptOutcome::BatchStopped,
                _ = mirror_snap.cancel_token.cancelled() => return AttemptOutcome::MirrorDisabled,
                p = mirror_snap.semaphore.acquire() => match p {
                    Ok(guard) => guard,
                    Err(_) => return AttemptOutcome::MirrorDisabled,
                },
            };

            let resume_offset = match staged.metadata().await {
                Ok(meta) => meta.len(),
                Err(err) => return AttemptOutcome::UpstreamFailed(err.into()),
            };

            if resume_offset != *accounted_bytes {
                if resume_offset > *accounted_bytes {
                    metrics.add_completed_bytes(resume_offset - *accounted_bytes);
                } else {
                    metrics.sub_completed_bytes(*accounted_bytes - resume_offset);
                }
                *accounted_bytes = resume_offset;
            }

            let http_client = self.client.current_http();
            let mut req = http_client.get(target_url);
            if resume_offset > 0 {
                req = req.header(RANGE, format!("bytes={resume_offset}-"));
            }

            let resp_res = tokio::select! {
                biased;
                _ = global_cancel.cancelled() => return AttemptOutcome::GlobalCancelled,
                _ = batch_stop.cancelled() => return AttemptOutcome::BatchStopped,
                _ = mirror_snap.cancel_token.cancelled() => return AttemptOutcome::MirrorDisabled,
                res = tokio::time::timeout(self.client.request_timeout(), req.send()) => res,
            };

            let resp = match resp_res {
                Ok(Ok(r)) => r,
                Ok(Err(err)) => {
                    return AttemptOutcome::UpstreamFailed(sanitize_reqwest_error(
                        "Mirror HTTP request failed",
                        &err,
                    ));
                }
                Err(_) => {
                    return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                        "Mirror HTTP request timed out ({})",
                        redact_url_for_diagnostics(target_url)
                    )));
                }
            };

            let status = resp.status();

            if status == StatusCode::TOO_MANY_REQUESTS {
                if rate_limit_attempt < self.config.max_rate_limit_retries {
                    let retry_after = resp
                        .headers()
                        .get(RETRY_AFTER)
                        .and_then(|v| v.to_str().ok());
                    let wait = BmclapiMirror::compute_rate_limit_backoff(
                        rate_limit_attempt,
                        retry_after,
                        self.config.rate_limit_base_backoff,
                    );
                    rate_limit_attempt += 1;

                    // 在进入 429 退避睡眠前必须先释放单镜像与全局并发信号量，绝不能占着坑位干睡拖慢其他镜像上的文件。
                    drop(resp);
                    drop(mirror_permit);
                    drop(global_permit);

                    tokio::select! {
                        biased;
                        _ = global_cancel.cancelled() => return AttemptOutcome::GlobalCancelled,
                        _ = batch_stop.cancelled() => return AttemptOutcome::BatchStopped,
                        _ = mirror_snap.cancel_token.cancelled() => return AttemptOutcome::MirrorDisabled,
                        _ = tokio::time::sleep(wait) => continue,
                    }
                }
                return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                    "Mirror {} rate limited (HTTP 429)",
                    mirror_snap.mirror.id()
                )));
            }

            // HTTP 416 说明本地 `.part` 长度已达到或超过远端文件：先尝试直接校验提交，若损坏则清空 `.part` 从头重下一次。
            if status == StatusCode::RANGE_NOT_SATISFIABLE
                && resume_offset > 0
                && !retried_after_416
            {
                retried_after_416 = true;
                if let Ok(true) = verify_staged_file(item, staged, resume_offset, None).await {
                    return AttemptOutcome::Downloaded;
                }
                if let Err(err) = staged.set_len(0).await {
                    return AttemptOutcome::UpstreamFailed(err.into());
                }
                metrics.sub_completed_bytes(*accounted_bytes);
                *accounted_bytes = 0;
                continue;
            }

            if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
                return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                    "Mirror {} returned HTTP {} for {}",
                    mirror_snap.mirror.id(),
                    status.as_u16(),
                    redact_url_for_diagnostics(target_url)
                )));
            }

            // 追加写入 `.part` 前严格核验 RFC 9110 `Content-Range` 起止偏移与总长，防止残次网关返回错位片段写坏文件。
            if status == StatusCode::PARTIAL_CONTENT {
                if let Err(reason) =
                    validate_206_content_range(resp.headers(), resume_offset, item.expected_size)
                {
                    return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                        "Mirror {} returned invalid HTTP 206 Content-Range ({reason}) for {}",
                        mirror_snap.mirror.id(),
                        redact_url_for_diagnostics(target_url)
                    )));
                }
            }

            let is_append = status == StatusCode::PARTIAL_CONTENT && resume_offset > 0;
            if !is_append && *accounted_bytes > 0 {
                metrics.sub_completed_bytes(*accounted_bytes);
                *accounted_bytes = 0;
            }

            if item.expected_size.is_none() && !*added_dynamic_total {
                if let Some(cl) = resp.content_length() {
                    let full_len = if is_append { resume_offset + cl } else { cl };
                    metrics.total_bytes.fetch_add(full_len, Ordering::Relaxed);
                    *added_dynamic_total = true;
                }
            }

            if !is_append {
                if let Err(err) = staged.set_len(0).await {
                    return AttemptOutcome::UpstreamFailed(err.into());
                }
            }
            let write_offset = if is_append { resume_offset } else { 0 };
            if let Err(err) = staged.seek(SeekFrom::Start(write_offset)).await {
                return AttemptOutcome::UpstreamFailed(err.into());
            }
            let mut writer = BufWriter::with_capacity(64 * 1024, &mut *staged);
            let mut streaming_hasher = if !is_append {
                item.hash.as_ref().map(StreamingHasher::from_spec)
            } else {
                None
            };
            let mut written_this_attempt: u64 = 0;

            let mut stream = resp.bytes_stream();
            loop {
                let next_chunk = tokio::select! {
                    biased;
                    _ = global_cancel.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::GlobalCancelled;
                    }
                    _ = batch_stop.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::BatchStopped;
                    }
                    _ = mirror_snap.cancel_token.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::MirrorDisabled;
                    }
                    res = tokio::time::timeout(self.config.chunk_idle_timeout, stream.next()) => res,
                    // 64 KiB 缓冲兼顾高吞吐；当上游超过 25ms 无新分片且缓冲非空时主动落盘，确保热切源或探针能读到最新 `.part` 进度。
                    () = tokio::time::sleep(std::time::Duration::from_millis(25)), if !writer.buffer().is_empty() => {
                        if let Err(err) = writer.flush().await {
                            return AttemptOutcome::UpstreamFailed(DmcError::from(err));
                        }
                        continue;
                    }
                };

                let chunk = match next_chunk {
                    Ok(Some(Ok(bytes))) => bytes,
                    Ok(Some(Err(err))) => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::UpstreamFailed(sanitize_reqwest_error(
                            "Stream read interrupted",
                            &err,
                        ));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                            "Stream idle timeout on mirror {}",
                            mirror_snap.mirror.id()
                        )));
                    }
                };

                if chunk.is_empty() {
                    continue;
                }

                let throttle_res = tokio::select! {
                    biased;
                    _ = global_cancel.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::GlobalCancelled;
                    }
                    _ = batch_stop.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::BatchStopped;
                    }
                    _ = mirror_snap.cancel_token.cancelled() => {
                        let _ = writer.flush().await;
                        return AttemptOutcome::MirrorDisabled;
                    }
                    r = self.client.limiter().acquire(chunk.len(), global_cancel) => r,
                };
                if let Err(err) = throttle_res {
                    let _ = writer.flush().await;
                    if err.code == ErrorCode::Cancelled {
                        return AttemptOutcome::GlobalCancelled;
                    }
                    return AttemptOutcome::UpstreamFailed(err);
                }

                if let Err(err) = writer.write_all(&chunk).await {
                    return AttemptOutcome::UpstreamFailed(DmcError::from(err));
                }
                if let Some(ref mut h) = streaming_hasher {
                    h.update(&chunk);
                }

                let n = chunk.len() as u64;
                written_this_attempt += n;
                *accounted_bytes += n;
                metrics.add_completed_bytes(n);
            }

            if let Err(err) = writer.flush().await {
                return AttemptOutcome::UpstreamFailed(DmcError::from(err));
            }
            drop(writer);
            drop(mirror_permit);
            drop(global_permit);

            let final_len = if is_append {
                resume_offset + written_this_attempt
            } else {
                written_this_attempt
            };
            let computed_hex = streaming_hasher.map(StreamingHasher::finalize_hex);

            match verify_staged_file(item, staged, final_len, computed_hex.as_deref()).await {
                Ok(true) => return AttemptOutcome::Downloaded,
                Ok(false) => {
                    if let Err(err) = staged.set_len(0).await {
                        return AttemptOutcome::UpstreamFailed(err.into());
                    }
                    metrics.sub_completed_bytes(*accounted_bytes);
                    *accounted_bytes = 0;
                    return AttemptOutcome::UpstreamFailed(DmcError::hash_mismatch(format!(
                        "Integrity verification failed on mirror {} for {}",
                        mirror_snap.mirror.id(),
                        item.dest_path.display()
                    )));
                }
                Err(err) => return AttemptOutcome::UpstreamFailed(err),
            }
        }
    }
}
