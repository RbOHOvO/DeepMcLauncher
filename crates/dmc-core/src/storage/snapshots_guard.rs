//! 在同一实例写锁内验证回滚条件并提交快照事务。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{
    current_sha, inspect_sources, instance_config, instance_id_at, load_snapshot, require_idle,
    scan_files, target, DownloadStage, InstanceLockManager, SnapshotManager, SnapshotManifest,
    TrashStore, CONFIG_DIRS, CONFIG_FILES, INSTANCE, MAX_CONFIG_BYTES, METADATA_ONLY_SCHEMA,
    PACK_DIRS,
};
use crate::{DmcError, DmcResult};

/// 带锁内前置守卫校验的快照回滚结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardedRollbackOutcome {
    /// 锁内守卫通过并已完成原子回滚。
    RolledBack,
    /// 锁内守卫拒绝，实例与回收区未写入。
    GuardRejected,
}

impl SnapshotManager {
    /// 返回快照中指定相对路径的原始 SHA-256，缺失时返回空值。
    pub fn snapshot_entry_fingerprint(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        rel_path: &str,
    ) -> DmcResult<Option<String>> {
        let (manifest, configs) = load_snapshot(root, snapshot_id)?;
        instance_config(&configs[INSTANCE], instance_id)?;
        Ok(manifest
            .configs
            .into_iter()
            .find(|entry| entry.rel_path == rel_path)
            .map(|entry| entry.sha256)
            .or_else(|| {
                manifest
                    .mods
                    .into_iter()
                    .chain(manifest.packs)
                    .find(|entry| entry.rel_path == rel_path)
                    .map(|entry| entry.sha256)
            }))
    }

