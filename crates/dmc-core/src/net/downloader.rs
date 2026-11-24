use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use reqwest::StatusCode;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::{EventBus, TaskProgressBatch, TaskProgressItem, TOPIC_TASK_PROGRESS_BATCH};
use crate::net::client::{redact_url_userinfo, sanitize_reqwest_error, NetClient};
use crate::net::mirrors::{
    ActiveMirrorSnapshot, BmclapiMirror, MirrorRegistry, DEFAULT_BMCLAPI_429_BASE_BACKOFF,
};
use crate::types::{DownloadItem, DownloadProgress, DownloadReport, HashSpec};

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

/// Computes the `.part` staging path for a destination file (`<dest_path>.part`) without
/// clobbering existing file extensions.
pub fn part_path_for(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

/// Verifies a file on disk against an expected [`HashSpec`] (`SHA-1` or `SHA-256`).
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let mut file = fs::File::open(path).await?;
    let mut buf = vec![0_u8; 64 * 1024];

    let actual_hex = match expected {
        HashSpec::Sha1(_) => {
            let mut hasher = Sha1::new();
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hex::encode(hasher.finalize())
        }
        HashSpec::Sha256(_) => {
            let mut hasher = Sha256::new();
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hex::encode(hasher.finalize())
        }
    };

    let expected_hex = match expected {
        HashSpec::Sha1(h) | HashSpec::Sha256(h) => h.trim(),
    };
    Ok(actual_hex.eq_ignore_ascii_case(expected_hex))
}

struct SharedBatchMetrics {
    task_id: String,
    label: String,
    total_files: usize,
    completed_files: AtomicUsize,
    skipped_existing: AtomicUsize,
    fallback_to_official_count: AtomicUsize,
    completed_bytes: AtomicU64,
    total_bytes: AtomicU64,
}

impl SharedBatchMetrics {
    fn add_completed_bytes(&self, delta: u64) {
        if delta > 0 {
            self.completed_bytes.fetch_add(delta, Ordering::Relaxed);
        }
    }

    fn sub_completed_bytes(&self, delta: u64) {
        if delta == 0 {
            return;
        }
        let mut cur = self.completed_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(delta);
            match self.completed_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    fn snapshot_item(&self, speed_bps: u64, status: &str) -> TaskProgressItem {
        let completed = self.completed_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed).max(completed);
        TaskProgressItem {
            task_id: self.task_id.clone(),
            label: self.label.clone(),
            completed_bytes: completed,
            total_bytes: total,
            speed_bytes_per_sec: speed_bps,
            completed_files: self.completed_files.load(Ordering::Relaxed),
            total_files: self.total_files,
            status: status.to_string(),
        }
    }

    fn to_download_progress(&self, speed_bps: u64) -> DownloadProgress {
        let completed = self.completed_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed).max(completed);
        DownloadProgress {
            task_id: self.task_id.clone(),
            completed_bytes: completed,
            total_bytes: total,
            speed_bytes_per_sec: speed_bps,
            completed_files: self.completed_files.load(Ordering::Relaxed),
            total_files: self.total_files,
        }
    }
}

enum AttemptOutcome {
    Downloaded,
    MirrorDisabled,
    GlobalCancelled,
    BatchStopped,
    UpstreamFailed(DmcError),
}

/// Multi-source concurrent downloader with `.part` HTTP Range resume, SHA-1/SHA-256 verification,
/// automatic mirror failover, hot mirror cancellation, and 100ms progress aggregation.
#[derive(Debug, Clone)]
pub struct MultiSourceDownloader {
    client: NetClient,
    mirrors: Arc<MirrorRegistry>,
    events: Option<EventBus>,
    config: DownloaderConfig,
    global_semaphore: Arc<Semaphore>,
}

