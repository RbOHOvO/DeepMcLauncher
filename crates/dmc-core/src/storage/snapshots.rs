//! 轻量快照、只读回滚预检与实例锁内的事务恢复（INV-06）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use super::api_endpoint::{copy_verified, digest_stream};
/// 实例写事务的恢复日志与恢复结果。
pub use super::pending_op::{
    clear_pending_op, write_pending_op, PendingOpItem, PendingOpJournal, PendingOpRecoveryOutcome,
};
use super::pending_op::{recover, require_idle};
use super::snapshots_io::{
    fingerprint, instance_config, metadata, read_configs, read_manifest, snapshot_dir,
    validate_configs, ARCHIVE, MAX_CONFIG_BYTES, METADATA_ONLY_SCHEMA,
};
/// 快照清单及各类文件条目。
pub use super::snapshots_io::{SnapshotConfigEntry, SnapshotManifest, SnapshotModEntry};
/// 回滚所需文件的来源预检结果。
pub use super::trash::RollbackPreflight;
use super::trash::{lookup_mod_source, public_download_url, DownloadStage};

#[path = "snapshots_commit.rs"]
mod snapshots_commit;
#[path = "snapshots_create.rs"]
mod snapshots_create;
#[path = "snapshots_guard.rs"]
mod snapshots_guard;
use super::dir_handle::BoundDir;
use super::workspace::{
    current_sha, instance_id_at, mod_path, open_target, open_target_bound, pack_path, safe_path,
    scan_files, scan_files_bound, target,
};
use super::{AppDb, InstanceLockManager, TrashStore};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::net::MultiSourceDownloader;
use snapshots_guard::tracks_absence;
/// 带锁回滚与快照列表的结果类型。
pub use snapshots_guard::{GuardedRollbackOutcome, SnapshotSummary};

use super::snapshot_budget::{CONFIG_DIRS, CONFIG_FILES, INSTANCE};
const PACK_DIRS: &[&str] = &["datapacks", "resourcepacks", "shaderpacks"];

type Configs = BTreeMap<String, Vec<u8>>;

/// 管理实例的轻量快照和可恢复回滚。
#[derive(Clone, Debug, Default)]
pub struct SnapshotManager {
    downloader: Option<MultiSourceDownloader>,
    db: Option<Arc<AppDb>>,
}

impl SnapshotManager {
    /// 构造可离线工作的快照管理器，回滚仅在需要远端资源时初始化下载器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 共用应用已配置的下载器，包括代理与全局限流。
    pub fn with_downloader(downloader: MultiSourceDownloader) -> Self {
        Self {
            downloader: Some(downloader),
            db: None,
        }
    }

    /// 同时绑定下载器与状态数据库，支持自动查询 `mod_source:<sha256>` 远端溯源。
    pub fn with_downloader_and_db(downloader: MultiSourceDownloader, db: Arc<AppDb>) -> Self {
        Self {
            downloader: Some(downloader),
            db: Some(db),
        }
    }

    /// 为离线快照管理器附加状态数据库句柄，启用 `mod_source:<sha256>` 溯源回退。
    pub fn with_db(mut self, db: Arc<AppDb>) -> Self {
        self.db = Some(db);
        self
    }

    /// 按生成时间降序列出具备有效清单及配置归档的轻快照。
    pub fn list_snapshots(&self, root: &Path) -> DmcResult<Vec<SnapshotSummary>> {
        let mut summaries = Vec::new();
        match metadata(root).and_then(|meta| Rc::new(meta).child("snapshots")) {
            Err(e) if e.code == ErrorCode::NotFound => return Ok(summaries),
            result => {
                result?;
            }
        }
        for entry in fs::read_dir(root.join(".dmc/snapshots"))? {
            if let Some(id) = entry?.file_name().to_str() {
                if let Ok((manifest, _)) = load_snapshot(root, id) {
                    summaries.push(manifest.into());
                }
            }
        }
        summaries.sort_unstable_by(|a: &SnapshotSummary, b| {
            (b.created_at, &b.snapshot_id).cmp(&(a.created_at, &a.snapshot_id))
        });
        Ok(summaries)
    }

    /// 只读检查归档、当前文件、回收副本和远端恢复来源。
    pub fn preflight_rollback(
        &self,
        root: &Path,
        snapshot_id: &str,
        trash: &TrashStore,
    ) -> DmcResult<RollbackPreflight> {
        let (manifest, _) = load_snapshot(root, snapshot_id)?;
        inspect_sources(root, &manifest, trash, self.db.as_deref())
    }

