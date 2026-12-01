//! 回收区淘汰策略、在途回滚租约与未决操作日志的备份保护。

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use super::{blob_name, valid_blob_name, TrashStore, BLOB_PREFIX};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::paths::is_link;
use crate::storage::pending_op::read_pending_op;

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
