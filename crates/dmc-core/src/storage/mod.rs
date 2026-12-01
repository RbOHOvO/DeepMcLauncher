//! 双根文件系统与持久化存储底座（`storage` 模块总入口）。
//!
//! 统一收口应用私有根（`<AppDir>`）与游戏数据根（`<DataRoot>`）路径管理、全局配置 `config.toml`、
//! 嵌入式 WAL `app.db`（进程与回收区/中文索引）、单源真值 `instance.toml` 原子事务以及 64 KiB 流式文件哈希。

/// 桌面本机 HTTP API 的私有端点文件。
pub mod api_endpoint;

/// 按会话隔离并分页读取脱敏产物。
pub mod artifacts;
/// 全局配置持久化。
pub mod config;
/// 运行态与索引数据库。
pub mod db;
/// 父目录句柄约束的跨平台文件提交。
pub(crate) mod dir_handle;
/// 文件指纹与校验。
pub mod hash;
/// 正式实例及其配置事务。
pub mod instances;
pub(crate) mod launch_trust;
/// 应用写者与实例锁。
pub mod locks;
/// 绑定目录句柄和安全文件打开。
pub(crate) mod metadata_dir;
/// 双根目录和持久化路径。
pub mod paths;
mod pending_op;
mod run_leases;
/// 轻快照配置的归档预算。
pub(crate) mod snapshot_budget;
/// 轻快照、回滚预检与防半残恢复。
pub mod snapshots;
mod snapshots_io;
/// 本地回收区、文件恢复与淘汰。
pub mod trash;
/// 实例沙盒工作区的安全文件操作。
pub mod workspace;

/// 本机 API 端点文件读写。
pub use api_endpoint::*;
/// 脱敏产物存储、摘要与分页类型。
pub use artifacts::*;
/// 全局配置仓库。
pub use config::ConfigStore;
/// 状态数据库和索引记录。
pub use db::{AppDb, TrashEntryRecord, ZhModRecord, ZhModSearchHit};
/// 流式文件指纹与完整性校验。
pub use hash::{
    hash_file, hash_file_sync, sha1_file_sync, sha256_file_sync, verify_file_hash,
    verify_file_hash_sync, HASH_BUFFER_BYTES,
};
/// 实例配置仓库与诊断。
pub use instances::{
    compute_toml_fingerprint, BrokenInstanceDiagnostic, InstanceListOutcome, InstanceStore,
};
/// 应用写者和实例锁接口。
pub use locks::{validate_id, AppLock, InstallRegistry, InstanceInstallGuard, InstanceLockManager};
/// 拒绝跟随软链或重解析点的只读普通文件句柄打开器。
pub use metadata_dir::open_regular_nofollow as open_regular_file_nofollow;
/// 应用目录与数据根路径。
pub use paths::FsPaths;

/// 实例快照和可恢复事务类型。
pub use snapshots::{
    clear_pending_op, write_pending_op, GuardedRollbackOutcome, PendingOpItem, PendingOpJournal,
    PendingOpRecoveryOutcome, SnapshotConfigEntry, SnapshotManager, SnapshotManifest,
    SnapshotModEntry, SnapshotSummary,
};
/// 回收区与回滚预检。
pub use trash::*;
/// 玩家工作区读写和检索。
pub use workspace::*;

#[cfg(test)]
#[path = "tests/m2_storage.rs"]
mod m2_storage;

/// 隔离副本复用的句柄绑定 I/O 和回收区事务。
/// 副本文件受控读写与句柄绑定替换助手。
pub mod clone_io {
    use std::fs::File;
    use std::path::Path;
    use std::rc::Rc;

    use super::{api_endpoint, metadata_dir::MetadataDir, paths, snapshots_io, workspace};
    use super::{SnapshotModEntry, TrashStore};
    use crate::{DmcError, DmcResult};

    /// 校验副本或正式实例的完整目录链。
    pub(crate) fn check_root(data_root: &Path, group: &str, id: &str) -> DmcResult<()> {
        let data = Rc::new(MetadataDir::open(data_root)?);
        let group = Rc::new(data.child(group)?);
        group.child(id)?;
        Ok(())
    }

    /// 判断软链或 Windows 重解析点。
    pub(crate) use super::paths::is_symlink_or_reparse as is_link;

    /// 建立私有目录树。
    pub(crate) fn ensure_tree(root: &Path, children: &[&str]) -> DmcResult<()> {
        paths::ensure_tree(root, children)
    }

    /// 同步目录发布或删除。
    pub(crate) fn sync_dir(path: &Path) -> DmcResult<()> {
        paths::sync_dir(path)
    }

    /// 删除已校验的副本目录及其内容。
    pub(crate) fn remove_dir(path: &Path) -> DmcResult<()> {
        paths::remove_dir_all_resilient(path)?;
        Ok(())
    }

    /// 使用实例沙盒和父目录句柄打开普通文件。
    pub(crate) fn open(root: &Path, rel: &str) -> DmcResult<Option<(File, u64)>> {
        workspace::open_target(root, rel)
    }

