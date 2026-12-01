//! 单镜像 HTTP 尝试：获取并发许可，处理限流与断点响应，校验完成的暂存文件。

mod body;

use std::time::Duration;

use super::gate::TransferPermit;
use super::staging::StagedDownload;
use reqwest::header::{RANGE, RETRY_AFTER};
use reqwest::{Response, StatusCode};
use tokio::sync::SemaphorePermit;
use tokio_util::sync::CancellationToken;

use super::progress::SharedBatchMetrics;
use super::resume::{recover_after_416, verify_body, BodyDecision, RangeRecovery};
use super::verify::validate_206_content_range;
use super::DownloadPlan;
use super::MultiSourceDownloader;
use crate::error::{DmcError, DmcResult};
use crate::net::mirrors::{ActiveMirrorSnapshot, BmclapiMirror};
use crate::net::{redact_url_for_diagnostics, sanitize_reqwest_error};

/// 下载检查点路径与完整性校验接口。
pub use super::verify::{part_path_for, verify_file_hash};

enum HopOutcome {
    Complete,
    Redirect(url::Url),
}

pub(super) enum AttemptError {
    MirrorDisabled,
    GlobalCancelled,
    BatchStopped,
    UpstreamFailed(DmcError),
}

impl From<DmcError> for AttemptError {
    fn from(error: DmcError) -> Self {
        Self::UpstreamFailed(error)
    }
}

impl From<std::io::Error> for AttemptError {
    fn from(error: std::io::Error) -> Self {
        Self::UpstreamFailed(error.into())
    }
}

/// 同一文件跨镜像沿用同一份进度，切源重下时只修正差额。
pub(super) struct FileProgress<'a> {
    pub(super) metrics: &'a SharedBatchMetrics,
    pub(super) accounted_bytes: u64,
    pub(super) inferred_total: u64,
}

impl FileProgress<'_> {
    fn set_completed(&mut self, bytes: u64) {
        if bytes > self.accounted_bytes {
            self.metrics
                .add_completed_bytes(bytes - self.accounted_bytes);
        } else if bytes < self.accounted_bytes {
            self.metrics
                .sub_completed_bytes(self.accounted_bytes - bytes);
        }
        self.accounted_bytes = bytes;
    }

    fn set_inferred_total(&mut self, bytes: u64) {
        self.metrics
            .update_inferred_total(&mut self.inferred_total, bytes);
    }
}

pub(super) struct MirrorAttempt<'a> {
    pub(super) downloader: &'a MultiSourceDownloader,
    pub(super) plan: &'a DownloadPlan,
    pub(super) target_url: &'a str,
    pub(super) mirror: &'a ActiveMirrorSnapshot,
    pub(super) global_cancel: &'a CancellationToken,
    pub(super) batch_stop: &'a CancellationToken,
}

