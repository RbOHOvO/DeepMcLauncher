//! 暂存批量模组下载并在实例写锁内核验后提交。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::Digest;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use crate::content::inspector::InspectInstanceRequest;
use crate::content::search::{
    check_cancel,
    modrinth::{download_items, file_hash as hash},
    public_mod_url, ModrinthFile,
};
use crate::content::{checked_path, Change, Mutation};
use crate::net::MultiSourceDownloader;
use crate::storage::{
    compute_toml_fingerprint, AppDb, InstanceLockManager, SnapshotManager, TrashStore,
};
use crate::types::InstanceConfig;
use crate::{DmcError, DmcResult};

use super::{hash_mod_stream, ModMutationResult};

/// 随作用域清理的模组下载暂存区。
struct Stage(PathBuf);

impl Stage {
    /// 在实例的私有元数据下建立唯一暂存目录。
    fn new(root: &Path) -> DmcResult<Self> {
        let meta = checked_path(root, ".dmc")?;
        fs::create_dir_all(&meta)?;
        let dir = meta.join(format!(".m2-stage-{}", Ulid::new()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type StagedFiles = [(PathBuf, String)];

/// 暂存下载，校验目标仍符合规划条件后提交实例事务。
#[allow(clippy::too_many_arguments)]
pub(in crate::content) async fn apply_staged(
    target: ModApplyTarget,
    files: Vec<ModrinthFile>,
    kind: &'static str,
    progress_label: &'static str,
    call_id: Option<String>,
    remote_hints: BTreeMap<String, Option<String>>,
    cancel: CancellationToken,
    changes: impl FnOnce(&ModApplyTarget, &StagedFiles) -> DmcResult<Vec<Change>> + Send + 'static,
) -> DmcResult<ModMutationResult> {
    check_cancel(&cancel)?;
    let guard = target
        .locks
        .acquire_for_write(&target.instance_id, &target.db)
        .await?;
    let precheck_cancel = cancel.clone();
    let (stage, target) = tokio::task::spawn_blocking(move || -> DmcResult<_> {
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
        check_cancel(&precheck_cancel)?;
        Ok((Stage::new(&target.root)?, target))
    })
    .await
    .map_err(|err| DmcError::internal(format!("Mod apply precheck task failed: {err}")))??;
    let downloads = download_items(&files, &stage.0)?;
    let paths: Vec<_> = downloads
        .iter()
        .map(|item| item.dest_path.clone())
        .collect();
    if !downloads.is_empty() {
        target
            .downloader
            .download_batch_with_call_id(
                Ulid::new().to_string(),
                progress_label,
                Some(target.instance_id.clone()),
                call_id,
                downloads,
                cancel.clone(),
            )
            .await?;
    }
    tokio::task::spawn_blocking(move || {
        let (_guard, _stage) = (guard, stage);
        let mut staged = Vec::with_capacity(paths.len());
        for (file, path) in files.iter().zip(paths) {
            check_cancel(&cancel)?;
            let mut sha = sha2::Sha512::new();
            let (fingerprint, _) = hash_mod_stream(File::open(&path)?, |chunk| sha.update(chunk))?;
            if !hash(file, "sha512", 128)
                .unwrap_or_default()
                .eq_ignore_ascii_case(&hex::encode(sha.finalize()))
            {
                return Err(DmcError::hash_mismatch("Modrinth file SHA-512 mismatch"));
            }
            staged.push((path, fingerprint));
        }
        let changes = changes(&target, &staged)?;
        check_cancel(&cancel)?;
        let mut outcome = Mutation {
            root: &target.root,
            id: &target.instance_id,
            snapshots: &target.snapshots,
            trash: &target.trash,
            db: &target.db,
        }
        .commit_with_expected_fingerprint(
            Some(&target.toml_sha256),
            kind,
            changes,
            remote_hints,
        )?;
        record_sources(&mut outcome, &target.db, &files, &staged);
        Ok(outcome)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Mod apply task failed: {err}")))?
}

fn record_sources(
    outcome: &mut ModMutationResult,
    db: &AppDb,
    files: &[ModrinthFile],
    staged: &StagedFiles,
) {
    for (file, (_, fingerprint)) in files.iter().zip(staged) {
        if public_mod_url(&file.url) {
            if let Err(err) = db.set_with_ttl(&format!("mod_source:{fingerprint}"), &file.url, None)
            {
                tracing::warn!(fingerprint, code = ?err.code, "Mod committed, but its download source could not be cached");
                outcome
                    .warnings
                    .push(format!("已提交 {}，未能缓存其下载来源。", file.filename));
            }
        }
    }
}

#[cfg(test)]
#[path = "mods_apply_tests.rs"]
mod tests;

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
