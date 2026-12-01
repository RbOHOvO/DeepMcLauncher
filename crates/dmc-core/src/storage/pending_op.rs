//! 实例写事务的日志发布、备份预检与逐项中断恢复（INV-06）。

use std::collections::BTreeSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::api_endpoint::copy_verified;
use super::metadata_dir::MetadataDir;
use super::snapshot_budget::INSTANCE;
use super::snapshots_io::{
    fingerprint, json_bytes, metadata, read_configs, snapshot_dir, ARCHIVE, MAX_JSON_BYTES,
};
use super::trash::blob_name;
use super::workspace::{current_sha, safe_path, target};
use super::TrashStore;
use crate::error::{DmcError, DmcResult, ErrorCode};

const PENDING: &str = "pending_op.json";

/// 中断恢复所需的一个目标文件及其变更前后指纹。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingOpItem {
    /// 实例内相对路径。
    pub rel_path: String,
    /// 文件在操作前是否存在。
    pub existed_before: bool,
    /// 回收区文件引用或归档内条目引用。
    pub old_backup_ref: Option<String>,
    /// 旧文件的 SHA-256。
    pub old_sha256: Option<String>,
    /// 替换后的 SHA-256，删除目标时为空。
    pub expected_new_sha256: Option<String>,
}

/// 正式实例写操作的恢复日志。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingOpJournal {
    /// 操作前的快照 ID。
    pub pre_snapshot_id: String,
    /// 写操作类别。
    pub op_kind: String,
    /// 写操作开始时间（Unix 秒）。
    #[serde(default)]
    pub created_at: i64,
    /// 操作涉及的文件及恢复依据。
    pub items: Vec<PendingOpItem>,
}

/// 在修改目标之前原子持久化恢复日志。调用方持有实例写锁。
pub fn write_pending_op(root: &Path, journal: &PendingOpJournal) -> DmcResult<()> {
    write_pending_at(&MetadataDir::open(root)?.ensure_directory(".dmc")?, journal)
}

/// 在已绑定元数据目录独占发布未决操作日志。
pub(super) fn write_pending_at(dir: &MetadataDir, journal: &PendingOpJournal) -> DmcResult<()> {
    let bytes = json_bytes(journal)?;
    if dir.has_file(PENDING)? {
        return Err(pending_busy());
    }
    let tmp = format!(".pending-{}.tmp", Ulid::new());
    dir.replace(&tmp, &bytes)?;
    dir.publish(&tmp, PENDING).inspect_err(|_| {
        let _ = dir.unlink(&tmp);
    })
}

/// 全部目标文件刷盘后删除日志。调用方持有实例写锁。
pub fn clear_pending_op(root: &Path) -> DmcResult<()> {
    match metadata(root).and_then(|dir| dir.unlink(PENDING)) {
        Err(err) if err.code == ErrorCode::NotFound => Ok(()),
        result => result,
    }
}