impl MirrorAttempt<'_> {
    pub(super) async fn download(
        &self,
        staged: &mut StagedDownload,
        progress: &mut FileProgress<'_>,
    ) -> Result<(), AttemptError> {
        let mut url = self.target_url.to_owned();
        let mut mirror = self.mirror.clone();
        // Match the default reqwest hop limit, including redirects within the same provider.
        for _ in 0..=10 {
            let hop = MirrorAttempt {
                target_url: &url,
                mirror: &mirror,
                downloader: self.downloader,
                plan: self.plan,
                global_cancel: self.global_cancel,
                batch_stop: self.batch_stop,
            };
            match hop.download_one_hop(staged, progress).await? {
                HopOutcome::Redirect(next) => {
                    if let Some(id) = self.downloader.mirrors.explicit_provider(&next) {
                        mirror = self
                            .downloader
                            .mirrors
                            .active_snapshots()
                            .into_iter()
                            .find(|s| s.mirror.id() == id)
                            .ok_or(AttemptError::MirrorDisabled)?;
                    }
                    // An unclassified CDN redirect remains part of the originating provider's transfer.
                    url = next.into();
                }
                HopOutcome::Complete => return Ok(()),
            }
        }
        Err(DmcError::network("Download exceeded the maximum number of redirects.").into())
    }

    async fn download_one_hop(
        &self,
        staged: &mut StagedDownload,
        progress: &mut FileProgress<'_>,
    ) -> Result<HopOutcome, AttemptError> {
        let mut rate_limit_attempt = 0;
        let mut retried_from_zero = false;
        loop {
            let permits = self.acquire_permits().await?;
            let resume_offset = staged.file.metadata().await?.len();
            progress.set_completed(resume_offset);
            let response = self.request(resume_offset).await?;
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|raw| response.url().join(raw).ok())
                    .filter(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                    .ok_or_else(|| {
                        DmcError::network("Download returned an invalid redirect location.")
                    })?;
                return Ok(HopOutcome::Redirect(location));
            }
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                let wait = self.retry_delay(&response, rate_limit_attempt)?;
                rate_limit_attempt += 1;
                // 退避期间释放连接和两级许可，其他下载可以立即使用这些并发槽。
                drop(response);
                drop(permits);
                tokio::select! {
                    biased;
                    reason = self.cancelled() => return Err(reason),
                    () = tokio::time::sleep(wait) => continue,
                }
            }

            // 416 没有正文能证明检查点属于当前内容；校验失败后至多从零重试一次。
            if response.status() == StatusCode::RANGE_NOT_SATISFIABLE
                && resume_offset > 0
                && !retried_from_zero
            {
                match recover_after_416(self.plan, &staged.file, resume_offset).await? {
                    RangeRecovery::Verified => {
                        if self.plan.item.expected_size.is_none() {
                            progress.set_inferred_total(resume_offset);
                        }
                        return Ok(HopOutcome::Complete);
                    }
                    RangeRecovery::Restart => {
                        staged.invalidate_checkpoint()?;
                        progress.set_completed(0);
                        progress.set_inferred_total(0);
                        retried_from_zero = true;
                        continue;
                    }
                }
            }

            let append = self.validate_response(&response, resume_offset)?;
            let write_offset = if append { resume_offset } else { 0 };
            progress.set_completed(write_offset);
            if self.plan.item.expected_size.is_none() {
                if let Some(length) = response.content_length() {
                    progress.set_inferred_total(write_offset + length);
                }
            }

            let (written, hash) = self
                .write_body(&mut staged.file, response, write_offset, progress)
                .await?;
            drop(permits);
            match verify_body(
                self.plan,
                staged,
                write_offset + written,
                hash.as_deref(),
                append,
                retried_from_zero,
            )
            .await?
            {
                BodyDecision::Publish => return Ok(HopOutcome::Complete),
                BodyDecision::Restart => {
                    progress.set_completed(0);
                    retried_from_zero = true;
                    continue;
                }
                BodyDecision::Fail => progress.set_completed(0),
            }
            return Err(DmcError::hash_mismatch(format!(
                "Integrity verification failed on mirror {} for {}",
                self.mirror.mirror.id(),
                self.plan.item.dest_path.display()
            ))
            .into());
        }
    }

    async fn cancelled(&self) -> AttemptError {
        tokio::select! {
            biased;
            _ = self.global_cancel.cancelled() => AttemptError::GlobalCancelled,
            _ = self.batch_stop.cancelled() => AttemptError::BatchStopped,
            _ = self.mirror.cancel_token.cancelled() => AttemptError::MirrorDisabled,
        }
    }

    async fn acquire_permits(
        &self,
    ) -> Result<(SemaphorePermit<'_>, TransferPermit<'_>), AttemptError> {
        let global_permit = tokio::select! {
            biased;
            reason = self.cancelled() => return Err(reason),
            permit = self.downloader.gate.acquire() => permit,
        };
        let mirror_permit = tokio::select! {
            biased;
            reason = self.cancelled() => return Err(reason),
            permit = self.mirror.semaphore.acquire() => permit.map_err(|_| AttemptError::MirrorDisabled)?,
        };
        Ok((mirror_permit, global_permit))
    }

    async fn request(&self, resume_offset: u64) -> Result<Response, AttemptError> {
        let mut request = self.downloader.client.download_http().get(self.target_url);
        if resume_offset > 0 {
            request = request.header(RANGE, format!("bytes={resume_offset}-"));
        }
        let timeout = self.downloader.client.request_timeout();
        let result = tokio::select! {
            biased;
            reason = self.cancelled() => return Err(reason),
            result = tokio::time::timeout(timeout, request.send()) => result,
        };
        let response = result
            .map_err(|_| {
                DmcError::network(format!(
                    "Mirror HTTP request timed out ({})",
                    redact_url_for_diagnostics(self.target_url)
                ))
            })?
            .map_err(|err| sanitize_reqwest_error("Mirror HTTP request failed", &err))?;
        Ok(response)
    }

    fn retry_delay(&self, response: &Response, attempt: u32) -> DmcResult<Duration> {
        let config = &self.downloader.config;
        let has_fallback = !self.mirror.mirror.is_official()
            && self.downloader.mirrors.has_multiple_active_mirrors();
        let max_retries = if has_fallback {
            config.max_rate_limit_retries.min(1)
        } else {
            config.max_rate_limit_retries
        };
        if attempt >= max_retries {
            return Err(DmcError::network(format!(
                "Mirror {} rate limited (HTTP 429)",
                self.mirror.mirror.id()
            )));
        }
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok());
        let wait = BmclapiMirror::compute_rate_limit_backoff(
            attempt,
            retry_after,
            config.rate_limit_base_backoff,
        );
        // 有兜底源时跳过较长的限流窗口，避免整批文件逐个干等。
        if has_fallback && wait > Duration::from_secs(3) {
            return Err(DmcError::network(format!(
                "Mirror {} rate limited (HTTP 429); failing over",
                self.mirror.mirror.id()
            )));
        }
        Ok(wait)
    }

    fn validate_response(&self, response: &Response, resume_offset: u64) -> DmcResult<bool> {
        match response.status() {
            StatusCode::OK => Ok(false),
            StatusCode::PARTIAL_CONTENT => {
                // 只有 Content-Range 与已有前缀对齐，才能安全追加到同一个文件。
                validate_206_content_range(
                    response.headers(),
                    resume_offset,
                    self.plan.item.expected_size,
                )
                .map_err(|reason| {
                    DmcError::network(format!(
                        "Mirror {} returned invalid HTTP 206 Content-Range ({reason}) for {}",
                        self.mirror.mirror.id(),
                        redact_url_for_diagnostics(self.target_url)
                    ))
                })?;
                Ok(resume_offset > 0)
            }
            status => Err(DmcError::network(format!(
                "Mirror {} returned HTTP {} for {}",
                self.mirror.mirror.id(),
                status.as_u16(),
                redact_url_for_diagnostics(self.target_url)
            ))),
        }
    }
}
