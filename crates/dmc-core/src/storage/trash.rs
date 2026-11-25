//! 本地 Mod 回收区管理、完整性校验、回滚租约与日志保护淘汰（INV-06）。

#[path = "trash_stage.rs"]
mod trash_stage;

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use ulid::Ulid;

use super::api_endpoint::{copy_verified, digest_stream, rename_with_retry};
use super::metadata_dir::MetadataDir;
use super::paths::{ensure_tree, is_link, sync_dir};
use super::snapshots_io::read_pending_op;
use super::workspace::BoundFile;
use super::{AppDb, FsPaths, TrashEntryRecord};
use crate::error::{DmcError, DmcResult, ErrorCode};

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
static PINNED_BLOBS: LazyLock<Mutex<BTreeMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// 回滚期间在内存中锁定所需回收块指纹的 RAII 租约，防止异步远端下载窗口被淘汰误删。
#[derive(Debug)]
pub struct TrashLease(Vec<String>);

impl Drop for TrashLease {
    fn drop(&mut self) {
        let mut pinned = PINNED_BLOBS.lock().unwrap_or_else(|e| e.into_inner());
        for sha in &self.0 {
            if let Some(count) = pinned.get_mut(sha) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    pinned.remove(sha);
                }
            }
        }
    }
}

/// 在同一数据卷保存旧 Mod 的回收区句柄。
#[derive(Clone, Debug)]
pub struct TrashStore {
    paths: FsPaths,
    db: Arc<AppDb>,
}

/// 一轮回收区淘汰的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrashEvictionReport {
    /// 已移除的回收记录数。
    pub evicted_entries: usize,
    /// 已腾出的登记容量（字节）。
    pub evicted_bytes: u64,
    /// 淘汰完成后的登记容量（字节）。
    pub remaining_bytes: u64,
}

impl TrashStore {
    /// 使用同一个数据根与应用数据库构造回收区。
    pub fn new(paths: FsPaths, db: Arc<AppDb>) -> Self {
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

    /// 为一组 SHA-256 指纹增加引用计数租约，租约存活期间 `evict` 绝不清理对应回收块。
    pub fn pin_hashes(&self, hashes: impl IntoIterator<Item = String>) -> DmcResult<TrashLease> {
        let mut pinned = PINNED_BLOBS
            .lock()
            .map_err(|_| DmcError::internal("Trash pin lock was poisoned"))?;
        let mut keys = Vec::new();
        for sha in hashes {
            *pinned.entry(sha.clone()).or_insert(0) += 1;
            keys.push(sha);
        }
        Ok(TrashLease(keys))
    }

    /// 收集全部未完成实例日志引用的回收区文件名，跳过清理墓碑与损坏日志。
    pub fn collect_protected_trash_blobs(&self) -> DmcResult<HashSet<String>> {
        let mut protected = HashSet::new();
        let entries = match fs::read_dir(self.paths.instances_dir()) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(protected),
            Err(err) => return Err(err.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".deleting-"))
            {
                continue;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            if !meta.is_dir() || is_link(&meta) {
                continue;
            }
            match read_pending_op(&path) {
                Ok(Some(journal)) => {
                    protected.extend(journal.items.into_iter().filter_map(|item| {
                        blob_name(item.old_backup_ref.as_deref()?).map(str::to_owned)
                    }));
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        instance_dir = %path.display(),
                        error = %err,
                        "Skipping malformed pending_op.json during trash eviction"
                    );
                    salvage_raw_blob_refs(&path, &mut protected);
                }
            }
        }
        Ok(protected)
    }

    /// 按远端来源及登记时间清理超龄或超额回收文件，跳过所有未完成操作与在途回滚租约。
    pub fn evict(
        &self,
        max_bytes: u64,
        max_age_secs: i64,
        now_unix: i64,
    ) -> DmcResult<TrashEvictionReport> {
        let _guard = self.lock()?;
        let protected = self.collect_protected_trash_blobs()?;
        let pinned = PINNED_BLOBS
            .lock()
            .map_err(|_| DmcError::internal("Trash pin lock was poisoned"))?
            .clone();
        let mut report = TrashEvictionReport {
            remaining_bytes: self.db.total_trash_bytes()?,
            ..Default::default()
        };
        for entry in self.db.list_eviction_candidates()? {
            if protected.contains(&entry.blob_filename)
                || pinned.contains_key(&entry.sha256)
                || (report.remaining_bytes <= max_bytes
                    && now_unix.saturating_sub(entry.created_at) <= max_age_secs)
            {
                continue;
            }
            if !valid_blob_name(&entry.blob_filename) {
                return Err(DmcError::sandbox_violation("Invalid blob name"));
            }
            match self
                .blob_dir()
                .and_then(|dir| dir.unlink(&entry.blob_filename))
            {
                Ok(()) => {}
                Err(err) if err.code == ErrorCode::NotFound => {}
                Err(err) => return Err(err),
            }
            if self.db.delete_trash_entry(&entry.id)? {
                report.evicted_entries += 1;
                report.evicted_bytes += entry.size_bytes;
                report.remaining_bytes = report.remaining_bytes.saturating_sub(entry.size_bytes);
            }
        }
        Ok(report)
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

    /// 将已刷盘的回收备份绑定为正式旧文件的同卷改名目标。
    pub(crate) fn retirement_target(
        &self,
        reference: &str,
    ) -> DmcResult<Option<super::dir_handle::BoundTarget>> {
        let Some(name) = blob_name(reference) else {
            return Ok(None);
        };
        let data = super::dir_handle::BoundDir::open(&self.paths.data_root.canonicalize()?)?;
        let target = data.target(&Path::new(BLOB_PREFIX).join(name), false)?;
        target
            .open()?
            .ok_or_else(|| DmcError::rollback_missing_files("Trash backup missing"))?;
        Ok(Some(target))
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

/// 解析日志中的单段回收区文件引用。
pub(super) fn blob_name(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(BLOB_PREFIX)
        .filter(|name| valid_blob_name(name))
}

fn valid_blob_name(name: &str) -> bool {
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

fn salvage_raw_blob_refs(instance_root: &Path, protected: &mut HashSet<String>) {
    let path = instance_root.join(".dmc/pending_op.json");
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return;
    };
    if !meta.is_file() || is_link(&meta) {
        return;
    }
    let Ok(file) = File::open(&path) else { return };
    let mut raw = Vec::new();
    if file.take(1024 * 1024).read_to_end(&mut raw).is_err() {
        return;
    }
    let text = String::from_utf8_lossy(&raw);
    for rest in text.split(BLOB_PREFIX).skip(1) {
        if let Some(candidate) = rest.get(..95).filter(|s| valid_blob_name(s)) {
            protected.insert(candidate.to_owned());
        }
    }
}
