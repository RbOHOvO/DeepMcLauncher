//! 快照归档的有界流式 I/O、实例文件句柄绑定与逐项恢复日志。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::api_endpoint::{copy_verified, Budget};
use super::metadata_dir::MetadataDir;
use super::trash::blob_name;
use super::workspace::{current_sha, safe_path, target, BoundFile};
use super::TrashStore;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::InstanceConfig;

const INSTANCE: &str = "instance.toml";
pub(super) const ARCHIVE: &str = "configs.tar.zst";
const MANIFEST: &str = "manifest.json";
const PENDING: &str = "pending_op.json";
const MAX_JSON_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;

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
    let dir = Rc::new(MetadataDir::open(root)?).ensure_child(".dmc")?;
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

pub(super) fn read_pending_op(root: &Path) -> DmcResult<Option<PendingOpJournal>> {
    match metadata(root).and_then(|dir| dir.read_bounded(PENDING, MAX_JSON_BYTES)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
pub(super) fn metadata(root: &Path) -> DmcResult<MetadataDir> {
    Rc::new(MetadataDir::open(root)?).child(".dmc")
}

pub(super) fn snapshot_dir(root: &Path, id: &str) -> DmcResult<MetadataDir> {
    super::validate_id(id)?;
    Rc::new(Rc::new(metadata(root)?).child("snapshots")?).child(id)
}

pub(super) fn read_manifest(dir: &MetadataDir, id: &str) -> DmcResult<SnapshotManifest> {
    let manifest: SnapshotManifest =
        serde_json::from_slice(&dir.read_bounded(MANIFEST, MAX_JSON_BYTES)?)?;
    if manifest.schema_version != 1 || manifest.snapshot_id != id {
        return Err(DmcError::invalid_params("Invalid snapshot manifest"));
    }
    Ok(manifest)
}

pub(super) fn publish_snapshot(
    root: &Path,
    manifest: &mut SnapshotManifest,
    paths: &[String],
) -> DmcResult<()> {
    let meta = Rc::new(MetadataDir::open(root)?).ensure_child(".dmc")?;
    let snapshots = meta.ensure_child("snapshots")?;
    let temporary = format!(".{}.tmp", manifest.snapshot_id);
    snapshots.mkdir(&temporary)?;
    let staging = root.join(".dmc/snapshots").join(&temporary);
    (|| {
        let dir = Rc::new(snapshots.child(&temporary)?);
        BoundFile::new(dir.clone(), staging.join(ARCHIVE))?.replace_stream(|file| {
            let zstd = zstd::Encoder::new(Budget(file, MAX_ARCHIVE_BYTES), 1)?;
            let mut tar = tar::Builder::new(Budget(zstd, MAX_ARCHIVE_BYTES));
            for rel in paths {
                let bytes = target(root, rel, false)?.read(MAX_CONFIG_BYTES)?;
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o600);
                tar.append_data(&mut header, rel, bytes.as_slice())?;
                manifest.configs.push(SnapshotConfigEntry {
                    rel_path: rel.clone(),
                    sha256: fingerprint(&bytes),
                    size_bytes: bytes.len() as u64,
                });
            }
            tar.into_inner()?.0.finish()?;
            Ok(())
        })?;
        dir.replace(MANIFEST, &json_bytes(manifest)?)?;
        drop(dir);
        snapshots.publish(&temporary, &manifest.snapshot_id)
    })()
    .inspect_err(|_| {
        let _ = super::paths::remove_dir_all_resilient(&staging);
    })
}

pub(super) fn read_configs(dir: &MetadataDir) -> DmcResult<BTreeMap<String, Vec<u8>>> {
    let (file, size) = dir.open_file(ARCHIVE)?;
    if size > MAX_ARCHIVE_BYTES {
        return Err(archive_limit());
    }
    let mut decoder = zstd::Decoder::new(file.take(MAX_ARCHIVE_BYTES + 1))?;
    decoder.window_log_max(24)?;
    let mut decoded = decoder.take(MAX_ARCHIVE_BYTES + 1);
    let mut configs = BTreeMap::new();
    let mut tar = tar::Archive::new(&mut decoded);
    for item in tar.entries()? {
        let mut item = item?;
        let invalid = || DmcError::invalid_params("Invalid config archive entry");
        let rel = String::from_utf8(item.path_bytes().into_owned()).map_err(|_| invalid())?;
        let size = item.size();
        if !item.header().entry_type().is_file() || !config_path(&rel) || size > MAX_CONFIG_BYTES {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(size as usize);
        item.read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size || configs.insert(rel, bytes).is_some() {
            return Err(invalid());
        }
    }
    io::copy(tar.into_inner(), &mut io::sink())?;
    (decoded.limit() != 0)
        .then_some(configs)
        .ok_or_else(archive_limit)
}

fn config_path(rel: &str) -> bool {
    matches!(rel, "instance.toml" | "options.txt" | ".dmc/PROJECT.md")
        || rel.split_once('/').is_some_and(|(dir, rest)| {
            matches!(dir, "config" | "defaultconfigs" | "kubejs")
                && !rest.is_empty()
                && rest
                    .split('/')
                    .all(|name| !matches!(name, "" | "." | "..") && !name.contains('\\'))
        })
}

pub(super) fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn json_bytes(value: &impl Serialize) -> DmcResult<Vec<u8>> {
    let bytes = serde_json::to_vec(value)?;
    (bytes.len() as u64 <= MAX_JSON_BYTES)
        .then_some(bytes)
        .ok_or_else(|| DmcError::invalid_params("Snapshot metadata exceeds size limit"))
}
fn archive_limit() -> DmcError {
    DmcError::invalid_params("Snapshot archive exceeds the 16 MiB limit")
}

/// 快照中的一个 Mod 文件及其恢复来源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotModEntry {
    /// 实例内相对路径。
    pub rel_path: String,
    /// Mod 文件的 SHA-256。
    pub sha256: String,
    /// Mod 文件大小（字节）。
    pub size_bytes: u64,
    /// 是否已知可从远端获取。
    pub has_remote_source: bool,
    /// 可用于恢复的公开下载地址。
    pub remote_url: Option<String>,
}

/// 快照归档中的一个配置文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotConfigEntry {
    /// 实例内相对路径。
    pub rel_path: String,
    /// 配置文件的 SHA-256。
    pub sha256: String,
    /// 配置文件大小（字节）。
    pub size_bytes: u64,
}