/// 读取未决操作日志，缺失时返回空值。
pub(super) fn read_pending_op(root: &Path) -> DmcResult<Option<PendingOpJournal>> {
    match metadata(root).and_then(|dir| dir.read_bounded(PENDING, MAX_JSON_BYTES)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// 拒绝在未决操作日志存在时启动另一项事务。
pub(super) fn require_idle(root: &Path) -> DmcResult<()> {
    match metadata(root).and_then(|dir| dir.has_file(PENDING)) {
        Ok(true) => Err(pending_busy()),
        Err(err) if err.code != ErrorCode::NotFound => Err(err),
        _ => Ok(()),
    }
}
fn pending_busy() -> DmcError {
    DmcError::instance_busy("Instance has an unfinished operation")
}

/// 一轮中断操作的恢复结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PendingOpRecoveryOutcome {
    /// 已还原旧态并清除日志。
    Recovered {
        /// 操作前的快照 ID。
        snapshot_id: String,
        /// 已原子恢复的旧文件数。
        restored_files: usize,
        /// 已安全删除的新增文件数。
        removed_new_files: usize,
    },
    /// 保留现场等待玩家处理。
    NeedsUserConfirmation {
        /// 操作前的快照 ID。
        snapshot_id: String,
        /// 既非旧态也非预期新态的路径。
        unknown_files: Vec<String>,
        /// 缺失或指纹不符的备份对应路径。
        missing_backups: Vec<String>,
    },
    /// 实例没有未决日志。
    NoPendingOp,
}

/// 核实文件旧态和备份后逐项恢复未完成写入。
pub(super) fn recover(root: &Path, trash: &TrashStore) -> DmcResult<PendingOpRecoveryOutcome> {
    use PendingOpRecoveryOutcome::*;
    let Some(journal) = read_pending_op(root)? else {
        return Ok(NoPendingOp);
    };
    let snapshot_id = journal.pre_snapshot_id;
    let configs = std::cell::LazyCell::new(|| {
        snapshot_dir(root, &snapshot_id)
            .and_then(|dir| read_configs(&dir))
            .unwrap_or_default()
    });
    let mut seen = BTreeSet::new();
    let (mut unknown_files, mut missing_backups, mut changes) = (vec![], vec![], vec![]);
    for item in &journal.items {
        let rel = &item.rel_path;
        let path = safe_path(root, rel)?;
        if !seen.insert(path.to_string_lossy().to_lowercase()) {
            return Err(DmcError::invalid_params("Duplicate recovery target"));
        }
        let old = present(&item.old_sha256);
        let reference = item.old_backup_ref.as_deref().unwrap_or_default();
        let backup = blob_name(reference);
        let config = if reference.strip_prefix("configs.tar.zst::") == Some(rel.as_str())
            || (reference == ARCHIVE && rel == INSTANCE)
        {
            configs.get(rel)
        } else {
            None
        };
        let valid = match (item.existed_before, old, config, backup) {
            (true, Some(sha), Some(bytes), _) => fingerprint(bytes) == sha,
            (true, Some(sha), _, Some(name)) => trash.verified_named_blob(name, sha)?.is_some(),
            (false, None, _, _) if reference.is_empty() => true,
            _ => false,
        };
        if !valid {
            missing_backups.push(rel.clone());
        }
        let current = current_sha(root, rel)?;
        if current.as_deref() == old && item.existed_before == old.is_some() {
            continue;
        }
        if current.as_deref() == present(&item.expected_new_sha256) {
            changes.push((item, config, backup));
        } else {
            unknown_files.push(rel.clone());
        }
    }
    if !unknown_files.is_empty() || !missing_backups.is_empty() {
        return Ok(NeedsUserConfirmation {
            snapshot_id,
            unknown_files,
            missing_backups,
        });
    }
    let (mut restored_files, mut removed_new_files) = (0, 0);
    for (item, config, blob) in changes {
        if current_sha(root, &item.rel_path)?.as_deref() != present(&item.expected_new_sha256) {
            return Err(DmcError::instance_busy("File changed during recovery"));
        }
        let file = target(root, &item.rel_path, item.existed_before)?;
        if let Some(sha) = present(&item.old_sha256) {
            if let Some(bytes) = config {
                file.replace(bytes)?;
            } else {
                let mut source = trash
                    .verified_named_blob(blob.expect("verified blob"), sha)?
                    .ok_or_else(|| DmcError::rollback_missing_files("Trash backup changed"))?;
                copy_verified(&file, &mut source, sha)?;
            }
            restored_files += 1;
        } else {
            file.unlink()?;
            removed_new_files += 1;
        }
    }
    clear_pending_op(root)?;
    Ok(Recovered {
        snapshot_id,
        restored_files,
        removed_new_files,
    })
}

fn present(hash: &Option<String>) -> Option<&str> {
    hash.as_deref().filter(|sha| !sha.is_empty())
}
