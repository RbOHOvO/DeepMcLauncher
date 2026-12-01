//! 轻快照清单、配置归档的有界读写与指纹校验。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::api_endpoint::Budget;
use super::dir_handle::BoundDir;
use super::metadata_dir::MetadataDir;
use super::snapshot_budget::{
    config_header, config_path, INSTANCE, MAX_SNAPSHOT_UNCOMPRESSED_BYTES as MAX_ARCHIVE_BYTES,
};
use crate::error::{DmcError, DmcResult};
use crate::types::InstanceConfig;

/// 快照配置归档的文件名。
pub(super) const ARCHIVE: &str = "configs.tar.zst";
const MANIFEST: &str = "manifest.json";
/// Schema used when only instance.toml is tracked.
pub(super) const METADATA_ONLY_SCHEMA: u32 = 3;
pub(super) const MAX_JSON_BYTES: u64 = 1024 * 1024;
/// 快照配置文件的单文件字节上限。
pub(super) const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// 从绑定实例根打开私有元数据目录。
pub(super) fn metadata(root: &Path) -> DmcResult<MetadataDir> {
    Rc::new(MetadataDir::open(root)?).child(".dmc")
}

/// 按快照 ID 打开绑定的归档目录。
pub(super) fn snapshot_dir(root: &Path, id: &str) -> DmcResult<MetadataDir> {
    super::validate_id(id)?;
    Rc::new(Rc::new(metadata(root)?).child("snapshots")?).child(id)
}

/// 解析归档清单并校验快照 ID 与版本。
pub(super) fn read_manifest(dir: &MetadataDir, id: &str) -> DmcResult<SnapshotManifest> {
    let bytes = dir.read_bounded(MANIFEST, MAX_JSON_BYTES)?;
    let raw: serde_json::Value = serde_json::from_slice(&bytes)?;
    let manifest: SnapshotManifest =
        if raw.get("schema_version").is_none() && raw["op_kind"] == "save_instance_config" {
            let rev = raw["base_rev"]
                .as_u64()
                .ok_or_else(|| DmcError::invalid_params("Invalid legacy revision"))?;
            let configs = read_configs(dir)?;
            let bytes = configs
                .get(INSTANCE)
                .ok_or_else(|| DmcError::invalid_params("Missing instance.toml"))?;
            if configs.len() != 1 || raw["items"][0]["old_sha256"] != fingerprint(bytes) {
                return Err(DmcError::invalid_params("Invalid legacy metadata snapshot"));
            }
            metadata_manifest(id, rev, 0, bytes)
        } else {
            serde_json::from_value(raw)?
        };
    if !(1..=METADATA_ONLY_SCHEMA).contains(&manifest.schema_version)
        || manifest.snapshot_id != id
        || (manifest.schema_version == METADATA_ONLY_SCHEMA
            && !(matches!(
                manifest.op_kind.as_str(),
                "save_instance_config" | "rollback_snapshot"
            ) && manifest.mods.is_empty()
                && manifest.packs.is_empty()
                && manifest.configs.len() == 1
                && manifest.configs[0].rel_path == INSTANCE))
    {
        return Err(DmcError::invalid_params("Invalid snapshot manifest"));
    }
    Ok(manifest)
}

/// Schema 3 captures only instance.toml, so absence of other files carries no meaning.
pub(super) fn metadata_manifest(
    id: &str,
    base_rev: u64,
    created_at: i64,
    bytes: &[u8],
) -> SnapshotManifest {
    SnapshotManifest {
        schema_version: METADATA_ONLY_SCHEMA,
        op_kind: "save_instance_config".into(),
        base_rev,
        created_at,
        snapshot_id: id.into(),
        mods: vec![],
        packs: vec![],
        configs: vec![SnapshotConfigEntry {
            rel_path: INSTANCE.into(),
            size_bytes: bytes.len() as u64,
            sha256: fingerprint(bytes),
        }],
    }
}

/// 有界压缩配置并原子发布快照。
pub(super) fn publish_snapshot(
    root: &BoundDir,
    manifest: &mut SnapshotManifest,
    paths: &[String],
) -> DmcResult<()> {
    root.verify()?;
    let snapshots = root.child(".dmc", true)?.child("snapshots", true)?;
    let temporary = format!(".{}.tmp", manifest.snapshot_id);
    let staging = snapshots.create_child(&temporary)?;
    (|| {
        staging.target(Path::new(ARCHIVE), false)?.replace(|file| {
            let zstd = zstd::Encoder::new(Budget(file, MAX_ARCHIVE_BYTES), 1)?;
            let mut tar = tar::Builder::new(Budget(zstd, MAX_ARCHIVE_BYTES));
            for rel in paths {
                let bytes = root
                    .target(Path::new(rel), false)?
                    .read_bounded(MAX_CONFIG_BYTES)?;
                let mut header = config_header(bytes.len() as u64);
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
        staging.write_file(MANIFEST, &json_bytes(manifest)?)?;
        drop(staging);
        snapshots.publish_child(&temporary, &manifest.snapshot_id)
    })()
    .inspect_err(|_| {
        let _ = snapshots.remove_dir_tree_bound(&temporary);
    })
}

/// 有界解码配置归档，校验每个条目的路径与大小。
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

/// 返回原始文件字节的小写 SHA-256。
pub(super) fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn json_bytes(value: &impl Serialize) -> DmcResult<Vec<u8>> {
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
    /// 清单格式版本。版本 1 覆盖原始范围，版本 2 覆盖全部路径，版本 3 仅跟踪 instance.toml。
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
/// 确认配置归档的条目、大小与指纹匹配清单。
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

/// 校验实例配置和 ID，并返回修订号与原始表。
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