    /// 检查快照会恢复的其他文件仍处于基线，避免撤回覆盖无关外部修改。
    ///
    /// 调用方须持有实例写锁。无法由轻快照恢复的目标将拒绝撤回。
    pub fn untouched_snapshot_matches(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        targets: &BTreeMap<String, Option<String>>,
    ) -> DmcResult<bool> {
        let (manifest, configs) = load_snapshot(root, snapshot_id)?;
        let baseline: BTreeMap<_, _> = manifest
            .configs
            .iter()
            .map(|entry| (&entry.rel_path, entry.sha256.as_str()))
            .chain(
                manifest
                    .mods
                    .iter()
                    .chain(&manifest.packs)
                    .map(|entry| (&entry.rel_path, entry.sha256.as_str())),
            )
            .collect();
        if targets.keys().any(|path| {
            !(tracks_absence(manifest.schema_version, path) || baseline.contains_key(path))
        }) {
            return Ok(false);
        }
        let present = if manifest.schema_version == METADATA_ONLY_SCHEMA {
            vec![INSTANCE.to_owned()]
        } else if manifest.schema_version == 1 {
            scan_files(
                root,
                &["mods", "config", "defaultconfigs"],
                &[INSTANCE, "options.txt"],
            )?
        } else {
            let mut directories = CONFIG_DIRS.to_vec();
            directories.push("mods");
            directories.extend_from_slice(PACK_DIRS);
            scan_files(root, &directories, CONFIG_FILES)?
        };
        let paths: BTreeSet<_> = present.iter().chain(baseline.keys().copied()).collect();
        for path in paths {
            if path != INSTANCE
                && !targets.contains_key(path)
                && current_sha(root, path)?.as_deref() != baseline.get(path).copied()
            {
                return Ok(false);
            }
        }
        if !targets.contains_key(INSTANCE) {
            let current = target(root, INSTANCE, false)?.read(MAX_CONFIG_BYTES)?;
            let (_, mut current) = instance_config(&current, instance_id)?;
            let (_, mut baseline) = instance_config(&configs[INSTANCE], instance_id)?;
            current.remove("mutation_rev");
            baseline.remove("mutation_rev");
            if current != baseline {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reject stale undo requests under the same write lock used to restore the snapshot.
    pub async fn rollback_snapshot_checked(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        trash: &TrashStore,
        skip_missing: bool,
        expected_rev: Option<u64>,
    ) -> DmcResult<()> {
        self.rollback_cancellable(
            root,
            instance_id,
            snapshot_id,
            trash,
            skip_missing,
            expected_rev,
            CancellationToken::new(),
        )
        .await
        .map(|_| ())
    }

    /// Return the exact paths omitted from a committed rollback.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn rollback_cancellable(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        trash: &TrashStore,
        skip_missing: bool,
        expected_rev: Option<u64>,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<String>> {
        self.rollback_with_conditions(
            root,
            instance_id,
            snapshot_id,
            trash,
            skip_missing,
            expected_rev,
            cancel,
            |_| Ok(true),
        )
        .await
        .map(|(_, skipped)| skipped)
    }

    /// 在同一写锁内检查前置条件，在提交前复核，并推进实例修订号。
    ///
    /// 守卫必须为只读操作，且不得尝试重新获取同一实例写锁。
    pub async fn rollback_snapshot_guarded(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        trash: &TrashStore,
        skip_missing: bool,
        verify_under_lock: impl Fn(&Path) -> DmcResult<bool> + Send + 'static,
    ) -> DmcResult<GuardedRollbackOutcome> {
        self.rollback_with_conditions(
            root,
            instance_id,
            snapshot_id,
            trash,
            skip_missing,
            None,
            CancellationToken::new(),
            verify_under_lock,
        )
        .await
        .map(|(outcome, _)| outcome)
    }

    #[allow(clippy::too_many_arguments)]
    async fn rollback_with_conditions(
        &self,
        root: &Path,
        instance_id: &str,
        snapshot_id: &str,
        trash: &TrashStore,
        skip_missing: bool,
        expected_rev: Option<u64>,
        cancel: CancellationToken,
        verify_under_lock: impl Fn(&Path) -> DmcResult<bool> + Send + 'static,
    ) -> DmcResult<(GuardedRollbackOutcome, Vec<String>)> {
        let guard = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("Snapshot rollback cancelled")),
            result = InstanceLockManager.acquire_for_write(instance_id, trash.db()) => result?,
        };
        let root = root.to_owned();
        let id = instance_id.to_owned();
        let snapshot_id = snapshot_id.to_owned();
        let trash = trash.clone();
        let (check_root, check_id, check_trash, check_db) =
            (root.clone(), id.clone(), trash.clone(), self.db.clone());
        let prepared = tokio::task::spawn_blocking(move || {
            require_idle(&check_root)?;
            if check_id != instance_id_at(&check_root)? {
                return Err(DmcError::invalid_params("Instance id mismatch"));
            }
            if expected_rev.is_some() {
                let current = target(&check_root, INSTANCE, false)?.read(MAX_CONFIG_BYTES)?;
                require_revision(instance_config(&current, &check_id)?.0, expected_rev)?;
            }
            if !verify_under_lock(&check_root)? {
                return Ok(None);
            }
            let (manifest, configs) = load_snapshot(&check_root, &snapshot_id)?;
            let _trash = check_trash.lock()?;
            let preflight =
                inspect_sources(&check_root, &manifest, &check_trash, check_db.as_deref())?;
            preflight.require_sources(skip_missing)?;
            let lease = check_trash.pin_hashes(
                manifest
                    .mods
                    .iter()
                    .chain(&manifest.packs)
                    .map(|entry| entry.sha256.clone()),
            )?;
            Ok(Some((
                guard,
                lease,
                verify_under_lock,
                manifest,
                configs,
                preflight,
            )))
        })
        .await
        .map_err(join_error)??;
        let Some((guard, lease, verify_under_lock, manifest, configs, preflight)) = prepared else {
            return Ok((GuardedRollbackOutcome::GuardRejected, vec![]));
        };
        let staged = DownloadStage::download_sources(
            self.downloader.as_ref(),
            self.db.as_deref(),
            &root,
            &manifest,
            &preflight,
            cancel.clone(),
        )
        .await?;
        let manager = self.clone();
        tokio::task::spawn_blocking(move || {
            let (_guard, _lease) = (guard, lease);
            let _trash = trash.lock()?;
            require_idle(&root)?;
            let preflight = inspect_sources(&root, &manifest, &trash, manager.db.as_deref())?;
            if !verify_under_lock(&root)? {
                return Ok((GuardedRollbackOutcome::GuardRejected, vec![]));
            }
            preflight.require_sources(skip_missing)?;
            manager.commit_rollback(
                &root,
                &id,
                &manifest,
                configs,
                &preflight,
                &trash,
                staged.as_ref(),
                expected_rev,
                &cancel,
            )?;
            Ok((
                GuardedRollbackOutcome::RolledBack,
                preflight.missing_local_files,
            ))
        })
        .await
        .map_err(join_error)?
    }
}

pub(super) fn require_revision(current: u64, expected: Option<u64>) -> DmcResult<()> {
    if expected.is_some_and(|rev| rev != current) {
        return Err(DmcError::new(
            crate::ErrorCode::CloneBaseConflict,
            "Instance revision changed before rollback",
        ));
    }
    Ok(())
}

/// 判断该版本的清单是否能证明指定路径原本不存在。
pub(super) fn tracks_absence(schema_version: u32, rel: &str) -> bool {
    use super::{mod_path, pack_path};
    use crate::storage::snapshot_budget::config_path;
    if schema_version == METADATA_ONLY_SCHEMA {
        return false;
    }
    mod_path(rel)
        || (config_path(rel)
            && (schema_version >= 2 || (rel != ".dmc/PROJECT.md" && !rel.starts_with("kubejs/"))))
        || (schema_version >= 2 && pack_path(rel))
}

fn join_error(error: tokio::task::JoinError) -> DmcError {
    DmcError::internal(format!("Rollback task failed: {error}"))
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