impl MultiSourceDownloader {
    pub fn new(
        client: NetClient,
        mirrors: Arc<MirrorRegistry>,
        events: Option<EventBus>,
        config: DownloaderConfig,
    ) -> Self {
        let max_conc = config.global_max_concurrency.max(1);
        Self {
            client,
            mirrors,
            events,
            config,
            global_semaphore: Arc::new(Semaphore::new(max_conc)),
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

        let metrics = Arc::new(SharedBatchMetrics {
            task_id: task_id.clone(),
            label,
            total_files: items.len(),
            completed_files: AtomicUsize::new(0),
            skipped_existing: AtomicUsize::new(0),
            fallback_to_official_count: AtomicUsize::new(0),
            completed_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(initial_total_bytes),
        });

        let ticker_stop = CancellationToken::new();
        let ticker_handle = self.spawn_progress_ticker(Arc::clone(&metrics), ticker_stop.clone());

        let batch_stop = CancellationToken::new();
        let paused_flag = Arc::new(AtomicBool::new(false));
        let first_error: Arc<Mutex<Option<DmcError>>> = Arc::new(Mutex::new(None));

        let worker_limit = self.config.global_max_concurrency.max(1);
        stream::iter(items)
            .for_each_concurrent(worker_limit, |item| {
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

                    let permit_res = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        _ = batch_stop.cancelled() => return,
                        p = downloader.global_semaphore.acquire() => p,
                    };
                    let Ok(_global_permit) = permit_res else {
                        return;
                    };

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
                                if batch_stop.is_cancelled() && !cancel.is_cancelled() =>
                            {
                                // Triggered by sibling worker stopping the batch; preserve root cause.
                            }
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
            self.publish_progress_frame(&metrics, speed_bps, "cancelled");
            return Err(DmcError::cancelled(format!(
                "Download task {} cancelled.",
                metrics.task_id
            )));
        }

        if paused_flag.load(Ordering::SeqCst)
            || !self.mirrors.has_any_active_mirror()
                && metrics.completed_files.load(Ordering::Relaxed) < metrics.total_files
        {
            self.publish_progress_frame(&metrics, 0, "PAUSED_NO_MIRROR");
            return Err(DmcError::paused_no_mirror(
                "All download mirrors are disabled; partial .part files are preserved for resume.",
            )
            .with_hint("Re-enable at least one download mirror (e.g. Mojang Official or BMCLAPI) to resume."));
        }

        if let Some(err) = first_error.lock().await.take() {
            self.publish_progress_frame(&metrics, 0, "failed");
            return Err(err);
        }

        let _ = metrics.to_download_progress(speed_bps);
        self.publish_progress_frame(&metrics, speed_bps, "completed");

        Ok(DownloadReport {
            task_id,
            completed_files: metrics.completed_files.load(Ordering::Relaxed),
            skipped_existing: metrics.skipped_existing.load(Ordering::Relaxed),
            total_bytes: final_bytes,
            elapsed_ms,
            fallback_to_official_count: metrics.fallback_to_official_count.load(Ordering::Relaxed),
        })
    }

    fn spawn_progress_ticker(
        &self,
        metrics: Arc<SharedBatchMetrics>,
        stop: CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let bus = self.events.clone()?;
        let interval_dur = self.config.progress_interval.max(Duration::from_millis(10));

        Some(tokio::spawn(async move {
            let mut ticker =
                tokio::time::interval_at(tokio::time::Instant::now() + interval_dur, interval_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            let mut prev_bytes = metrics.completed_bytes.load(Ordering::Relaxed);
            let mut prev_at = Instant::now();

            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = ticker.tick() => {
                        let now = Instant::now();
                        let cur_bytes = metrics.completed_bytes.load(Ordering::Relaxed);
                        let dt_secs = now.duration_since(prev_at).as_secs_f64();
                        let speed_bps = if dt_secs > 0.0 {
                            ((cur_bytes.saturating_sub(prev_bytes)) as f64 / dt_secs) as u64
                        } else {
                            0
                        };
                        prev_bytes = cur_bytes;
                        prev_at = now;

                        let batch = TaskProgressBatch {
                            tasks: vec![metrics.snapshot_item(speed_bps, "running")],
                            dropped_frames: 0,
                        };
                        bus.publish_typed(TOPIC_TASK_PROGRESS_BATCH, &batch);
                    }
                }
            }
        }))
    }

    fn publish_progress_frame(&self, metrics: &SharedBatchMetrics, speed_bps: u64, status: &str) {
        if let Some(ref bus) = self.events {
            let batch = TaskProgressBatch {
                tasks: vec![metrics.snapshot_item(speed_bps, status)],
                dropped_frames: 0,
            };
            bus.publish_typed(TOPIC_TASK_PROGRESS_BATCH, &batch);
        }
    }

