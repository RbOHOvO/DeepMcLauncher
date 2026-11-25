//! 多源并发下载器门面（`MultiSourceDownloader`），支持运行时并发信号量热替换与 100ms 进度聚合。
//! Multi-source concurrent downloader facade with hot-swappable concurrency semaphore.

mod failover;
mod progress;
pub mod transfer;
pub mod verify;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use tokio::sync::{Mutex, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::EventBus;
use crate::net::client::NetClient;
use crate::net::downloader::progress::{
    publish_progress_frame, spawn_progress_ticker, SharedBatchMetrics,
};
use crate::net::mirrors::{MirrorRegistry, DEFAULT_BMCLAPI_429_BASE_BACKOFF};
use crate::types::{DownloadItem, DownloadReport, NetworkSettings};

pub use verify::{part_path_for, verify_file_hash};

/// Default progress aggregation interval (100ms per INV-08).
pub const DEFAULT_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Default per-chunk idle read timeout during streaming downloads.
pub const DEFAULT_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// Tunable runtime parameters for [`MultiSourceDownloader`].
#[derive(Debug, Clone)]
pub struct DownloaderConfig {
    pub global_max_concurrency: usize,
    pub progress_interval: Duration,
    pub chunk_idle_timeout: Duration,
    pub max_rate_limit_retries: u32,
    pub rate_limit_base_backoff: Duration,
}

impl Default for DownloaderConfig {
    fn default() -> Self {
        Self {
            global_max_concurrency: 16,
            progress_interval: DEFAULT_PROGRESS_INTERVAL,
            chunk_idle_timeout: DEFAULT_CHUNK_IDLE_TIMEOUT,
            max_rate_limit_retries: 2,
            rate_limit_base_backoff: DEFAULT_BMCLAPI_429_BASE_BACKOFF,
        }
    }
}

/// Multi-source concurrent downloader with `.part` HTTP Range resume, SHA-1/SHA-256 verification,
/// automatic mirror failover, hot mirror cancellation, and 100ms progress aggregation.
#[derive(Debug, Clone)]
pub struct MultiSourceDownloader {
    pub(crate) client: NetClient,
    pub(crate) mirrors: Arc<MirrorRegistry>,
    pub(crate) events: Option<EventBus>,
    pub(crate) config: DownloaderConfig,
    global_max_concurrency: Arc<AtomicUsize>,
    pub(crate) global_semaphore: Arc<RwLock<Arc<Semaphore>>>,
}

impl MultiSourceDownloader {
    pub fn new(
        client: NetClient,
        mirrors: Arc<MirrorRegistry>,
        events: Option<EventBus>,
        config: DownloaderConfig,
    ) -> Self {
        let max_conc = config.global_max_concurrency.clamp(
            NetworkSettings::MIN_CONCURRENCY,
            NetworkSettings::MAX_CONCURRENCY,
        );
        Self {
            client,
            mirrors,
            events,
            config,
            global_max_concurrency: Arc::new(AtomicUsize::new(max_conc)),
            global_semaphore: Arc::new(RwLock::new(Arc::new(Semaphore::new(max_conc)))),
        }
    }

    pub fn with_defaults(
        client: NetClient,
        mirrors: Arc<MirrorRegistry>,
        events: Option<EventBus>,
    ) -> Self {
        Self::new(client, mirrors, events, DownloaderConfig::default())
    }

    pub fn mirrors(&self) -> &Arc<MirrorRegistry> {
        &self.mirrors
    }

    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// Returns the currently configured maximum global concurrency (`1..=128`).
    pub fn max_concurrency(&self) -> usize {
        self.global_max_concurrency.load(Ordering::Relaxed)
    }

    /// Infallibly hot-updates global concurrency for subsequent HTTP transfer attempts.
    pub fn set_max_concurrency(&self, max_concurrency: usize) {
        let clamped = max_concurrency.clamp(
            NetworkSettings::MIN_CONCURRENCY,
            NetworkSettings::MAX_CONCURRENCY,
        );
        self.global_max_concurrency
            .store(clamped, Ordering::Relaxed);
        *self
            .global_semaphore
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Arc::new(Semaphore::new(clamped));
    }

