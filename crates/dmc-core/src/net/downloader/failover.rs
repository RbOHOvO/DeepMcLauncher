//! 单文件多镜像自动故障转移、热关镜像无感切源续传与全源禁用保进度暂停逻辑。
//!
//! 对每个目标串行化核验和替换，核验通过即跳过。镜像切换时沿用独占暂存文件，暂停时保存续传检查点。

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use tokio::fs::File;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::downloader::progress::SharedBatchMetrics;
use crate::net::downloader::staging::{bind_destination, lock_destination, StagedDownload};
use crate::net::downloader::transfer::AttemptOutcome;
use crate::net::downloader::verify::{matching_destination_size, verify_staged_file};
use crate::net::downloader::MultiSourceDownloader;
use crate::net::mirrors::ActiveMirrorSnapshot;
use crate::net::redact_url_for_diagnostics;
use crate::types::DownloadItem;

impl MultiSourceDownloader {
    /// 在目标锁内复用成品或分配唯一暂存文件，再完成多镜像下载。
    pub(crate) async fn process_single_item(
        &self,
        item: &DownloadItem,
        metrics: &SharedBatchMetrics,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> DmcResult<()> {
        let destination = bind_destination(&item.dest_path).await?;
        let _guard = lock_destination(&destination, global_cancel, batch_stop).await?;

        if let Some(len) = matching_destination_size(destination.clone(), item).await? {
            if item.expected_size.is_none() {
                metrics.total_bytes.fetch_add(len, Ordering::Relaxed);
            }
            metrics.add_completed_bytes(len);
            metrics.skipped_existing.fetch_add(1, Ordering::Relaxed);
            metrics.completed_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        let mut staged = StagedDownload::begin(destination.clone(), item.expected_size).await?;
        let resumed = staged.file.metadata().await?.len();
        metrics.add_completed_bytes(resumed);
        if resumed > 0
            && item.hash.is_some()
            && verify_staged_file(item, &staged.file, resumed, None)
                .await
                .unwrap_or(false)
        {
            staged.finish(Some(destination), false).await?;
            if item.expected_size.is_none() {
                metrics.total_bytes.fetch_add(resumed, Ordering::Relaxed);
            }
            metrics.completed_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        let result = self
            .try_mirrors(
                item,
                &mut staged.file,
                metrics,
                resumed,
                global_cancel,
                batch_stop,
            )
            .await;
        match result {
            Ok(()) => {
                staged.finish(Some(destination), false).await?;
                metrics.completed_files.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(err) => {
                let preserve = staged
                    .file
                    .metadata()
                    .await
                    .is_ok_and(|meta| meta.len() > 0);
                staged.finish(None, preserve).await?;
                Err(err)
            }
        }
    }

    async fn try_mirrors(
        &self,
        item: &DownloadItem,
        staged: &mut File,
        metrics: &SharedBatchMetrics,
        mut accounted_bytes: u64,
        global_cancel: &CancellationToken,
        batch_stop: &CancellationToken,
    ) -> DmcResult<()> {
        let mut added_dynamic_total = false;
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
                        "No remaining eligible mirror succeeded for {}",
                        redact_url_for_diagnostics(&item.url)
                    ))
                }));
            };

            let mirror_id = mirror_snap.mirror.id();
            let is_official = mirror_snap.mirror.is_official();

            match self
                .attempt_on_mirror(
                    item,
                    staged,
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
                .find(|s| s.mirror.is_official() && !failed_mirrors.contains(s.mirror.id()))?;
            let rewritten = snap.mirror.rewrite_url(&item.url, item.asset_kind)?;
            return Some((snap.clone(), rewritten));
        }

        for snap in active {
            if failed_mirrors.contains(snap.mirror.id()) {
                continue;
            }
            if let Some(rewritten) = snap.mirror.rewrite_url(&item.url, item.asset_kind) {
                return Some((snap.clone(), rewritten));
            }
        }

        None
    }
}
