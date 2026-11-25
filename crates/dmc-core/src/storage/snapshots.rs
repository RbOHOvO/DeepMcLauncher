//! 轻量快照、只读回滚预检与实例锁内的事务恢复（INV-06）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;

use ulid::Ulid;

use super::api_endpoint::{copy_verified, digest_stream};
pub use super::snapshots_io::{
    clear_pending_op, write_pending_op, PendingOpItem, PendingOpJournal, PendingOpRecoveryOutcome,
    SnapshotConfigEntry, SnapshotManifest, SnapshotModEntry,
};
use super::snapshots_io::{
    fingerprint, instance_config, metadata, publish_snapshot, read_configs, read_manifest, recover,
    require_idle, snapshot_dir, validate_configs, ARCHIVE, MAX_CONFIG_BYTES,
};
pub use super::trash::RollbackPreflight;
use super::trash::{public_download_url, DownloadStage};
use super::workspace::{
    current_sha, instance_id_at, mod_path, open_target, safe_path, scan_files, target,
};
use super::{InstanceLockManager, TrashStore};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::net::MultiSourceDownloader;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const INSTANCE: &str = "instance.toml";
const CONFIG_DIRS: &[&str] = &["config", "defaultconfigs"];
const CONFIG_FILES: &[&str] = &[INSTANCE, "options.txt"];
type Configs = BTreeMap<String, Vec<u8>>;

/// 管理实例的轻量快照和可恢复回滚。
#[derive(Clone, Debug, Default)]
pub struct SnapshotManager {
    downloader: Option<MultiSourceDownloader>,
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
        }
    }

    /// 拍摄轻快照。与其他正式实例写操作组合时，调用方持有实例写锁。
    pub fn create_snapshot(
        &self,
        root: &Path,
        base_rev: u64,
        op_kind: &str,
        remote_hints: &BTreeMap<String, Option<String>>,
    ) -> DmcResult<SnapshotManifest> {
        let mut mods = Vec::new();
        for rel in scan_files(root, &["mods"], &[])?
            .into_iter()
            .filter(|rel| mod_path(rel))
        {
            let (file, _) = open_target(root, &rel)?
                .ok_or_else(|| DmcError::not_found("Mod changed during snapshot"))?;
            let (sha256, size_bytes) = digest_stream(file, io::sink())?;
            let remote_url = remote_hints
                .get(&rel)
                .and_then(|hint| hint.as_deref())
                .filter(|url| public_download_url(url))
                .map(str::to_owned);
            mods.push(SnapshotModEntry {
                has_remote_source: remote_hints.contains_key(&rel),
                rel_path: rel,
                sha256,
                size_bytes,
                remote_url,
            });
        }
        let paths = scan_files(root, CONFIG_DIRS, CONFIG_FILES)?;
        if !paths.iter().any(|p| p == INSTANCE) {
            return Err(DmcError::not_found("Snapshot requires instance.toml"));
        }
        let mut manifest = SnapshotManifest {
            schema_version: 1,
            snapshot_id: format!("snap_{}", Ulid::new()),
            created_at: chrono::Utc::now().timestamp(),
            base_rev,
            op_kind: op_kind.to_owned(),
            mods,
            configs: Vec::new(),
        };
        publish_snapshot(root, &mut manifest, &paths)?;
        Ok(manifest)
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
        inspect_sources(root, &manifest, trash)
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
        if instance_id != instance_id_at(root)? {
            return Err(DmcError::invalid_params("Instance id mismatch"));
        }
        let guard = InstanceLockManager
            .acquire_for_write(instance_id, trash.db())
            .await?;
        require_idle(root)?;
        let (manifest, configs) = load_snapshot(root, snapshot_id)?;
        let preflight = inspect_sources(root, &manifest, trash)?;
        preflight.require_sources(skip_missing)?;
        let staged =
            DownloadStage::download_sources(self.downloader.as_ref(), root, &manifest, &preflight)
                .await?;
        let (manager, root, id, trash) = (
            self.clone(),
            root.to_owned(),
            instance_id.to_owned(),
            trash.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _trash = trash.lock()?;
            require_idle(&root)?;
            let preflight = inspect_sources(&root, &manifest, &trash)?;
            preflight.require_sources(skip_missing)?;
            manager.commit_rollback(
                &root,
                &id,
                &manifest,
                configs,
                &preflight,
                &trash,
                staged.as_ref(),
            )
        })
        .await
        .map_err(|err| DmcError::internal(format!("Rollback task failed: {err}")))?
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

    #[allow(clippy::too_many_arguments)]
    fn commit_rollback(
        &self,
        root: &Path,
        instance_id: &str,
        desired: &SnapshotManifest,
        mut configs: Configs,
        plan: &RollbackPreflight,
        trash: &TrashStore,
        staged: Option<&DownloadStage>,
    ) -> DmcResult<()> {
        for entry in &desired.mods {
            if plan.downloadable_from_remote.contains(&entry.rel_path) {
                DownloadStage::open_required(staged, &entry.sha256)?;
            }
        }
        let current = target(root, INSTANCE, false)?.read(MAX_CONFIG_BYTES)?;
        let (base, _) = instance_config(&current, instance_id)?;
        let (_, mut metadata) = instance_config(&configs[INSTANCE], instance_id)?;
        let revision = i64::try_from(base)
            .ok()
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| DmcError::invalid_params("Instance revision overflow"))?;
        metadata.insert("mutation_rev".to_owned(), toml::Value::Integer(revision));
        configs.insert(
            INSTANCE.to_owned(),
            toml::to_string_pretty(&metadata)?.into_bytes(),
        );
        let before = self.create_snapshot(root, base, "rollback_snapshot", &BTreeMap::new())?;
        if before
            .configs
            .iter()
            .find(|e| e.rel_path == INSTANCE)
            .map(|e| &e.sha256)
            != Some(&fingerprint(&current))
        {
            return Err(DmcError::instance_busy(
                "Instance metadata changed during rollback",
            ));
        }
        let mut items = Vec::new();
        let old_mods: BTreeMap<_, _> = before
            .mods
            .iter()
            .map(|e| (e.rel_path.as_str(), e))
            .collect();
        let mut old: BTreeMap<_, _> = before
            .configs
            .iter()
            .map(|e| (e.rel_path.as_str(), &e.sha256))
            .collect();
        old.extend(before.mods.iter().map(|e| (e.rel_path.as_str(), &e.sha256)));
        let mut new: BTreeMap<_, _> = configs
            .iter()
            .map(|(path, data)| (path.as_str(), fingerprint(data)))
            .collect();
        new.extend(
            desired
                .mods
                .iter()
                .map(|e| (e.rel_path.as_str(), e.sha256.clone())),
        );
        let paths: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
        for rel in paths
            .into_iter()
            .filter(|p| *p != INSTANCE)
            .chain([INSTANCE])
        {
            if plan.missing_local_files.iter().any(|p| p == rel) {
                continue;
            }
            let old_sha256 = old.get(rel).map(|sha| (*sha).clone());
            let expected_new_sha256 = new.get(rel).cloned();
            if old_sha256 == expected_new_sha256 {
                continue;
            }
            let backup = if let Some(entry) = old_mods.get(rel) {
                let (mut file, _) = open_target(root, rel)?.ok_or_else(|| {
                    DmcError::instance_busy("Mod changed during rollback preparation")
                })?;
                Some(trash.backup(instance_id, entry, &mut file)?)
            } else {
                old_sha256.as_ref().map(|_| format!("{ARCHIVE}::{rel}"))
            };
            items.push(PendingOpItem {
                rel_path: rel.to_owned(),
                existed_before: old_sha256.is_some(),
                old_backup_ref: backup,
                old_sha256,
                expected_new_sha256,
            });
        }
        let journal = PendingOpJournal {
            pre_snapshot_id: before.snapshot_id,
            created_at: before.created_at,
            op_kind: before.op_kind,
            items,
        };
        write_pending_op(root, &journal)?;
        for item in &journal.items {
            let rel = &item.rel_path;
            if current_sha(root, rel)? != item.old_sha256 {
                return Err(DmcError::instance_busy(
                    "Instance file changed during rollback",
                ));
            }
            let target = target(root, rel, item.expected_new_sha256.is_some())?;
            if let Some(data) = configs.get(rel) {
                target.replace(data)?;
            } else if let Some(sha) = &item.expected_new_sha256 {
                let mut source = match trash.verified_blob(sha)? {
                    Some((_, file)) => file,
                    None => DownloadStage::open_required(staged, sha)?,
                };
                copy_verified(&target, &mut source, sha)?;
            } else {
                target.unlink()?;
            }
        }
        clear_pending_op(root)
    }
}

