//! 本地模组清单和实例写事务，统一保留前置快照及中断恢复依据。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use super::{
    bind_mutation_root, checked_path, existing_sha, is_link, Change, Mutation, Replacement,
};
use crate::error::{DmcError, DmcResult};
use crate::storage::{sha256_file_sync, AppDb, SnapshotManager, TrashStore};

#[path = "mods_apply.rs"]
mod apply;
/// 批量下载与锁内应用。
pub(super) use apply::apply_staged;
/// 批量应用使用的实例环境与服务。
pub use apply::ModApplyTarget;

#[path = "mods_batch.rs"]
mod batch;

/// 模组确定性补前置与更新入口。
pub use super::{mods_resolver::*, search::plan_batch_mod_updates_zero_ai};
/// 批量更新计划、条目和执行入口。
pub use batch::{
    apply_batch_mod_updates_zero_ai, compute_batch_update_plan, BatchUpdatePlan, ModUpdateItem,
};

/// 模组文件状态及用于远端识别和本地恢复的流式指纹。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstalledModEntry {
    /// 模组文件名，禁用文件保留后缀。
    pub file_name: String,
    /// 实例内的相对路径。
    pub rel_path: String,
    /// 文件是否参与正常加载。
    pub enabled: bool,
    /// 文件大小（字节）。
    pub size_bytes: u64,
    /// 文件的 SHA-256。
    pub sha256: String,
    /// 文件的 SHA-1。
    pub sha1: String,
    /// 文件的 SHA-512。
    pub sha512: String,
    /// 修改时间（Unix 秒），系统未提供时为空。
    pub modified_at: Option<i64>,
}

/// 一次实例文件事务的修订号及前置快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModMutationResult {
    /// 成功提交后的修订号。
    pub mutation_rev: u64,
    /// 前置快照 ID，无变更时为空。
    pub pre_snapshot_id: Option<String>,
    /// 发生变更的玩家文件路径。
    pub changed_paths: Vec<String>,
    /// 实例写锁内核验的变更前指纹，空值表示原文件不存在。
    #[serde(default)]
    pub before_fingerprints: BTreeMap<String, Option<String>>,
}

/// 按文件名列出启用与禁用的普通 JAR，跳过链接及非模组文件。
pub fn list_installed_mods(instance_root: &Path) -> DmcResult<Vec<InstalledModEntry>> {
    let directory = checked_path(instance_root, "mods")?;
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_file() || is_link(&meta) || mod_rel(&file_name).is_err() {
            continue;
        }
        let rel_path = mod_rel(&file_name)?;
        let mut file = File::open(checked_path(instance_root, &rel_path)?)?;
        let (mut sha1, mut sha256, mut sha512) = (Sha1::new(), Sha256::new(), Sha512::new());
        let mut buf = [0; crate::storage::HASH_BUFFER_BYTES];
        let mut size_bytes = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            size_bytes += n as u64;
            sha1.update(&buf[..n]);
            sha256.update(&buf[..n]);
            sha512.update(&buf[..n]);
        }
        entries.push(InstalledModEntry {
            enabled: !file_name.to_ascii_lowercase().ends_with(".disabled"),
            file_name,
            rel_path,
            size_bytes,
            sha1: hex::encode(sha1.finalize()),
            sha256: hex::encode(sha256.finalize()),
            sha512: hex::encode(sha512.finalize()),
            modified_at: meta
                .modified()
                .ok()
                .map(chrono::DateTime::<chrono::Utc>::from)
                .map(|t| t.timestamp()),
        });
    }
    entries.sort_unstable_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(entries)
}

/// 在调用方持实例锁时原子切换一个模组的启用状态。
pub fn toggle_mod_file(
    root: &Path,
    id: &str,
    file_name: &str,
    enable: bool,
    snapshots: &SnapshotManager,
    trash: &TrashStore,
    db: &AppDb,
) -> DmcResult<ModMutationResult> {
    let context = Mutation {
        root,
        id,
        snapshots,
        trash,
        db,
    };
    let source = mod_rel(file_name)?;
    let enabled = !file_name.to_ascii_lowercase().ends_with(".disabled");
    let sha = required_sha(root, &source)?;
    if enabled == enable {
        return context.commit("toggle_mod", Vec::new());
    }
    let new_name = if enable {
        file_name[..file_name.len() - ".disabled".len()].to_owned()
    } else {
        format!("{file_name}.disabled")
    };
    let dest = mod_rel(&new_name)?;
    context.commit(
        "toggle_mod",
        vec![
            Change {
                rel: source.clone(),
                old: Some(sha.clone()),
                new: None,
                remote: None,
            },
            Change {
                rel: dest,
                old: None,
                new: Some(Replacement::Rename(source, sha)),
                remote: None,
            },
        ],
    )
}