    /// 在调用方持实例写锁时安全删除单份轻快照（拒绝存在未完成事务或软链篡改）。
    pub fn delete_snapshot(&self, root: &Path, snapshot_id: &str) -> DmcResult<()> {
        super::validate_id(snapshot_id)?;
        require_idle(root)?;
        let snapshots = Rc::new(metadata(root)?).child("snapshots")?;
        let dir = snapshots.child(snapshot_id)?;
        let _manifest = read_manifest(&dir, snapshot_id)?;
        drop(dir);
        snapshots.remove_dir_tree_bound(snapshot_id)
    }

    /// 在实例写锁内完整回滚，并推进当前修订号。
    pub async fn rollback_snapshot(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        trash: &TrashStore,
        skip_missing: bool,
    ) -> DmcResult<()> {
        self.rollback_snapshot_checked(root, instance_id, snapshot_id, trash, skip_missing, None)
            .await
    }

    /// 在同一实例写锁内预检并恢复未完成的操作。
    pub async fn recover_pending_op(
        &self,
        root: &Path,
        trash: &TrashStore,
    ) -> DmcResult<PendingOpRecoveryOutcome> {
        let id = instance_id_at(root)?;
        let guard = InstanceLockManager
            .acquire_for_write(&id, trash.db())
            .await?;
        let (root, trash) = (root.to_owned(), trash.clone());
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _trash = trash.lock()?;
            recover(&root, &trash)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Recovery task failed: {err}")))?
    }
}

fn scan_blob_entries_bound(
    bound: &BoundDir,
    dirs: &[&str],
    valid: fn(&str) -> bool,
    remote_hints: &BTreeMap<String, Option<String>>,
    db: Option<&AppDb>,
) -> DmcResult<Vec<SnapshotModEntry>> {
    let mut entries = Vec::new();
    for rel in scan_files_bound(bound, dirs, &[])?
        .into_iter()
        .filter(|r| valid(r))
    {
        let (file, _) = open_target_bound(bound, &rel)?
            .ok_or_else(|| DmcError::not_found("Instance file changed during snapshot"))?;
        let (sha256, size_bytes) = digest_stream(file, io::sink())?;
        let hinted = remote_hints.get(&rel);
        let remote_url = hinted
            .and_then(|hint| hint.as_deref())
            .filter(|url| public_download_url(url))
            .map(str::to_owned)
            .or(lookup_mod_source(db, &sha256)?);
        entries.push(SnapshotModEntry {
            has_remote_source: hinted.is_some() || remote_url.is_some(),
            rel_path: rel,
            sha256,
            size_bytes,
            remote_url,
        });
    }
    Ok(entries)
}

fn inspect_sources(
    root: &Path,
    m: &SnapshotManifest,
    trash: &TrashStore,
    db: Option<&AppDb>,
) -> DmcResult<RollbackPreflight> {
    let mut plan = RollbackPreflight {
        snapshot_id: m.snapshot_id.clone(),
        config_files_count: m.configs.len(),
        ..Default::default()
    };
    for entry in &m.configs {
        safe_path(root, &entry.rel_path)?;
    }
    let mut local = BTreeSet::new();
    if !m.mods.is_empty() || !m.packs.is_empty() {
        for rel in scan_files(
            root,
            &["mods", "datapacks", "resourcepacks", "shaderpacks"],
            &[],
        )? {
            if mod_path(&rel) || pack_path(&rel) {
                if let Some(sha) = current_sha(root, &rel)? {
                    local.insert(sha);
                }
            }
        }
    }
    for entry in m.mods.iter().chain(&m.packs) {
        safe_path(root, &entry.rel_path)?;
        if local.contains(&entry.sha256) {
            continue;
        }
        let has_remote = entry.remote_url.as_deref().is_some_and(public_download_url)
            || lookup_mod_source(db, &entry.sha256)?.is_some();
        let paths = if trash.verified_blob(&entry.sha256)?.is_some() {
            &mut plan.restorable_from_trash
        } else if has_remote {
            &mut plan.downloadable_from_remote
        } else {
            &mut plan.missing_local_files
        };
        paths.push(entry.rel_path.clone());
    }
    Ok(plan)
}

fn load_snapshot(root: &Path, id: &str) -> DmcResult<(SnapshotManifest, Configs)> {
    let dir = snapshot_dir(root, id)?;
    let m = read_manifest(&dir, id)?;
    let configs = read_configs(&dir)?;
    validate_configs(&m, &configs)?;
    for (items, valid_path) in [
        (&m.mods, mod_path as fn(&str) -> bool),
        (&m.packs, pack_path as fn(&str) -> bool),
    ] {
        let mut seen = BTreeSet::new();
        for entry in items {
            if !valid_path(&entry.rel_path)
                || !seen.insert(&entry.rel_path)
                || entry.sha256.len() != 64
                || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(DmcError::invalid_params("Invalid snapshot Mod entry"));
            }
        }
    }
    Ok((m, configs))
}
