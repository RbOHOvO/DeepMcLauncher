//! 多源并发下载引擎门面（`MultiSourceDownloader`），统筹并发控制、热切源与 100ms 进度广播。
//!
//! 玩家下载整包资源库或单个客户端 JAR 时均经由本门面调度：内部通过双层信号量（全局并发 + 单镜像并发）控制连接数，
//! 支持运行时无失败热更新最大并发度（`set_max_concurrency`）与镜像源启停（`set_mirror_enabled`），并将高频分片字节增量
//! 按 100ms 节流合并为 `task.progress_batch` 事件发出，防止海量小文件冲垮前端渲染线程（`INV-08`）。

mod failover;
mod progress;
/// 共享下载目标锁及安全暂存。
pub(crate) mod staging;
/// 单镜像下载传输兼容接口。
pub mod transfer;
/// 下载续传路径与文件校验接口。
pub mod verify;

#[cfg(test)]
mod staging_tests;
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

/// 下载检查点路径与完整性校验接口。
pub use verify::{part_path_for, verify_file_hash};

/// 下载进度的默认节流聚合周期（100ms，遵循 `INV-08` 防高频卡顿）。
pub const DEFAULT_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// 流式下载过程中相邻两个数据块的最大空闲读取超时（20s），超时自动切往下一候选源续传。
pub const DEFAULT_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// `MultiSourceDownloader` 的并发、超时与限流退避运行参数。
#[derive(Debug, Clone)]
pub struct DownloaderConfig {
    /// 全局最大并发下载连接数（钳制在 `1..=128`）。
    pub global_max_concurrency: usize,
    /// `task.progress_batch` 事件广播间隔。
    pub progress_interval: Duration,
    /// 流式分片读取空闲超时时间。
    pub chunk_idle_timeout: Duration,
    /// 单个镜像遇到 HTTP `429` 时的最大原地礼貌重试次数（超限后切往下一源）。
    pub max_rate_limit_retries: u32,
    /// 遇到 HTTP `429` 时的初始退避等待基准时长。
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

/// 支持多源故障转移、`.part` 断点续传、`SHA-1`/`SHA-256` 强校验与 100ms 进度聚合的并发下载器。
#[derive(Debug, Clone)]
pub struct MultiSourceDownloader {
    /// 负责请求、代理和带宽限制的共享客户端。
    pub(crate) client: NetClient,
    /// 可热取消的镜像注册表。
    pub(crate) mirrors: Arc<MirrorRegistry>,
    /// 下载进度的共享事件总线。
    pub(crate) events: Option<EventBus>,
    /// 并发、分片及重试配置。
    pub(crate) config: DownloaderConfig,
    global_max_concurrency: Arc<AtomicUsize>,
    /// 当前所有镜像共享的并发信号量。
    pub(crate) global_semaphore: Arc<RwLock<Arc<Semaphore>>>,
}

impl MultiSourceDownloader {
    /// 使用显式 `DownloaderConfig` 创建多源下载器。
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

    /// 使用默认并发（16）与 100ms 进度周期创建多源下载器。
    pub fn with_defaults(
        client: NetClient,
        mirrors: Arc<MirrorRegistry>,
        events: Option<EventBus>,
    ) -> Self {
        Self::new(client, mirrors, events, DownloaderConfig::default())
    }

    /// 返回底层共享的 `MirrorRegistry` 引用。
    pub fn mirrors(&self) -> &Arc<MirrorRegistry> {
        &self.mirrors
    }

    /// 返回底层共享的 `NetClient` 引用。
    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// 返回当前生效的全局最大下载并发度（范围 `1..=128`）。
    pub fn max_concurrency(&self) -> usize {
        self.global_max_concurrency.load(Ordering::Relaxed)
    }

    /// 运行时无失败热更新全局并发上限；替换内部信号量后，后续发起的单文件传输立即按新上限排队。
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

    /// 获取当前有效的共享并发信号量。
    pub(crate) fn current_global_semaphore(&self) -> Arc<Semaphore> {
        self.global_semaphore
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 热开关指定下载镜像（如 `"bmclapi"` / `"mojang"`）：关闭时立即打断该源在途流并无感切源或转入 `PAUSED_NO_MIRROR`。
    pub fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> bool {
        self.mirrors.set_mirror_enabled(mirror_id, enabled)
    }

    /// 下载单个目标文件（完整享受多源自动故障转移、`.part` 续传与哈希核验）。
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

    /// 并发下载一批文件，按 `config.progress_interval`（默认 100ms）节流发布聚合进度帧。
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
