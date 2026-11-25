//! 实例元数据快照、流式有界备份解压、`pending_op.json` 与 `.deleting-*` 墓碑日志（Instance journal & tombstone helpers）。

use std::fs;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::super::locks::validate_id;
use super::super::metadata_dir::MetadataDir;
use super::super::paths::{is_link, remove_dir_all_resilient, sync_dir};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::InstanceConfig;

pub(super) const CONFIG: &str = "instance.toml";
pub(super) const PENDING: &str = "pending_op.json";
pub(super) const ARCHIVE: &str = "configs.tar.zst";
pub(super) const KIND: &str = "save_instance_config";

/// Maximum accepted byte size for a single `instance.toml` (4 MiB).
pub const MAX_INSTANCE_TOML_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum accepted compressed byte size for a metadata snapshot archive (16 MiB).
pub const MAX_SNAPSHOT_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum accepted total decompressed byte stream for a metadata snapshot archive (16 MiB).
pub const MAX_SNAPSHOT_UNCOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_JOURNAL_JSON_BYTES: u64 = 1024 * 1024;
const MAX_DELETION_MARKER_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
struct SchemaVersionProbe {
    schema_version: Option<u32>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Journal {
    pub(super) pre_snapshot_id: String,
    pub(super) op_kind: String,
    pub(super) items: Vec<JournalItem>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct JournalItem {
    pub(super) rel_path: String,
    pub(super) existed_before: bool,
    pub(super) old_backup_ref: String,
    pub(super) old_sha256: String,
    pub(super) expected_new_sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PendingInstanceDeletion {
    pub(super) tomb_dir: String,
    pub(super) original_id: String,
    pub(super) created_at: String,
}

pub(super) fn decode(bytes: &[u8], id: &str) -> DmcResult<InstanceConfig> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DmcError::invalid_params("Non-UTF8 instance.toml"))?;
    if let Some(ver) = toml::from_str::<SchemaVersionProbe>(text)
        .ok()
        .and_then(|probe| probe.schema_version)
        .filter(|&ver| ver == 0 || ver > InstanceConfig::CURRENT_SCHEMA_VERSION)
    {
        return Err(DmcError::invalid_params(format!(
            "Unsupported instance.toml schema_version {ver} (supported: 1..={})",
            InstanceConfig::CURRENT_SCHEMA_VERSION,
        )));
    }
    let config: InstanceConfig =
        toml::from_str(text).map_err(|_| DmcError::invalid_params("Invalid instance.toml"))?;
    config.validate()?;
    if config.id != id {
        return Err(DmcError::invalid_params(
            "Instance id differs from its directory name",
        ));
    }
    Ok(config)
}

pub(super) fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn optional_read_journal(dir: &MetadataDir, name: &str) -> DmcResult<Option<Vec<u8>>> {
    match dir.read_bounded(name, MAX_JOURNAL_JSON_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn require_idle(meta: &MetadataDir) -> DmcResult<()> {
    if meta.has_file(PENDING)? {
        return Err(DmcError::instance_busy(
            "Instance has an unfinished operation",
        ));
    }
    Ok(())
}

pub(super) fn snapshot(
    meta: &Rc<MetadataDir>,
    rev: u64,
    old: &[u8],
    new: &[u8],
) -> DmcResult<Journal> {
    let snaps = meta.ensure_child("snapshots")?;
    let id = Uuid::new_v4().to_string();
    snaps.mkdir(&id)?;
    let snap = snaps.child(&id)?;
    let encoder = zstd::Encoder::new(Vec::new(), 1)?;
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_size(old.len() as u64);
    tar.append_data(&mut header, CONFIG, old)?;
    snap.replace(ARCHIVE, &tar.into_inner()?.finish()?)?;
    let item = JournalItem {
        rel_path: CONFIG.to_owned(),
        existed_before: true,
        old_backup_ref: ARCHIVE.to_owned(),
        old_sha256: fingerprint(old),
        expected_new_sha256: fingerprint(new),
    };
    snap.replace(
        "manifest.json",
        &serde_json::to_vec(&serde_json::json!({
            "op_kind": KIND, "base_rev": rev, "items": [&item]
        }))?,
    )?;
    Ok(Journal {
        pre_snapshot_id: id,
        op_kind: KIND.to_owned(),
        items: vec![item],
    })
}

/// Streams `configs.tar.zst` directly from a verified file descriptor under strict byte budgets
/// (<= 16 MiB compressed, <= 16 MiB total decompressed, <= 4 MiB `instance.toml`).
pub(super) fn read_backup(snap: &MetadataDir) -> DmcResult<Vec<u8>> {
    let (file, compressed_len) = snap
        .open_file(ARCHIVE)
        .map_err(|_| DmcError::rollback_missing_files("Instance metadata backup unavailable"))?;
    if compressed_len > MAX_SNAPSHOT_ARCHIVE_BYTES {
        return Err(DmcError::rollback_missing_files(
            "Snapshot archive exceeds 16 MiB compressed size budget",
        ));
    }

    let bounded_compressed = BufReader::new(file.take(MAX_SNAPSHOT_ARCHIVE_BYTES + 1));
    let decoder = zstd::Decoder::new(bounded_compressed)
        .map_err(|_| DmcError::rollback_missing_files("Invalid zstd metadata backup"))?;
    let mut archive = tar::Archive::new(decoder.take(MAX_SNAPSHOT_UNCOMPRESSED_BYTES + 1));
    let mut entries = archive
        .entries()
        .map_err(|_| DmcError::rollback_missing_files("Corrupt tar metadata backup"))?;
    let mut entry = entries
        .next()
        .transpose()
        .map_err(|_| DmcError::rollback_missing_files("Corrupt tar entry in metadata backup"))?
        .ok_or_else(|| DmcError::rollback_missing_files("Empty backup"))?;

    let entry_path_ok = entry
        .path()
        .map(|p| p.as_ref() == Path::new(CONFIG))
        .unwrap_or(false);
    let entry_size = entry
        .header()
        .size()
        .map_err(|_| DmcError::rollback_missing_files("Invalid backup entry size"))?;
    if !entry.header().entry_type().is_file() || !entry_path_ok {
        return Err(DmcError::rollback_missing_files(
            "Unexpected metadata backup",
        ));
    }
    if entry_size > MAX_INSTANCE_TOML_BYTES {
        return Err(DmcError::rollback_missing_files(
            "Snapshot instance.toml exceeds 4 MiB entry size budget",
        ));
    }

    let mut old = Vec::with_capacity(usize::try_from(entry_size).unwrap_or(0));
    (&mut entry)
        .take(MAX_INSTANCE_TOML_BYTES + 1)
        .read_to_end(&mut old)
        .map_err(|_| DmcError::rollback_missing_files("Failed reading metadata backup stream"))?;
    if old.len() as u64 > MAX_INSTANCE_TOML_BYTES {
        return Err(DmcError::rollback_missing_files(
            "Snapshot instance.toml grew past 4 MiB entry size budget",
        ));
    }
    Ok(old)
}

pub(super) fn tombstone_names(id: Uuid) -> (String, String) {
    let dir_name = format!(".deleting-{id}");
    let marker_name = format!("{dir_name}.json");
    (dir_name, marker_name)
}

fn valid_tombstone_dir_name(name: &str) -> bool {
    name.strip_prefix(".deleting-")
        .and_then(|rest| Uuid::parse_str(rest).ok())
        .is_some()
}

pub(super) fn cleanup_single_tombstone(
    instances_dir: &Path,
    base: &MetadataDir,
    original_id: &str,
    tomb_dir: &str,
    marker_name: &str,
) -> DmcResult<()> {
    let tomb_path = instances_dir.join(tomb_dir);
    if let Err(err) = remove_dir_all_resilient(&tomb_path) {
        return Err(DmcError::internal(format!(
            "Failed to finish removing deleted instance '{original_id}' (residual directory '{tomb_dir}'): {err}"
        )));
    }
    match base.unlink(marker_name) {
        Ok(()) => {}
        Err(err) if err.code == ErrorCode::NotFound => {}
        Err(err) => return Err(err),
    }
    sync_dir(instances_dir)
}

pub(super) fn sweep_pending_deletions(
    instances_dir: &Path,
    base: &MetadataDir,
) -> DmcResult<usize> {
    let mut cleaned = 0_usize;
    for entry in fs::read_dir(instances_dir)? {
        let entry = entry?;
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        if !valid_tombstone_dir_name(stem) || !file_type.is_file() {
            continue;
        }

        let marker_bytes = match base.read_bounded(&name, MAX_DELETION_MARKER_BYTES) {
            Ok(bytes) => bytes,
            Err(e) if e.code == ErrorCode::NotFound => continue,
            Err(e) => return Err(e),
        };
        let record: PendingInstanceDeletion = serde_json::from_slice(&marker_bytes)
            .map_err(|_| DmcError::invalid_params(format!("Corrupt deletion marker '{name}'")))?;
        if record.tomb_dir != stem || validate_id(&record.original_id).is_err() {
            return Err(DmcError::invalid_params(format!(
                "Mismatched deletion marker '{name}'"
            )));
        }

        let tomb_path = instances_dir.join(&record.tomb_dir);
        match fs::symlink_metadata(&tomb_path) {
            Ok(meta) => {
                if is_link(&meta) || !meta.is_dir() {
                    return Err(DmcError::sandbox_violation(format!(
                        "Refusing to clean tampered deletion target '{}'",
                        record.tomb_dir
                    )));
                }
                cleanup_single_tombstone(
                    instances_dir,
                    base,
                    &record.original_id,
                    &record.tomb_dir,
                    &name,
                )?;
                cleaned += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let _ = base.unlink(&name);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(cleaned)
}
