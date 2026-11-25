//! 本地模组清单和实例写事务，统一保留前置快照及中断恢复依据。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use super::inspector::InspectInstanceRequest;
use super::search::{
    check_cancel,
    modrinth::{download_items, file_hash as hash},
    ModrinthFile, ModrinthVersion,
};
use super::{
    checked_path, copy_synced, existing_sha, is_link, Change, Mutation, Replacement, Stage,
};
use crate::error::{DmcError, DmcResult};
use crate::net::MultiSourceDownloader;
use crate::storage::{
    compute_toml_fingerprint, sha256_file_sync, AppDb, InstanceLockManager, SnapshotManager,
    TrashStore,
};
use crate::types::InstanceConfig;

pub use super::{mods_resolver::*, search::plan_batch_mod_updates_zero_ai};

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
    let rel = mod_rel(target_file_name)?;
    let context = Mutation {
        root,
        id,
        snapshots,
        trash,
        db,
    };
    context.check()?;
    let stage = Stage::new(root)?;
    let prepared = stage.0.join("verified");
    copy_synced(source_temp_file, &prepared)?;
    if !sha256_file_sync(&prepared)?.eq_ignore_ascii_case(expected_sha256) {
        return Err(DmcError::hash_mismatch("Staged Mod SHA-256 mismatch"));
    }
    let old = existing_sha(root, &rel)?;
    let sha = expected_sha256.to_ascii_lowercase();
    if let Some(url) = remote_url.filter(|url| super::search::public_mod_url(url)) {
        db.set_with_ttl(&format!("mod_source:{sha}"), url, None)?;
    }
    context.commit(
        "install_mod",
        vec![Change {
            rel,
            old,
            new: Some(Replacement::File(prepared, sha)),
            remote: None,
        }],
    )
}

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

type StagedFiles = [(PathBuf, String)];

pub(super) async fn apply_staged(
    target: ModApplyTarget,
    files: Vec<ModrinthFile>,
    kind: &'static str,
    remote_hints: std::collections::BTreeMap<String, Option<String>>,
    cancel: CancellationToken,
    changes: impl FnOnce(&ModApplyTarget, &StagedFiles) -> DmcResult<Vec<Change>> + Send + 'static,
) -> DmcResult<ModMutationResult> {
    check_cancel(&cancel)?;
    let guard = target
        .locks
        .acquire_for_write(&target.instance_id, &target.db)
        .await?;
    let mut base = String::new();
    File::open(checked_path(&target.root, "instance.toml")?)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut base)?;
    if compute_toml_fingerprint(base.as_bytes()) != target.toml_sha256 {
        return Err(DmcError::instance_busy(
            "Instance changed after Mod planning",
        ));
    }
    if checked_path(&target.root, ".dmc/pending_op.json")?.try_exists()? {
        return Err(DmcError::instance_busy(
            "Instance has an unfinished operation",
        ));
    }
    let config: InstanceConfig = toml::from_str(&base)
        .map_err(|_| DmcError::invalid_params("Invalid instance configuration"))?;
    if config.id != target.instance_id
        || config.game.loader != target.inspection.loader
        || config.game.mc_version != target.inspection.mc_version
    {
        return Err(DmcError::invalid_params(
            "Mod plan instance environment differs",
        ));
    }
    let (guard, snapshot) = if files.is_empty() {
        (guard, None)
    } else {
        let (root, manager) = (target.root.clone(), target.snapshots.clone());
        tokio::task::spawn_blocking(move || {
            let snapshot =
                manager.create_snapshot(&root, config.mutation_rev, kind, &remote_hints)?;
            Ok::<_, DmcError>((guard, Some(snapshot)))
        })
        .await
        .map_err(|err| DmcError::internal(format!("Mod snapshot task failed: {err}")))??
    };
    check_cancel(&cancel)?;
    let stage = Stage::new(&target.root)?;
    let downloads = download_items(&files, &stage.0)?;
    if !downloads.is_empty() {
        target
            .downloader
            .download_batch(
                Ulid::new().to_string(),
                kind,
                downloads.clone(),
                cancel.clone(),
            )
            .await?;
    }
    tokio::task::spawn_blocking(move || {
        let (_guard, _stage) = (guard, stage);
        let mut staged = Vec::new();
        for (file, download) in files.iter().zip(downloads) {
            check_cancel(&cancel)?;
            let mut sha = sha2::Sha512::new();
            std::io::copy(&mut fs::File::open(&download.dest_path)?, &mut sha)?;
            if !hash(file, "sha512", 128)
                .unwrap_or_default()
                .eq_ignore_ascii_case(&hex::encode(sha.finalize()))
            {
                return Err(DmcError::hash_mismatch("Modrinth file SHA-512 mismatch"));
            }
            let fingerprint = sha256_file_sync(&download.dest_path)?;
            staged.push((download.dest_path, fingerprint));
        }
        let changes = changes(&target, &staged)?;
        check_cancel(&cancel)?;
        Mutation {
            root: &target.root,
            id: &target.instance_id,
            snapshots: &target.snapshots,
            trash: &target.trash,
            db: &target.db,
        }
        .commit_with_snapshot(kind, changes, snapshot)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Mod apply task failed: {err}")))?
}

/// 一个已按远端指纹识别的模组更新。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModUpdateItem {
    /// 当前安装的本地文件和指纹。
    pub installed: InstalledModEntry,
    /// 当前文件对应的发布。
    pub current: ModrinthVersion,
    /// 目标发布及其兼容性证据。
    pub latest: ModrinthVersion,
    /// 新版本主文件。
    pub file: ModrinthFile,
}

/// 更新计划、已是最新的项目及无法识别的本地文件。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchUpdatePlan {
    /// 可以安全更新的文件。
    pub updatable: Vec<ModUpdateItem>,
    /// 没有更新的兼容版本的文件名。
    pub up_to_date: Vec<String>,
    /// 当前文件指纹未获远端匹配的文件名。
    pub unmatched_local: Vec<String>,
}

/// 批量应用共用的实例环境、来源指纹与持久化服务。
#[derive(Clone)]
pub struct ModApplyTarget {
    /// 已校验的正式实例根目录。
    pub root: PathBuf,
    /// 实例 ID。
    pub instance_id: String,
    /// 规划时的原始 TOML 指纹。
    pub toml_sha256: String,
    /// 规划与 JAR 复核共用的环境。
    pub inspection: InspectInstanceRequest,
    /// 实例锁管理器。
    pub locks: InstanceLockManager,
    /// 活跃进程和回收区共用数据库。
    pub db: Arc<AppDb>,
    /// 当前数据根的回收区。
    pub trash: TrashStore,
    /// 快照管理器。
    pub snapshots: SnapshotManager,
    /// 已配置的下载器。
    pub downloader: MultiSourceDownloader,
}
#[cfg(test)]
#[path = "mods_tests.rs"]
mod tests;
