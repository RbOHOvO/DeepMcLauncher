//! 本地 Mod 回收区管理、完整性校验、回滚租约与日志保护淘汰（INV-06）。

mod eviction;
#[path = "trash_stage.rs"]
mod trash_stage;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use ulid::Ulid;

use super::api_endpoint::{copy_verified, digest_stream, rename_with_retry};
use super::dir_handle::{BoundDir, BoundTarget};
use super::metadata_dir::MetadataDir;
use super::paths::{ensure_tree, sync_dir};
use super::workspace::BoundFile;
use super::{AppDb, FsPaths, TrashEntryRecord};
use crate::error::{DmcError, DmcResult, ErrorCode};

/// 回收区保护租约与淘汰结果。
pub use eviction::{TrashEvictionReport, TrashLease};
/// 回滚预检提供给调用方的来源分类。
pub use trash_stage::RollbackPreflight;
/// 回滚下载准备和远端来源校验。
pub(super) use trash_stage::{lookup_mod_source, public_download_url, DownloadStage};

/// 本地回收区默认容量（2 GiB）。
pub const TRASH_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 本地回收区默认保留期（14 天）。
pub const TRASH_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
const BLOB_PREFIX: &str = "trash/blobs/";
static TRASH_MUTATION: Mutex<()> = Mutex::new(());

/// 在同一数据卷保存旧 Mod 的回收区句柄。
#[derive(Clone, Debug)]
pub struct TrashStore {
    paths: FsPaths,
    db: Arc<AppDb>,
}

impl TrashStore {
    /// 使用同一个数据根与应用数据库构造回收区。
    pub fn new(paths: FsPaths, db: Arc<AppDb>) -> Self {
        let db = Arc::new(db.with_trash_root(&paths.data_root));
        Self { paths, db }
    }

    /// 同盘移动旧文件并登记，登记失败时将文件移回。
    pub fn move_to_trash(
        &self,
        src_path: &Path,
        instance_id: &str,
        rel_path: &str,
        has_remote_source: bool,
    ) -> DmcResult<TrashEntryRecord> {
        let _guard = self.lock()?;
        let (mut source, _) = BoundFile::from_path(src_path)?
            .open()?
            .ok_or_else(|| DmcError::not_found("Missing source file"))?;
        let (sha, size) = digest_stream(&mut source, io::sink())?;
        drop(source);
        let record = new_record(instance_id, rel_path, has_remote_source, sha, size);
        let dir = self.prepare_blobs()?;
        let dest = dir.join(&record.blob_filename);
        let parent = src_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        rename_with_retry(src_path, &dest)?;
        if let Err(err) = (|| {
            sync_dir(&dir)?;
            sync_dir(parent)?;
            self.db.insert_trash_entry(&record)
        })() {
            rename_with_retry(&dest, src_path).map_err(|rollback| {
                DmcError::internal(format!(
                    "Could not restore source after trash registration failed: {rollback}"
                ))
            })?;
            sync_dir(parent)?;
            sync_dir(&dir)?;
            return Err(err);
        }
        Ok(record)
    }

    /// 校验回收副本的 SHA-256 并原子复制到目标，保留回收副本。
    pub fn restore_blob_to(&self, sha256: &str, dest_path: &Path) -> DmcResult<TrashEntryRecord> {
        let _guard = self.lock()?;
        let (record, mut source) = self
            .verified_blob(sha256)?
            .ok_or_else(|| DmcError::rollback_missing_files("No intact trash blob"))?;
        if let Some(dir) = dest_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        copy_verified(&BoundFile::from_path(dest_path)?, &mut source, sha256)?;
        Ok(record)
    }