/// 轻快照的版本、修订号和文件清单。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotManifest {
    /// 清单格式版本。
    pub schema_version: u32,
    /// 快照 ID。
    pub snapshot_id: String,
    /// 快照时间（Unix 秒）。
    pub created_at: i64,
    /// 拍摄时的实例修订号。
    pub base_rev: u64,
    /// 触发快照的操作类别。
    pub op_kind: String,
    /// Mod 指纹及恢复来源。
    pub mods: Vec<SnapshotModEntry>,
    /// 配置归档的条目及指纹。
    pub configs: Vec<SnapshotConfigEntry>,
    /// 数据包、资源包与光影包的指纹清单（经回收区恢复，向后兼容旧清单）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<SnapshotModEntry>,
}

pub(super) fn validate_configs(
    manifest: &SnapshotManifest,
    configs: &BTreeMap<String, Vec<u8>>,
) -> DmcResult<()> {
    let mut paths = BTreeSet::new();
    if !configs.contains_key(INSTANCE)
        || configs.len() != manifest.configs.len()
        || !manifest.configs.iter().all(|entry| {
            paths.insert(&entry.rel_path)
                && configs.get(&entry.rel_path).is_some_and(|data| {
                    data.len() as u64 == entry.size_bytes && fingerprint(data) == entry.sha256
                })
        })
    {
        return Err(DmcError::rollback_missing_files("Invalid snapshot configs"));
    }
    Ok(())
}

pub(super) fn recover(root: &Path, trash: &TrashStore) -> DmcResult<PendingOpRecoveryOutcome> {
    use PendingOpRecoveryOutcome::*;
    let Some(journal) = read_pending_op(root)? else {
        return Ok(NoPendingOp);
    };
    let snapshot_id = journal.pre_snapshot_id;
    let configs = snapshot_dir(root, &snapshot_id)
        .and_then(|dir| read_configs(&dir))
        .unwrap_or_default();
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
pub(super) fn instance_config(bytes: &[u8], id: &str) -> DmcResult<(u64, toml::Table)> {
    let invalid = || DmcError::invalid_params("Invalid instance TOML");
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let table: toml::Table = toml::from_str(text).map_err(|_| invalid())?;
    let config: InstanceConfig = toml::from_str(text).map_err(|_| invalid())?;
    config.validate()?;
    if config.id != id {
        return Err(DmcError::invalid_params("Instance id mismatch"));
    }
    Ok((config.mutation_rev, table))
}

pub(super) fn require_idle(root: &Path) -> DmcResult<()> {
    match metadata(root).and_then(|dir| dir.has_file(PENDING)) {
        Ok(false) => Ok(()),
        Err(err) if err.code == ErrorCode::NotFound => Ok(()),
        Ok(true) => Err(pending_busy()),
        Err(err) => Err(err),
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