    async fn process_single_item(
        &self,
        item: &DownloadItem,
        metrics: &SharedBatchMetrics,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> DmcResult<()> {
        let mut added_dynamic_total = false;

        // 1. Fast-path: check if valid destination file is already present on disk.
        if let Ok(meta) = fs::metadata(&item.dest_path).await {
            if meta.is_file() {
                let size_ok = item.expected_size.is_none_or(|exp| meta.len() == exp);
                let hash_ok = match &item.hash {
                    Some(spec) if size_ok => verify_file_hash(&item.dest_path, spec)
                        .await
                        .unwrap_or(false),
                    None => item.expected_size.is_some() && size_ok,
                    Some(_) => false,
                };

                if hash_ok {
                    let len = meta.len();
                    if item.expected_size.is_none() {
                        metrics.total_bytes.fetch_add(len, Ordering::Relaxed);
                    }
                    metrics.add_completed_bytes(len);
                    metrics.skipped_existing.fetch_add(1, Ordering::Relaxed);
                    metrics.completed_files.fetch_add(1, Ordering::Relaxed);
                    let _ = fs::remove_file(part_path_for(&item.dest_path)).await;
                    return Ok(());
                }
            }
        }

        if let Some(parent) = item.dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).await?;
            }
        }

        let part_path = part_path_for(&item.dest_path);
        let mut accounted_bytes: u64 = 0;

        if let Ok(part_meta) = fs::metadata(&part_path).await {
            if part_meta.is_file() && part_meta.len() > 0 {
                let len = part_meta.len();
                // Check if `.part` was already fully downloaded on a prior run.
                if let Some(ref spec) = item.hash {
                    let size_matches = item.expected_size.is_none_or(|exp| exp == len);
                    if size_matches && verify_file_hash(&part_path, spec).await.unwrap_or(false) {
                        fs::rename(&part_path, &item.dest_path).await?;
                        if item.expected_size.is_none() {
                            metrics.total_bytes.fetch_add(len, Ordering::Relaxed);
                        }
                        metrics.add_completed_bytes(len);
                        metrics.completed_files.fetch_add(1, Ordering::Relaxed);
                        return Ok(());
                    }
                }
                accounted_bytes = len;
                metrics.add_completed_bytes(len);
            }
        }

        let mut failed_mirrors: HashSet<&'static str> = HashSet::new();
        let mut had_non_official_interruption = false;
        let mut last_error: Option<DmcError> = None;

        loop {
            if global_cancel.is_cancelled() {
                return Err(DmcError::cancelled("Download cancelled."));
            }
            if batch_stop.is_cancelled() {
                if !self.mirrors.has_any_active_mirror() {
                    return Err(DmcError::paused_no_mirror(
                        "All download mirrors are disabled.",
                    ));
                }
                return Err(DmcError::cancelled("Batch download stopped."));
            }

            let active = self.mirrors.active_snapshots();
            if active.is_empty() {
                return Err(DmcError::paused_no_mirror(
                    "All download mirrors are disabled; .part progress preserved.",
                ));
            }

            let chosen = self.select_candidate_mirror(item, &active, &failed_mirrors);
            let Some((mirror_snap, target_url)) = chosen else {
                return Err(last_error.unwrap_or_else(|| {
                    DmcError::network(format!(
                        "No remaining mirror succeeded for {}",
                        redact_url_userinfo(&item.url)
                    ))
                }));
            };

            let mirror_id = mirror_snap.mirror.id();
            let is_official = mirror_snap.mirror.is_official();

            let outcome = self
                .attempt_on_mirror(
                    item,
                    &part_path,
                    &target_url,
                    &mirror_snap,
                    metrics,
                    &mut accounted_bytes,
                    &mut added_dynamic_total,
                    global_cancel,
                    batch_stop,
                )
                .await;

            match outcome {
                AttemptOutcome::Downloaded => {
                    if is_official && had_non_official_interruption {
                        metrics
                            .fallback_to_official_count
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    metrics.completed_files.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                AttemptOutcome::MirrorDisabled => {
                    if !is_official {
                        had_non_official_interruption = true;
                    }
                    // Loop immediately re-queries `active_snapshots()`:
                    // - If another mirror (e.g. Mojang Official) is active, resumes `.part` seamlessly!
                    // - If 0 mirrors remain active, next iteration returns `PausedNoMirror` with `.part` intact!
                }
                AttemptOutcome::GlobalCancelled => {
                    return Err(DmcError::cancelled("Download cancelled by caller."));
                }
                AttemptOutcome::BatchStopped => {
                    if !self.mirrors.has_any_active_mirror() {
                        return Err(DmcError::paused_no_mirror(
                            "All download mirrors are disabled.",
                        ));
                    }
                    return Err(DmcError::cancelled("Batch download stopped."));
                }
                AttemptOutcome::UpstreamFailed(err) => {
                    if !is_official {
                        had_non_official_interruption = true;
                    }
                    tracing::warn!(
                        mirror = mirror_id,
                        error = %err,
                        "Mirror download attempt failed; failing over to next active source"
                    );
                    failed_mirrors.insert(mirror_id);
                    last_error = Some(err);
                }
            }
        }
    }

    fn select_candidate_mirror(
        &self,
        item: &DownloadItem,
        active: &[ActiveMirrorSnapshot],
        failed_mirrors: &HashSet<&'static str>,
    ) -> Option<(ActiveMirrorSnapshot, String)> {
        if !item.allow_mirrors {
            // Direct download (e.g. third-party CDN): prefer official handle if enabled, else first active handle
            // so concurrency & zero-mirror pause semantics still apply consistently.
            let snap = active
                .iter()
                .find(|s| s.mirror.is_official() && !failed_mirrors.contains(s.mirror.id()))
                .or_else(|| {
                    active
                        .iter()
                        .find(|s| !failed_mirrors.contains(s.mirror.id()))
                })?;
            return Some((snap.clone(), item.url.clone()));
        }

        for snap in active {
            if failed_mirrors.contains(snap.mirror.id()) {
                continue;
            }
            if let Some(rewritten) = snap.mirror.rewrite_url(&item.url, item.asset_kind) {
                return Some((snap.clone(), rewritten));
            }
        }

        // If no active mirror knows how to rewrite a third-party URL (e.g. Modrinth CDN when only
        // BMCLAPI is enabled), allow one direct attempt using the first untried active handle.
        let fallback_snap = active
            .iter()
            .find(|s| !failed_mirrors.contains(s.mirror.id()))?;
        Some((fallback_snap.clone(), item.url.clone()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn attempt_on_mirror(
        &self,
        item: &DownloadItem,
        part_path: &Path,
        target_url: &str,
        mirror_snap: &ActiveMirrorSnapshot,
        metrics: &SharedBatchMetrics,
        accounted_bytes: &mut u64,
        added_dynamic_total: &mut bool,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> AttemptOutcome {
        let permit_res = tokio::select! {
            biased;
            _ = global_cancel.cancelled() => return AttemptOutcome::GlobalCancelled,
            _ = batch_stop.cancelled() => return AttemptOutcome::BatchStopped,
            _ = mirror_snap.cancel_token.cancelled() => return AttemptOutcome::MirrorDisabled,
            p = mirror_snap.semaphore.acquire() => p,
        };
        let Ok(_mirror_permit) = permit_res else {
            return AttemptOutcome::MirrorDisabled;
        };

        let mut rate_limit_attempt = 0_u32;
        let mut retried_after_416 = false;

        loop {
            let resume_offset = fs::metadata(part_path)
                .await
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .unwrap_or(0);

            if resume_offset != *accounted_bytes {
                if resume_offset > *accounted_bytes {
                    metrics.add_completed_bytes(resume_offset - *accounted_bytes);
                } else {
                    metrics.sub_completed_bytes(*accounted_bytes - resume_offset);
                }
                *accounted_bytes = resume_offset;
            }

            let mut req = self.client.http().get(target_url);
            if resume_offset > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={resume_offset}-"));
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
                        redact_url_userinfo(target_url)
                    )));
                }
            };

            let status = resp.status();

            // Polite HTTP 429 rate-limit handling with exponential backoff.
            if status == StatusCode::TOO_MANY_REQUESTS {
                if rate_limit_attempt < self.config.max_rate_limit_retries {
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok());
                    let wait = BmclapiMirror::compute_rate_limit_backoff(
                        rate_limit_attempt,
                        retry_after,
                        self.config.rate_limit_base_backoff,
                    );
                    rate_limit_attempt += 1;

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

            // Handle 416 Range Not Satisfiable when `.part` already exists.
            if status == StatusCode::RANGE_NOT_SATISFIABLE
                && resume_offset > 0
                && !retried_after_416
            {
                retried_after_416 = true;
                if let Ok(true) = self
                    .verify_part_and_commit(item, part_path, resume_offset)
                    .await
                {
                    return AttemptOutcome::Downloaded;
                }
                let _ = fs::remove_file(part_path).await;
                metrics.sub_completed_bytes(*accounted_bytes);
                *accounted_bytes = 0;
                continue;
            }

            if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
                return AttemptOutcome::UpstreamFailed(DmcError::network(format!(
                    "Mirror {} returned HTTP {} for {}",
                    mirror_snap.mirror.id(),
                    status.as_u16(),
                    redact_url_userinfo(target_url)
                )));
            }

            let is_append = status == StatusCode::PARTIAL_CONTENT && resume_offset > 0;
            if !is_append && *accounted_bytes > 0 {
                // Server ignored `Range` and sent `200 OK` from byte 0: reset accounted progress.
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

            let file_res = if is_append {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(part_path)
                    .await
            } else {
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(part_path)
                    .await
            };

            let mut file = match file_res {
                Ok(f) => f,
                Err(err) => return AttemptOutcome::UpstreamFailed(DmcError::from(err)),
            };

            let mut stream = resp.bytes_stream();
            loop {
                let next_chunk = tokio::select! {
                    biased;
                    _ = global_cancel.cancelled() => {
                        let _ = file.flush().await;
                        return AttemptOutcome::GlobalCancelled;
                    }
                    _ = batch_stop.cancelled() => {
                        let _ = file.flush().await;
                        return AttemptOutcome::BatchStopped;
                    }
                    _ = mirror_snap.cancel_token.cancelled() => {
                        let _ = file.flush().await;
                        return AttemptOutcome::MirrorDisabled;
                    }
                    res = tokio::time::timeout(self.config.chunk_idle_timeout, stream.next()) => res,
                };

                let chunk = match next_chunk {
                    Ok(Some(Ok(bytes))) => bytes,
                    Ok(Some(Err(err))) => {
                        let _ = file.flush().await;
                        return AttemptOutcome::UpstreamFailed(sanitize_reqwest_error(
                            "Stream read interrupted",
                            &err,
                        ));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        let _ = file.flush().await;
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
                        let _ = file.flush().await;
                        return AttemptOutcome::GlobalCancelled;
                    }
                    _ = batch_stop.cancelled() => {
                        let _ = file.flush().await;
                        return AttemptOutcome::BatchStopped;
                    }
                    _ = mirror_snap.cancel_token.cancelled() => {
                        let _ = file.flush().await;
                        return AttemptOutcome::MirrorDisabled;
                    }
                    r = self.client.limiter().acquire(chunk.len(), global_cancel) => r,
                };
                if let Err(err) = throttle_res {
                    let _ = file.flush().await;
                    if err.code == ErrorCode::Cancelled {
                        return AttemptOutcome::GlobalCancelled;
                    }
                    return AttemptOutcome::UpstreamFailed(err);
                }

                if let Err(err) = file.write_all(&chunk).await {
                    return AttemptOutcome::UpstreamFailed(DmcError::from(err));
                }

                let n = chunk.len() as u64;
                *accounted_bytes += n;
                metrics.add_completed_bytes(n);
            }

            if let Err(err) = file.flush().await {
                return AttemptOutcome::UpstreamFailed(DmcError::from(err));
            }
            if let Err(err) = file.sync_data().await {
                return AttemptOutcome::UpstreamFailed(DmcError::from(err));
            }
            drop(file);

            let final_len = match fs::metadata(part_path).await {
                Ok(m) => m.len(),
                Err(err) => return AttemptOutcome::UpstreamFailed(DmcError::from(err)),
            };

            match self
                .verify_part_and_commit(item, part_path, final_len)
                .await
            {
                Ok(true) => {
                    return AttemptOutcome::Downloaded;
                }
                Ok(false) => {
                    // Corrupt payload or size mismatch: delete bad `.part` and fail over!
                    let _ = fs::remove_file(part_path).await;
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

    async fn verify_part_and_commit(
        &self,
        item: &DownloadItem,
        part_path: &Path,
        actual_len: u64,
    ) -> DmcResult<bool> {
        if let Some(exp_size) = item.expected_size {
            if actual_len != exp_size {
                return Ok(false);
            }
        }

        if let Some(ref spec) = item.hash {
            if !verify_file_hash(part_path, spec).await? {
                return Ok(false);
            }
        }

        fs::rename(part_path, &item.dest_path).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::atomic::AtomicUsize;

    use axum::body::Body;
    use axum::extract::{Path as AxumPath, State};
    use axum::http::{header, HeaderMap, StatusCode as AxumStatus};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;
    use bytes::Bytes;

    use super::*;
    use crate::net::mirrors::MojangOfficialMirror;
    use crate::types::{AssetKind, NetworkSettings};

    fn sha1_hex(data: &[u8]) -> String {
        let mut h = Sha1::new();
        h.update(data);
        hex::encode(h.finalize())
    }

    fn sha256_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex::encode(h.finalize())
    }

    async fn spawn_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local mock server");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (addr, handle)
    }

    fn serve_range_bytes(full: &[u8], headers: &HeaderMap) -> Response {
        if let Some(raw_range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            if let Some(rest) = raw_range.strip_prefix("bytes=") {
                if let Some(start_str) = rest.strip_suffix('-') {
                    if let Ok(start) = start_str.parse::<usize>() {
                        if start < full.len() {
                            let slice = Bytes::copy_from_slice(&full[start..]);
                            return (
                                AxumStatus::PARTIAL_CONTENT,
                                [
                                    (
                                        header::CONTENT_RANGE,
                                        format!(
                                            "bytes {}-{}/{}",
                                            start,
                                            full.len() - 1,
                                            full.len()
                                        ),
                                    ),
                                    (header::CONTENT_LENGTH, slice.len().to_string()),
                                ],
                                slice,
                            )
                                .into_response();
                        }
                        return AxumStatus::RANGE_NOT_SATISFIABLE.into_response();
                    }
                }
            }
        }

        (
            AxumStatus::OK,
            [(header::CONTENT_LENGTH, full.len().to_string())],
            Bytes::copy_from_slice(full),
        )
            .into_response()
    }

    #[tokio::test]
    async fn concurrent_batch_download_verifies_sha1_sha256_and_polite_user_agent() {
        let payload_a = Arc::new(b"fabric-loader-binary-payload-alpha-1234567890".repeat(64));
        let payload_b = Arc::new(b"minecraft-client-asset-payload-bravo-0987654321".repeat(64));
        let seen_ua_ok = Arc::new(AtomicBool::new(false));

        #[derive(Clone)]
        struct MockState {
            a: Arc<Vec<u8>>,
            b: Arc<Vec<u8>>,
            ua_ok: Arc<AtomicBool>,
        }

        let state = MockState {
            a: Arc::clone(&payload_a),
            b: Arc::clone(&payload_b),
            ua_ok: Arc::clone(&seen_ua_ok),
        };

        let app = Router::new()
            .route(
                "/files/:name",
                get(
                    |AxumPath(name): AxumPath<String>,
                     headers: HeaderMap,
                     State(st): State<MockState>| async move {
                        if let Some(ua) = headers
                            .get(header::USER_AGENT)
                            .and_then(|v| v.to_str().ok())
                        {
                            if ua.starts_with("DeepMinecraft/") {
                                st.ua_ok.store(true, Ordering::SeqCst);
                            }
                        }
                        match name.as_str() {
                            "a.jar" => serve_range_bytes(&st.a, &headers),
                            "b.jar" => serve_range_bytes(&st.b, &headers),
                            _ => AxumStatus::NOT_FOUND.into_response(),
                        }
                    },
                ),
            )
            .with_state(state);

        let (addr, server_handle) = spawn_router(app).await;
        let base_url = format!("http://{addr}");

        let tmp = tempfile::tempdir().expect("tempdir");
        let dest_a = tmp.path().join("mods/a.jar");
        let dest_b = tmp.path().join("mods/b.jar");

        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(Arc::new(MojangOfficialMirror::default()), true);

        let client = NetClient::new(&NetworkSettings::default(), None).expect("client");
        let downloader = MultiSourceDownloader::with_defaults(client, registry, None);

        let items = vec![
            DownloadItem {
                url: format!("{base_url}/files/a.jar"),
                asset_kind: AssetKind::Library,
                dest_path: dest_a.clone(),
                hash: Some(HashSpec::Sha1(sha1_hex(&payload_a))),
                expected_size: Some(payload_a.len() as u64),
                allow_mirrors: true,
            },
            DownloadItem {
                url: format!("{base_url}/files/b.jar"),
                asset_kind: AssetKind::Asset,
                dest_path: dest_b.clone(),
                hash: Some(HashSpec::Sha256(sha256_hex(&payload_b))),
                expected_size: Some(payload_b.len() as u64),
                allow_mirrors: true,
            },
        ];

        let report = downloader
            .download_batch(
                "task_batch_1",
                "Install Libraries",
                items.clone(),
                CancellationToken::new(),
            )
            .await
            .expect("batch download succeeds");

        assert_eq!(report.completed_files, 2);
        assert_eq!(report.skipped_existing, 0);
        assert_eq!(
            report.total_bytes,
            (payload_a.len() + payload_b.len()) as u64
        );
        assert!(seen_ua_ok.load(Ordering::SeqCst));
        assert_eq!(fs::read(&dest_a).await.unwrap(), *payload_a);
        assert_eq!(fs::read(&dest_b).await.unwrap(), *payload_b);
        assert!(!part_path_for(&dest_a).exists());
        assert!(!part_path_for(&dest_b).exists());

        // Re-running on identical verified files fast-skips without re-downloading.
        let second = downloader
            .download_batch(
                "task_batch_2",
                "Verify Existing",
                items,
                CancellationToken::new(),
            )
            .await
            .expect("skip existing");
        assert_eq!(second.completed_files, 2);
        assert_eq!(second.skipped_existing, 2);

        server_handle.abort();
    }

    #[tokio::test]
    async fn mirror_404_500_429_and_corrupt_hash_automatically_fail_over_to_official() {
        let f_404 = Arc::new(b"fresh-release-manifest-not-synced-yet".to_vec());
        let f_500 = Arc::new(b"library-with-mirror-500-glitch".to_vec());
        let f_bad_hash = Arc::new(b"authentic-official-client-bytes".to_vec());
        let f_429 = Arc::new(b"rate-limited-asset-payload".to_vec());

        let bmcl_hits = Arc::new(AtomicUsize::new(0));
        let bmcl_hits_clone = Arc::clone(&bmcl_hits);

        // Mock BMCLAPI returning 404, 500, corrupt bytes, and persistent 429.
        let bmcl_router = Router::new().route(
            "/files/:name",
            get(move |AxumPath(name): AxumPath<String>| {
                let hits = Arc::clone(&bmcl_hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    match name.as_str() {
                        "unsynced.json" => AxumStatus::NOT_FOUND.into_response(),
                        "broken.jar" => AxumStatus::INTERNAL_SERVER_ERROR.into_response(),
                        "tampered.jar" => (
                            AxumStatus::OK,
                            Bytes::from_static(b"corrupted-wrong-bytes!"),
                        )
                            .into_response(),
                        "throttled.bin" => AxumStatus::TOO_MANY_REQUESTS.into_response(),
                        _ => AxumStatus::NOT_FOUND.into_response(),
                    }
                }
            }),
        );

        #[derive(Clone)]
        struct OfficialData {
            f_404: Arc<Vec<u8>>,
            f_500: Arc<Vec<u8>>,
            f_bad_hash: Arc<Vec<u8>>,
            f_429: Arc<Vec<u8>>,
        }

        let official_state = OfficialData {
            f_404: Arc::clone(&f_404),
            f_500: Arc::clone(&f_500),
            f_bad_hash: Arc::clone(&f_bad_hash),
            f_429: Arc::clone(&f_429),
        };

        let official_router = Router::new()
            .route(
                "/files/:name",
                get(
                    |AxumPath(name): AxumPath<String>,
                     headers: HeaderMap,
                     State(st): State<OfficialData>| async move {
                        match name.as_str() {
                            "unsynced.json" => serve_range_bytes(&st.f_404, &headers),
                            "broken.jar" => serve_range_bytes(&st.f_500, &headers),
                            "tampered.jar" => serve_range_bytes(&st.f_bad_hash, &headers),
                            "throttled.bin" => serve_range_bytes(&st.f_429, &headers),
                            _ => AxumStatus::NOT_FOUND.into_response(),
                        }
                    },
                ),
            )
            .with_state(official_state);

        let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
        let (off_addr, off_srv) = spawn_router(official_router).await;

        let off_base = format!("http://{off_addr}");
        let bmcl_base = format!("http://{bmcl_addr}");

        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(
            Arc::new(
                BmclapiMirror::new(100, 8)
                    .with_base_url(&bmcl_base)
                    .with_custom_rewrite(&off_base, &bmcl_base),
            ),
            true,
        );
        registry.register(Arc::new(MojangOfficialMirror::new(10, 8)), true);

        let cfg = DownloaderConfig {
            max_rate_limit_retries: 1,
            rate_limit_base_backoff: Duration::from_millis(15),
            ..DownloaderConfig::default()
        };
        let downloader = MultiSourceDownloader::new(NetClient::default(), registry, None, cfg);

        let tmp = tempfile::tempdir().expect("tempdir");
        let make_item = |name: &str, data: &[u8]| DownloadItem {
            url: format!("{off_base}/files/{name}"),
            asset_kind: AssetKind::Library,
            dest_path: tmp.path().join(name),
            hash: Some(HashSpec::Sha256(sha256_hex(data))),
            expected_size: None,
            allow_mirrors: true,
        };

        let items = vec![
            make_item("unsynced.json", &f_404),
            make_item("broken.jar", &f_500),
            make_item("tampered.jar", &f_bad_hash),
            make_item("throttled.bin", &f_429),
        ];

        let report = downloader
            .download_batch(
                "task_failover",
                "Failover Test",
                items,
                CancellationToken::new(),
            )
            .await
            .expect("all 4 items fail over cleanly to official source");

        assert_eq!(report.completed_files, 4);
        assert_eq!(report.fallback_to_official_count, 4);
        // 3 single-attempt failures + 2 attempts on 429 (initial + 1 retry) = 5 BMCLAPI hits.
        assert_eq!(bmcl_hits.load(Ordering::SeqCst), 5);
        assert_eq!(
            fs::read(tmp.path().join("tampered.jar")).await.unwrap(),
            *f_bad_hash
        );

        bmcl_srv.abort();
        off_srv.abort();
    }

    #[tokio::test]
    async fn part_file_resumes_with_http_206_partial_content() {
        let full_data: Arc<Vec<u8>> =
            Arc::new((0_u32..10_000).flat_map(|n| n.to_le_bytes()).collect());
        let split_offset = 16_000_usize; // First 16 KB already on disk in `.part`

        let saw_206_range = Arc::new(AtomicBool::new(false));
        let saw_206_clone = Arc::clone(&saw_206_range);
        let data_clone = Arc::clone(&full_data);

        let router = Router::new().route(
            "/resume.bin",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&data_clone);
                let flag = Arc::clone(&saw_206_clone);
                async move {
                    if let Some(r) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if r == format!("bytes={split_offset}-") {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                    serve_range_bytes(&data, &headers)
                }
            }),
        );

        let (addr, srv) = spawn_router(router).await;
        let tmp = tempfile::tempdir().expect("tempdir");
        let dest = tmp.path().join("resume.bin");
        let part = part_path_for(&dest);

        // Pre-seed `.part` with the first 16 KB.
        fs::write(&part, &full_data[..split_offset])
            .await
            .expect("write initial .part");

        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(Arc::new(MojangOfficialMirror::default()), true);
        let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);

        let item = DownloadItem {
            url: format!("http://{addr}/resume.bin"),
            asset_kind: AssetKind::ClientJar,
            dest_path: dest.clone(),
            hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
            expected_size: Some(full_data.len() as u64),
            allow_mirrors: true,
        };

        let report = downloader
            .download_one("task_resume", item, CancellationToken::new())
            .await
            .expect("resume succeeds");

        assert!(saw_206_range.load(Ordering::SeqCst));
        assert_eq!(report.completed_files, 1);
        assert_eq!(report.total_bytes, full_data.len() as u64);
        assert!(!part.exists());
        assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

        srv.abort();
    }

    #[tokio::test]
    async fn hot_disabling_bmclapi_mid_download_switches_to_official_without_dropping_task() {
        // 8 chunks of 8 KiB = 64 KiB total.
        let chunk_size = 8 * 1024;
        let total_chunks = 8;
        let full_data: Arc<Vec<u8>> = Arc::new(
            (0..(chunk_size * total_chunks))
                .map(|i| ((i * 31 + 7) % 251) as u8)
                .collect(),
        );

        let (entered_bmcl_tx, entered_bmcl_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_bmcl_tx = Arc::new(Mutex::new(Some(entered_bmcl_tx)));
        let bmcl_data = Arc::clone(&full_data);

        // Slow BMCLAPI server: sends 2 chunks then stalls slowly so we can hot-disable BMCLAPI mid-stream!
        let bmcl_router = Router::new().route(
            "/stream.jar",
            get(move |_headers: HeaderMap| {
                let data = Arc::clone(&bmcl_data);
                let notify = Arc::clone(&entered_bmcl_tx);
                async move {
                    let body_stream = async_stream_chunks(data, chunk_size, notify);
                    Response::builder()
                        .status(AxumStatus::OK)
                        .body(Body::from_stream(body_stream))
                        .unwrap()
                }
            }),
        );

        let official_range_hit = Arc::new(AtomicBool::new(false));
        let official_range_clone = Arc::clone(&official_range_hit);
        let official_data = Arc::clone(&full_data);

        let official_router = Router::new().route(
            "/stream.jar",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&official_data);
                let range_flag = Arc::clone(&official_range_clone);
                async move {
                    if headers.contains_key(header::RANGE) {
                        range_flag.store(true, Ordering::SeqCst);
                    }
                    serve_range_bytes(&data, &headers)
                }
            }),
        );

        let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
        let (off_addr, off_srv) = spawn_router(official_router).await;
        let off_base = format!("http://{off_addr}");
        let bmcl_base = format!("http://{bmcl_addr}");

        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(
            Arc::new(
                BmclapiMirror::new(100, 4)
                    .with_base_url(&bmcl_base)
                    .with_custom_rewrite(&off_base, &bmcl_base),
            ),
            true,
        );
        registry.register(Arc::new(MojangOfficialMirror::new(10, 4)), true);

        let downloader =
            MultiSourceDownloader::with_defaults(NetClient::default(), Arc::clone(&registry), None);

        let tmp = tempfile::tempdir().expect("tempdir");
        let dest = tmp.path().join("stream.jar");
        let part = part_path_for(&dest);
        let item = DownloadItem {
            url: format!("{off_base}/stream.jar"),
            asset_kind: AssetKind::Library,
            dest_path: dest.clone(),
            hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
            expected_size: Some(full_data.len() as u64),
            allow_mirrors: true,
        };

        let dl_clone = downloader.clone();
        let dl_task = tokio::spawn(async move {
            dl_clone
                .download_one("task_hot_switch", item, CancellationToken::new())
                .await
        });

        // Wait until BMCLAPI stream has started AND client flushed initial chunks to `.part`,
        // then hot-disable BMCLAPI mid-flight!
        entered_bmcl_rx.await.expect("BMCLAPI stream started");
        wait_for_part_bytes(&part, chunk_size as u64).await;
        assert!(downloader.set_mirror_enabled("bmclapi", false));

        let report = dl_task
            .await
            .expect("join download task")
            .expect("download seamlessly switches to official and completes");

        assert_eq!(report.completed_files, 1);
        assert_eq!(report.fallback_to_official_count, 1);
        assert!(official_range_hit.load(Ordering::SeqCst));
        assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

        bmcl_srv.abort();
        off_srv.abort();
    }

    #[tokio::test]
    async fn disabling_all_mirrors_pauses_with_part_preserved_and_reenabling_resumes() {
        let chunk_size = 8 * 1024;
        let full_data: Arc<Vec<u8>> = Arc::new(vec![0x5A_u8; chunk_size * 6]);

        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let started_tx = Arc::new(Mutex::new(Some(started_tx)));
        let srv_data = Arc::clone(&full_data);

        let router = Router::new().route(
            "/pack.zip",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&srv_data);
                let notify = Arc::clone(&started_tx);
                async move {
                    // If resuming after re-enabling mirror, serve fast `206 Partial Content`!
                    if headers.contains_key(header::RANGE) {
                        return serve_range_bytes(&data, &headers);
                    }
                    let body_stream = async_stream_chunks(data, chunk_size, notify);
                    Response::builder()
                        .status(AxumStatus::OK)
                        .body(Body::from_stream(body_stream))
                        .unwrap()
                }
            }),
        );

        let (addr, srv) = spawn_router(router).await;
        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(Arc::new(MojangOfficialMirror::default()), true);

        let bus = EventBus::default();
        let downloader = MultiSourceDownloader::with_defaults(
            NetClient::default(),
            Arc::clone(&registry),
            Some(bus),
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        let dest = tmp.path().join("pack.zip");
        let part = part_path_for(&dest);
        let item = DownloadItem {
            url: format!("http://{addr}/pack.zip"),
            asset_kind: AssetKind::Mod,
            dest_path: dest.clone(),
            hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
            expected_size: Some(full_data.len() as u64),
            allow_mirrors: true,
        };

        let dl_clone = downloader.clone();
        let item_clone = item.clone();
        let first_run = tokio::spawn(async move {
            dl_clone
                .download_one("task_pause_zero", item_clone, CancellationToken::new())
                .await
        });

        started_rx.await.expect("initial chunks written");
        wait_for_part_bytes(&part, chunk_size as u64).await;
        // Disable the ONLY active mirror -> 0 active mirrors!
        assert!(downloader.set_mirror_enabled("mojang", false));

        let err = first_run
            .await
            .expect("join")
            .expect_err("must pause with PausedNoMirror");
        assert_eq!(err.code, ErrorCode::PausedNoMirror);
        assert!(!dest.exists());
        let saved_part_len = fs::metadata(&part)
            .await
            .expect(".part file must be preserved")
            .len();
        assert!(saved_part_len >= (chunk_size * 2) as u64);
        assert!(saved_part_len < full_data.len() as u64);

        // Re-enable mirror -> resumes from preserved `.part` via `206` and completes!
        assert!(downloader.set_mirror_enabled("mojang", true));
        let report = downloader
            .download_one("task_resume_after_pause", item, CancellationToken::new())
            .await
            .expect("resumes cleanly after re-enabling mirror");

        assert_eq!(report.completed_files, 1);
        assert!(!part.exists());
        assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

        srv.abort();
    }

    #[tokio::test]
    async fn progress_events_are_throttled_at_100ms_intervals_without_chunk_flooding() {
        // Stream 25 small chunks spaced 12ms apart (~300ms total):
        // Unthrottled per-chunk events would emit 25+ frames; 100ms batching must emit ~2-4 running frames + 1 completed frame!
        let payload = Arc::new(vec![0xAB_u8; 25 * 1024]);
        let payload_srv = Arc::clone(&payload);

        let router = Router::new().route(
            "/paced.jar",
            get(move || {
                let data = Arc::clone(&payload_srv);
                async move {
                    let stream = stream::unfold(0_usize, move |idx| {
                        let data = Arc::clone(&data);
                        async move {
                            if idx >= 25 {
                                return None;
                            }
                            tokio::time::sleep(Duration::from_millis(12)).await;
                            let start = idx * 1024;
                            let slice = Bytes::copy_from_slice(&data[start..start + 1024]);
                            Some((Ok::<Bytes, std::io::Error>(slice), idx + 1))
                        }
                    });
                    Response::builder()
                        .status(AxumStatus::OK)
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }),
        );

        let (addr, srv) = spawn_router(router).await;
        let bus = EventBus::default();
        let mut rx = bus.subscribe();

        let registry = Arc::new(MirrorRegistry::empty());
        registry.register(Arc::new(MojangOfficialMirror::default()), true);
        let downloader =
            MultiSourceDownloader::with_defaults(NetClient::default(), registry, Some(bus));

        let tmp = tempfile::tempdir().expect("tempdir");
        let item = DownloadItem {
            url: format!("http://{addr}/paced.jar"),
            asset_kind: AssetKind::ClientJar,
            dest_path: tmp.path().join("paced.jar"),
            hash: Some(HashSpec::Sha1(sha1_hex(&payload))),
            expected_size: Some(payload.len() as u64),
            allow_mirrors: true,
        };

        let report = downloader
            .download_batch(
                "task_progress_throttle",
                "Download Client",
                vec![item],
                CancellationToken::new(),
            )
            .await
            .expect("paced download succeeds");
        assert_eq!(report.completed_files, 1);

        let mut received_batches: Vec<TaskProgressBatch> = Vec::new();
        while let Ok(env) = rx.try_recv() {
            if env.topic == TOPIC_TASK_PROGRESS_BATCH {
                let parsed: TaskProgressBatch =
                    serde_json::from_value(env.payload).expect("valid TaskProgressBatch");
                received_batches.push(parsed);
            }
        }

        // Must have emitted at least 1 periodic "running" frame and 1 final "completed" frame,
        // and strictly far fewer than the 25 individual network chunks!
        assert!(
            received_batches.iter().any(|b| b.tasks[0].status == "running"),
            "expected at least one 100ms periodic running progress batch, got: {received_batches:?}"
        );
        assert_eq!(
            received_batches.last().unwrap().tasks[0].status,
            "completed"
        );
        assert!(
            received_batches.len() <= 8,
            "expected 100ms throttled batches (<=8), got {}",
            received_batches.len()
        );

        srv.abort();
    }

    async fn wait_for_part_bytes(part_path: &Path, min_bytes: u64) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(meta) = fs::metadata(part_path).await {
                if meta.len() >= min_bytes {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "timed out waiting for {} to reach {} bytes",
            part_path.display(),
            min_bytes
        );
    }

    fn async_stream_chunks(
        data: Arc<Vec<u8>>,
        chunk_size: usize,
        started_notify: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    ) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
        stream::unfold(0_usize, move |idx| {
            let data = Arc::clone(&data);
            let notify = Arc::clone(&started_notify);
            async move {
                let start = idx * chunk_size;
                if start >= data.len() {
                    return None;
                }
                if idx == 2 {
                    if let Some(tx) = notify.lock().await.take() {
                        let _ = tx.send(());
                    }
                    // Slow down after first 2 chunks so caller can deterministically hot-toggle mirror.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                } else if idx > 2 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                let end = (start + chunk_size).min(data.len());
                Some((
                    Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&data[start..end])),
                    idx + 1,
                ))
            }
        })
    }
}