fn inspect_sources(
    root: &Path,
    m: &SnapshotManifest,
    trash: &TrashStore,
) -> DmcResult<RollbackPreflight> {
    let mut plan = RollbackPreflight {
        snapshot_id: m.snapshot_id.clone(),
        config_files_count: m.configs.len(),
        ..Default::default()
    };
    for entry in &m.configs {
        safe_path(root, &entry.rel_path)?;
    }
    for entry in &m.mods {
        if current_sha(root, &entry.rel_path)?.as_deref() == Some(&entry.sha256) {
            continue;
        }
        let paths = if trash.verified_blob(&entry.sha256)?.is_some() {
            &mut plan.restorable_from_trash
        } else if entry.remote_url.as_deref().is_some_and(public_download_url) {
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
    let mut seen = BTreeSet::new();
    for entry in &m.mods {
        if !mod_path(&entry.rel_path)
            || !seen.insert(&entry.rel_path)
            || entry.sha256.len() != 64
            || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(DmcError::invalid_params("Invalid snapshot Mod entry"));
        }
    }
    Ok((m, configs))
}

/// 用于历史列表的快照摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotSummary {
    /// 快照 ID。
    pub snapshot_id: String,
    /// 快照时间（Unix 秒）。
    pub created_at: i64,
    /// 拍摄时的实例修订号。
    pub base_rev: u64,
    /// 触发快照的操作类别。
    pub op_kind: String,
    /// Mod 文件数。
    pub mods_count: usize,
    /// 归档配置文件数。
    pub config_files_count: usize,
}

impl From<SnapshotManifest> for SnapshotSummary {
    fn from(m: SnapshotManifest) -> Self {
        Self {
            snapshot_id: m.snapshot_id,
            created_at: m.created_at,
            base_rev: m.base_rev,
            op_kind: m.op_kind,
            mods_count: m.mods.len(),
            config_files_count: m.configs.len(),
        }
    }
}