    pub(crate) fn current_global_semaphore(&self) -> Arc<Semaphore> {
        self.global_semaphore
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Hot-toggles a mirror (`"bmclapi"` / `"mojang"`). Disabling immediately cancels in-flight
    /// requests on that mirror so active tasks seamlessly fail over or pause if 0 mirrors remain.
    pub fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> bool {
        self.mirrors.set_mirror_enabled(mirror_id, enabled)
    }

    /// Downloads a single file with full multi-mirror failover, `.part` resume, and hash check.
    pub async fn download_one(
        &self,
        task_id: impl Into<String>,
        item: DownloadItem,
        cancel: CancellationToken,
    ) -> DmcResult<DownloadReport> {
        let tid = task_id.into();
        let label = item
            .dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
            .to_string();
        self.download_batch(tid, label, vec![item], cancel).await
    }

    /// Downloads a batch of items concurrently, publishing aggregated progress at most once per
    /// `config.progress_interval` (default 100ms).
    pub async fn download_batch(
        &self,
        task_id: impl Into<String>,
        label: impl Into<String>,
        items: Vec<DownloadItem>,
        cancel: CancellationToken,
    ) -> DmcResult<DownloadReport> {
        let task_id = task_id.into();
        let label = label.into();
        let started = Instant::now();

        if items.is_empty() {
            return Ok(DownloadReport {
                task_id,
                completed_files: 0,
                skipped_existing: 0,
                total_bytes: 0,
                elapsed_ms: 0,
                fallback_to_official_count: 0,
            });
        }

        if cancel.is_cancelled() {
            return Err(DmcError::cancelled(
                "Batch download cancelled before start.",
            ));
        }

        let initial_total_bytes: u64 = items.iter().filter_map(|i| i.expected_size).sum();
        let metrics = Arc::new(SharedBatchMetrics::new(
            task_id.clone(),
            label,
            items.len(),
            initial_total_bytes,
        ));

        let ticker_stop = CancellationToken::new();
        let ticker_handle = spawn_progress_ticker(
            self.events.clone(),
            self.config.progress_interval,
            Arc::clone(&metrics),
            ticker_stop.clone(),
        );

        let batch_stop = CancellationToken::new();
        let paused_flag = Arc::new(AtomicBool::new(false));
        let first_error: Arc<Mutex<Option<DmcError>>> = Arc::new(Mutex::new(None));

        let task_fanout = self.max_concurrency().max(1).saturating_mul(2).max(4);
        stream::iter(items)
            .for_each_concurrent(task_fanout, |item| {
                let downloader = self.clone();
                let metrics = Arc::clone(&metrics);
                let cancel = cancel.clone();
                let batch_stop = batch_stop.clone();
                let paused_flag = Arc::clone(&paused_flag);
                let first_error = Arc::clone(&first_error);

                async move {
                    if cancel.is_cancelled() || batch_stop.is_cancelled() {
                        return;
                    }

                    if let Err(err) = downloader
                        .process_single_item(&item, &metrics, &cancel, &batch_stop)
                        .await
                    {
                        match err.code {
                            ErrorCode::PausedNoMirror => {
                                paused_flag.store(true, Ordering::SeqCst);
                                batch_stop.cancel();
                            }
                            ErrorCode::Cancelled
                                if batch_stop.is_cancelled() && !cancel.is_cancelled() => {}
                            _ => {
                                let mut slot = first_error.lock().await;
                                if slot.is_none() {
                                    *slot = Some(err);
                                }
                                batch_stop.cancel();
                            }
                        }
                    }
                }
            })
            .await;

        ticker_stop.cancel();
        if let Some(handle) = ticker_handle {
            let _ = handle.await;
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        let final_bytes = metrics.completed_bytes.load(Ordering::Relaxed);
        let speed_bps = final_bytes
            .saturating_mul(1_000)
            .checked_div(elapsed_ms)
            .unwrap_or(final_bytes);

        if cancel.is_cancelled() {
            publish_progress_frame(&self.events, &metrics, speed_bps, "cancelled");
            return Err(DmcError::cancelled(format!(
                "Download task {} cancelled.",
                metrics.task_id
            )));
        }

        if paused_flag.load(Ordering::SeqCst)
            || !self.mirrors.has_any_active_mirror()
                && metrics.completed_files.load(Ordering::Relaxed) < metrics.total_files
        {
            publish_progress_frame(&self.events, &metrics, 0, "PAUSED_NO_MIRROR");
            return Err(DmcError::paused_no_mirror(
                "All download mirrors are disabled; partial .part files are preserved for resume.",
            )
            .with_hint("Re-enable at least one download mirror (e.g. Mojang Official or BMCLAPI) to resume."));
        }

        if let Some(err) = first_error.lock().await.take() {
            publish_progress_frame(&self.events, &metrics, 0, "failed");
            return Err(err);
        }

        publish_progress_frame(&self.events, &metrics, speed_bps, "completed");

        Ok(DownloadReport {
            task_id,
            completed_files: metrics.completed_files.load(Ordering::Relaxed),
            skipped_existing: metrics.skipped_existing.load(Ordering::Relaxed),
            total_bytes: final_bytes,
            elapsed_ms,
            fallback_to_official_count: metrics.fallback_to_official_count.load(Ordering::Relaxed),
        })
    }
}
