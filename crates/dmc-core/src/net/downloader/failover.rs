//! 单文件多源自动故障转移、热关镜像无感切源续传与 0 活跃源暂停调度。
//! Per-item multi-mirror failover loop, hot-disabled mirror seamless switch, and zero-mirror pause.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use tokio::fs;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::redact_url_userinfo;
use crate::net::downloader::progress::SharedBatchMetrics;
use crate::net::downloader::transfer::AttemptOutcome;
use crate::net::downloader::verify::{part_path_for, verify_file_hash};
use crate::net::downloader::MultiSourceDownloader;
use crate::net::mirrors::ActiveMirrorSnapshot;
use crate::types::DownloadItem;

impl MultiSourceDownloader {
    pub(crate) async fn process_single_item(
        &self,
        item: &DownloadItem,
        metrics: &SharedBatchMetrics,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> DmcResult<()> {
        let mut added_dynamic_total = false;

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

            let Some((mirror_snap, target_url)) =
                self.select_candidate_mirror(item, &active, &failed_mirrors)
            else {
                return Err(last_error.unwrap_or_else(|| {
                    DmcError::network(format!(
                        "No remaining mirror succeeded for {}",
                        redact_url_userinfo(&item.url)
                    ))
                }));
            };

            let mirror_id = mirror_snap.mirror.id();
            let is_official = mirror_snap.mirror.is_official();

            match self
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
                .await
            {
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

        let fallback_snap = active
            .iter()
            .find(|s| !failed_mirrors.contains(s.mirror.id()))?;
        Some((fallback_snap.clone(), item.url.clone()))
    }
}