    /// 检查指定指纹是否存在至少一条仍有磁盘文件的回收记录。
    pub fn has_valid_blob(&self, sha256: &str) -> DmcResult<bool> {
        for record in self.db.trash_by_sha256(sha256, -1)? {
            if self.open_blob(&record.blob_filename)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 取得回滚与淘汰共用的文件事务锁。
    pub(crate) fn lock(&self) -> DmcResult<MutexGuard<'static, ()>> {
        TRASH_MUTATION
            .lock()
            .map_err(|_| DmcError::internal("Trash lock was poisoned"))
    }

    /// 供快照写锁检查活跃游戏进程。
    pub(super) fn db(&self) -> &AppDb {
        &self.db
    }

    /// 备妥旧 Mod；正式文件继续保留到日志持久化之后。
    pub(crate) fn backup(
        &self,
        instance_id: &str,
        entry: &super::SnapshotModEntry,
        source: &mut File,
    ) -> DmcResult<String> {
        let record = new_record(
            instance_id,
            &entry.rel_path,
            entry.has_remote_source,
            entry.sha256.clone(),
            entry.size_bytes,
        );
        let dest = self.prepare_blobs()?.join(&record.blob_filename);
        let blob = BoundFile::from_path(&dest)?;
        copy_verified(&blob, source, &entry.sha256)?;
        if let Err(err) = self.db.insert_trash_entry(&record) {
            blob.unlink()?;
            return Err(err);
        }
        Ok(format!("{BLOB_PREFIX}{}", record.blob_filename))
    }

    /// Check the actual directory containing the mod before a retirement journal is published.
    pub(crate) fn require_retirement_volume(&self, source: &BoundTarget) -> DmcResult<()> {
        let ((volume, _), _) = source.directory_identity_and_name();
        check_retirement_volume(volume, self.blob_dir()?.identity()?.0)
    }

    /// 将退役文件移到独立暂存名。仅当它与已刷盘备份一致时才清理重复副本。
    pub(crate) fn retire_file(&self, source: &BoundTarget, backup: &str) -> DmcResult<()> {
        let name = blob_name(backup)
            .ok_or_else(|| DmcError::invalid_params("Invalid retirement backup reference"))?;
        // blob_name validated the digest and the entire filename.
        let expected = &name[..64];
        let data = BoundDir::open_trusted_root(&self.paths.data_root)?;
        let blob = data.target(&Path::new(BLOB_PREFIX).join(name), false)?;
        if blob.sha()?.as_deref() != Some(expected) {
            return Err(DmcError::rollback_missing_files(
                "Trash backup missing or damaged",
            ));
        }
        let staging_name = format!(".retire-{}", Ulid::new());
        let staging = blob.sibling(Path::new(&staging_name))?;
        source.rename_to(&staging)?;
        if staging.sha()?.as_deref() != Some(expected) {
            return Err(DmcError::conflict(format!(
                "Retired file changed before removal. Its contents were preserved in trash/blobs/{staging_name}."
            )));
        }
        staging.unlink()
    }

    /// 查找一份完整备份，跳过指纹相同但损坏或已经缺失的副本。
    pub(super) fn verified_blob(&self, sha: &str) -> DmcResult<Option<(TrashEntryRecord, File)>> {
        for record in self.db.trash_by_sha256(sha, -1)? {
            if let Some(file) = self.verified_named_blob(&record.blob_filename, sha)? {
                return Ok(Some((record, file)));
            }
        }
        Ok(None)
    }

    /// 校验日志指定的文件本体，保留已校验的打开句柄供恢复复制。
    pub(super) fn verified_named_blob(&self, name: &str, sha: &str) -> DmcResult<Option<File>> {
        use std::io::Seek;
        let Some(mut file) = self.open_blob(name)? else {
            return Ok(None);
        };
        let (actual, _) = digest_stream(&mut file, io::sink())?;
        if actual != sha {
            return Ok(None);
        }
        file.rewind()?;
        Ok(Some(file))
    }

    fn open_blob(&self, name: &str) -> DmcResult<Option<File>> {
        if !valid_blob_name(name) {
            return Err(DmcError::sandbox_violation("Invalid blob name"));
        }
        match self.blob_dir().and_then(|dir| dir.open_file(name)) {
            Ok((file, _)) => Ok(Some(file)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn prepare_blobs(&self) -> DmcResult<PathBuf> {
        ensure_tree(&self.paths.data_root, &["trash/blobs"])?;
        Ok(self.paths.data_root.join(BLOB_PREFIX))
    }

    fn blob_dir(&self) -> DmcResult<MetadataDir> {
        let root = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        Rc::new(root.child("trash")?).child("blobs")
    }
}

pub(super) fn check_retirement_volume(source: u64, trash: u64) -> DmcResult<()> {
    if source != trash {
        return Err(DmcError::invalid_params(
            "The file to retire and trash/blobs must share a volume",
        ));
    }
    Ok(())
}

/// 解析日志中的单段回收区文件引用。
pub(super) fn blob_name(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(BLOB_PREFIX)
        .filter(|name| valid_blob_name(name))
}

pub(super) fn valid_blob_name(name: &str) -> bool {
    name.strip_suffix(".bin")
        .and_then(|stem| stem.split_once('_'))
        .is_some_and(|(sha, id)| {
            sha.len() == 64
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
                && id.len() == 26
                && Ulid::from_string(id).is_ok()
        })
}

fn new_record(id: &str, rel: &str, remote: bool, sha: String, size: u64) -> TrashEntryRecord {
    let ulid = Ulid::new();
    TrashEntryRecord {
        id: ulid.to_string(),
        blob_filename: format!("{sha}_{ulid}.bin"),
        sha256: sha,
        original_instance_id: id.to_owned(),
        original_rel_path: rel.to_owned(),
        size_bytes: size,
        has_remote_source: remote,
        created_at: chrono::Utc::now().timestamp(),
    }
}
