//! 本地模组清单和实例写事务，统一保留前置快照及中断恢复依据。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    bind_mutation_root, checked_path, existing_sha, is_link, Change, Mutation, Replacement,
};
use crate::error::{DmcError, DmcResult};
use crate::storage::{sha256_file_sync, AppDb, SnapshotManager, TrashStore};

#[path = "mods_cache.rs"]
mod cache;

#[path = "mods_digest.rs"]
mod digest;
/// 流式计算暂存文件的指纹。
pub(crate) use digest::hash_mod_stream;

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
    apply_batch_mod_updates_zero_ai, apply_batch_mod_updates_zero_ai_with_call_id,
    compute_batch_update_plan, BatchUpdatePlan, ModUpdateItem,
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
    /// 从 JAR 描述文件提取的模组 ID（含已禁用模组）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_id: Option<String>,
    /// 面向界面展示的模组名称（可叠加中文词典双语译名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// 模组声明版本号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 模组简介（单行清洗后的摘要）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 模组作者列表（最多前 3 位）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    /// 从 JAR 内嵌图片提取的 Base64 Data URL（`image/png` 等，上限 1 MiB）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_data_url: Option<String>,
    /// 从远端市场（Modrinth / CurseForge）反查并缓存的公开图标地址（仅当 JAR 无内嵌图标时补全）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// 关联的 MC 百科页面链接（命中本地中文词典时自动附带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcmod_url: Option<String>,
    /// 关联的 Modrinth 项目链接（命中本地中文词典时自动附带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth_url: Option<String>,
}

/// 一次实例文件事务的修订号及前置快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModMutationResult {
    /// 成功提交后的修订号。
    pub mutation_rev: u64,
    /// Non-fatal maintenance warnings after a successful commit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 前置快照 ID，无变更时为空。
    pub pre_snapshot_id: Option<String>,
    /// 发生变更的玩家文件路径。
    pub changed_paths: Vec<String>,
    /// 实例写锁内核验的变更前指纹，空值表示原文件不存在。
    #[serde(default)]
    pub before_fingerprints: BTreeMap<String, Option<String>>,
    /// 实例写锁内核验的提交后指纹，空值表示文件已移除。
    #[serde(default)]
    pub after_fingerprints: BTreeMap<String, Option<String>>,
}

/// 按文件名列出启用与禁用的普通 JAR，跳过链接及非模组文件。
pub fn list_installed_mods(instance_root: &Path) -> DmcResult<Vec<InstalledModEntry>> {
    list_installed_mods_with_cache(instance_root, cache::global_mod_file_cache())
}

fn list_installed_mods_with_cache(
    instance_root: &Path,
    file_cache: &cache::ModFileCache,
) -> DmcResult<Vec<InstalledModEntry>> {
    let mut entries = read_installed_mods_inner(instance_root, None, Some(file_cache))?;
    entries.sort_unstable_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(entries)
}

fn read_installed_mods(
    instance_root: &Path,
    selected: Option<&HashSet<&str>>,
) -> DmcResult<Vec<InstalledModEntry>> {
    // 锁内按需复核选中目标时绕过元信息缓存，强制基于当前磁盘字节重算校验指纹。
    let file_cache = selected.is_none().then(cache::global_mod_file_cache);
    read_installed_mods_inner(instance_root, selected, file_cache)
}

fn read_installed_mods_inner(
    instance_root: &Path,
    selected: Option<&HashSet<&str>>,
    file_cache: Option<&cache::ModFileCache>,
) -> DmcResult<Vec<InstalledModEntry>> {
    if selected.is_some_and(HashSet::is_empty) {
        return Ok(Vec::new());
    }
    let directory = checked_path(instance_root, "mods")?;
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let bound = crate::storage::dir_handle::BoundDir::open(&instance_root.canonicalize()?)?;
    let bound_mods = match bound.child("mods", false) {
        Ok(dir) => dir,
        Err(err) if err.code == crate::ErrorCode::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let canon_mods_dir = bound_mods.path().to_path_buf();
    let mut entries = Vec::new();
    let mut misses: Vec<(String, String)> = Vec::new();
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if selected.is_some_and(|names| !names.contains(file_name.as_str())) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_file() || is_link(&meta) {
            continue;
        }
        let Ok(rel) = mod_rel(&file_name) else {
            continue;
        };
        // 保留跨平台的沙盒名称检查，再从绑定目录打开普通文件或复用未变更单文件缓存。
        checked_path(instance_root, &rel)?;
        if let Some(hit) =
            cache::try_get_cached_entry(file_cache, &canon_mods_dir, &file_name, &rel, &meta)
        {
            entries.push(hit);
            continue;
        }
        misses.push((file_name, rel));
    }
    if !misses.is_empty() {
        let computed = cache::scan_missing_mods(&misses, |(file_name, rel)| {
            let (file, _) = bound_mods
                .target(Path::new(file_name), false)?
                .open()?
                .ok_or_else(|| DmcError::not_found("Mod file does not exist"))?;
            digest::compute_and_cache_entry(
                file,
                file_name.clone(),
                rel.clone(),
                &canon_mods_dir,
                file_cache,
            )
        })?;
        entries.extend(computed);
    }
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
