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
    compute_toml_fingerprint, sha256_file_sync, AppDb, InstanceLockManager, SnapshotManager,
    TrashStore,
};
use crate::types::InstanceConfig;
use crate::{DmcError, DmcResult};

use super::ModMutationResult;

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
pub(in crate::content) async fn apply_staged(
    target: ModApplyTarget,
    files: Vec<ModrinthFile>,
    kind: &'static str,
    remote_hints: BTreeMap<String, Option<String>>,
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
        for (file, (_, fingerprint)) in files.iter().zip(&staged) {
            if public_mod_url(&file.url) {
                target
                    .db
                    .set_with_ttl(&format!("mod_source:{fingerprint}"), &file.url, None)?;
            }
        }
        Mutation {
            root: &target.root,
            id: &target.instance_id,
            snapshots: &target.snapshots,
            trash: &target.trash,
            db: &target.db,
        }
        .commit_with_hints(kind, changes, remote_hints)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Mod apply task failed: {err}")))?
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