    /// 通过同一沙盒计算当前文件的指纹。
    pub(crate) fn sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
        workspace::current_sha(root, rel)
    }

    /// 读取版本配置的有界原始字节。
    pub(crate) fn read_config(root: &Path) -> DmcResult<Vec<u8>> {
        workspace::target(root, "instance.toml", false)?.read(snapshots_io::MAX_CONFIG_BYTES)
    }

    /// 原子写入副本元数据或版本配置。
    pub(crate) fn replace_meta(root: &Path, name: &str, bytes: &[u8]) -> DmcResult<()> {
        MetadataDir::open(root)?.replace(name, bytes)
    }

    /// 有界读取副本的独立生命周期元数据。
    pub(crate) fn read_meta(root: &Path, name: &str, limit: u64) -> DmcResult<Vec<u8>> {
        MetadataDir::open(root)?.read_bounded(name, limit)
    }

    /// Reopen every component below the data root without following links. The clone
    /// lifecycle has already checked the metadata identity under the target lock.
    fn managed_clone(root: &Path) -> DmcResult<MetadataDir> {
        let invalid = || DmcError::sandbox_violation("Expected a managed clone directory");
        let id = root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let collection = root.parent().ok_or_else(invalid)?;
        if collection.file_name().and_then(|s| s.to_str()) != Some("clones") {
            return Err(invalid());
        }
        MetadataDir::open(collection.parent().ok_or_else(invalid)?)?
            .child("clones")?
            .child(id)
    }

    const BISECT: &str = "bisect.json";

    pub(crate) fn read_bisect(root: &Path, limit: u64) -> DmcResult<Option<Vec<u8>>> {
        let clone = managed_clone(root)?;
        match clone
            .child(".dmc")
            .and_then(|dir| dir.read_bounded(BISECT, limit))
        {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.code == crate::ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(crate) fn write_bisect(root: &Path, bytes: &[u8]) -> DmcResult<()> {
        managed_clone(root)?
            .ensure_directory(".dmc")?
            .replace(BISECT, bytes)
    }

    pub(crate) fn remove_bisect(root: &Path) -> DmcResult<()> {
        managed_clone(root)?.child(".dmc")?.unlink(BISECT)
    }

    /// 原子发布已完成的私有副本。
    pub(crate) fn publish(parent: &Path, temporary: &str, name: &str) -> DmcResult<()> {
        MetadataDir::open(parent)?.publish(temporary, name)
    }

    /// 保证回收记录的准备与正式实例提交期间无淘汰插入。
    pub(crate) fn with_trash<T>(
        trash: &TrashStore,
        commit: impl FnOnce() -> DmcResult<T>,
    ) -> DmcResult<T> {
        let _guard = trash.lock()?;
        commit()
    }

    /// 在改动正式目标前持久保存旧态供中断恢复。
    pub(crate) fn backup(
        trash: &TrashStore,
        root: &Path,
        id: &str,
        rel: &str,
        hash: String,
        has_remote_source: bool,
    ) -> DmcResult<String> {
        let (mut file, size_bytes) =
            open(root, rel)?.ok_or_else(|| DmcError::instance_busy("目标文件在备份前已变更。"))?;
        let entry = SnapshotModEntry {
            rel_path: rel.to_owned(),
            sha256: hash,
            size_bytes,
            has_remote_source,
            remote_url: None,
        };
        trash.backup(id, &entry, &mut file)
    }

    /// 经已验证的打开句柄复制，指纹吻合后才发布。
    pub fn replace_file(root: &Path, rel: &str, source: &mut File, sha: &str) -> DmcResult<()> {
        api_endpoint::copy_verified(&workspace::target(root, rel, true)?, source, sha)
    }

    /// Bind the same managed mods directory used by the no-replace rename.
    pub(crate) fn bound_mods(root: &Path) -> DmcResult<super::dir_handle::BoundDir> {
        super::dir_handle::BoundDir::from_metadata(
            managed_clone(root)?.child("mods")?,
            root.join("mods"),
        )
    }

    /// 在副本模组目录内原子改名，不覆盖已有模组。
    pub(crate) fn rename_mod(root: &Path, from: &str, to: &str) -> DmcResult<()> {
        let mods = managed_clone(root)?.child("mods")?;
        let (from, to) = (from.strip_prefix("mods/"), to.strip_prefix("mods/"));
        match (from, to) {
            (Some(from), Some(to)) if !from.contains('/') && !to.contains('/') => {
                mods.publish(from, to)
            }
            _ => Err(DmcError::sandbox_violation("无效的副本模组路径。")),
        }
    }

    /// 经已验证的父目录句柄删除玩家文件。
    pub(crate) fn unlink(root: &Path, rel: &str) -> DmcResult<()> {
        workspace::target(root, rel, false)?.unlink()
    }
}

#[cfg(test)]
#[path = "tests/m3_artifacts.rs"]
mod m3_artifacts;
