//! 使用已绑定的实例目录生成轻量快照及其清单。

use std::collections::BTreeMap;
use std::path::Path;

use ulid::Ulid;

use super::{scan_blob_entries_bound, SnapshotManager, SnapshotManifest, PACK_DIRS};
use crate::storage::dir_handle::BoundDir;
use crate::storage::snapshot_budget::{config_paths_bound, INSTANCE};
use crate::storage::snapshots_io::publish_snapshot;
use crate::storage::workspace::{mod_path, pack_path};
use crate::{DmcError, DmcResult};

impl SnapshotManager {
    /// 拍摄轻快照。与其他正式实例写操作组合时，调用方持有实例写锁。
    pub fn create_snapshot(
        &self,
        root: &Path,
        base_rev: u64,
        op_kind: &str,
        remote_hints: &BTreeMap<String, Option<String>>,
    ) -> DmcResult<SnapshotManifest> {
        let bound = BoundDir::open(root)?;
        self.create_snapshot_bound(&bound, base_rev, op_kind, remote_hints)
    }

    /// 使用事务已核实的实例根和目录句柄拍摄前置快照（枚举、哈希与发布全程复用同一句柄）。
    pub(crate) fn create_snapshot_bound(
        &self,
        bound: &BoundDir,
        base_rev: u64,
        op_kind: &str,
        remote_hints: &BTreeMap<String, Option<String>>,
    ) -> DmcResult<SnapshotManifest> {
        bound.verify()?;
        let db = self.db.as_deref();
        let mods = scan_blob_entries_bound(bound, &["mods"], mod_path, remote_hints, db)?;
        let packs = scan_blob_entries_bound(bound, PACK_DIRS, pack_path, remote_hints, db)?;
        let paths = config_paths_bound(bound)?;
        if !paths.iter().any(|p| p == INSTANCE) {
            return Err(DmcError::not_found("Snapshot requires instance.toml"));
        }
        let mut manifest = SnapshotManifest {
            schema_version: 2,
            snapshot_id: format!("snap_{}", Ulid::new()),
            created_at: chrono::Utc::now().timestamp(),
            base_rev,
            op_kind: op_kind.to_owned(),
            mods,
            configs: Vec::new(),
            packs,
        };
        publish_snapshot(bound, &mut manifest, &paths)?;
        Ok(manifest)
    }
}

#[cfg(all(test, unix))]
#[path = "snapshots_create_tests.rs"]
mod tests;