/// 在调用方持实例锁时移除一个模组并将旧文件保存在同卷回收区。
pub fn remove_mod_to_trash(
    root: &Path,
    id: &str,
    file_name: &str,
    has_remote_source: bool,
    snapshots: &SnapshotManager,
    trash: &TrashStore,
    db: &AppDb,
) -> DmcResult<ModMutationResult> {
    let rel = mod_rel(file_name)?;
    let old = Some(required_sha(root, &rel)?);
    Mutation {
        root,
        id,
        snapshots,
        trash,
        db,
    }
    .commit(
        "remove_mod",
        vec![Change {
            rel,
            old,
            new: None,
            remote: has_remote_source.then_some(None),
        }],
    )
}

/// 在调用方持实例锁时安装由 SHA-256 核验的文件，覆盖前保护旧文件。
#[allow(clippy::too_many_arguments)]
pub fn install_verified_mod_file(
    root: &Path,
    id: &str,
    target_file_name: &str,
    source_temp_file: &Path,
    expected_sha256: &str,
    remote_url: Option<&str>,
    snapshots: &SnapshotManager,
    trash: &TrashStore,
    db: &AppDb,
) -> DmcResult<ModMutationResult> {
    let bound = bind_mutation_root(root)?;
    install_verified_mod_file_bound(
        &bound,
        id,
        None,
        target_file_name,
        source_temp_file,
        expected_sha256,
        remote_url,
        snapshots,
        trash,
        db,
    )
}

/// 使用锁内已绑定的目标目录及配置指纹安装模组。
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_verified_mod_file_bound(
    bound: &crate::storage::dir_handle::BoundDir,
    id: &str,
    expected_instance_fingerprint: Option<&str>,
    target_file_name: &str,
    source_temp_file: &Path,
    expected_sha256: &str,
    remote_url: Option<&str>,
    snapshots: &SnapshotManager,
    trash: &TrashStore,
    db: &AppDb,
) -> DmcResult<ModMutationResult> {
    let rel = mod_rel(target_file_name)?;
    bound.verify()?;
    if !sha256_file_sync(source_temp_file)?.eq_ignore_ascii_case(expected_sha256) {
        return Err(DmcError::hash_mismatch("Staged Mod SHA-256 mismatch"));
    }
    let old = match bound.target(Path::new(&rel), false) {
        Ok(target) => target.sha()?,
        Err(err) if err.code == crate::ErrorCode::NotFound => None,
        Err(err) => return Err(err),
    };
    let sha = expected_sha256.to_ascii_lowercase();
    if let Some(url) = remote_url.filter(|url| super::search::public_mod_url(url)) {
        db.set_with_ttl(&format!("mod_source:{sha}"), url, None)?;
    }
    Mutation {
        root: bound.path(),
        id,
        snapshots,
        trash,
        db,
    }
    .commit_bound(
        bound,
        expected_instance_fingerprint,
        "install_mod",
        vec![Change {
            rel,
            old,
            new: Some(Replacement::File(source_temp_file.to_owned(), sha)),
            remote: None,
        }],
        BTreeMap::new(),
    )
}

/// 验证模组文件名并取得实例内相对路径。
pub(crate) fn mod_rel(name: &str) -> DmcResult<String> {
    let lower = name.to_ascii_lowercase();
    if name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || !(lower.ends_with(".jar") || lower.ends_with(".jar.disabled"))
        || matches!(lower.as_str(), ".jar" | ".jar.disabled")
    {
        return Err(DmcError::invalid_params(
            "Expected a single Mod JAR file name",
        ));
    }
    Ok(format!("mods/{name}"))
}

fn required_sha(root: &Path, rel: &str) -> DmcResult<String> {
    existing_sha(root, rel)?.ok_or_else(|| DmcError::not_found("Mod file does not exist"))
}

#[cfg(test)]
#[path = "mods_tests.rs"]
mod tests;
