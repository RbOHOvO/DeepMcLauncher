//! 核实市场版本与文件哈希，再通过核心事务安装模组。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use dmc_core::content::mods::install_verified_mod_file;
use dmc_core::mc::clones::clone_root_for_instance;
use dmc_core::storage::{sha256_file_sync, InstanceStore};
use dmc_core::{AssetKind, DmcError, DmcResult, DownloadItem, HashSpec};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use super::{
    execute::{text, Executed},
    mutation::Receipt,
    ToolBatchScheduler,
};

impl ToolBatchScheduler {
    /// 核对市场兼容性、验证下载并提交目标文件。
    pub(super) async fn install_mod(
        &self,
        instance: &str,
        clone: Option<&str>,
        args: &Value,
        cancel: &CancellationToken,
    ) -> DmcResult<Executed> {
        if text(args, "provider") != "modrinth" {
            return Err(DmcError::invalid_params(
                "当前仅支持 Modrinth 已核实版本的安装",
            ));
        }
        let paths = self.core.paths()?;
        let store = InstanceStore::new(paths.clone(), Arc::clone(self.core.db()?))?;
        let (config, baseline) = match clone {
            Some(clone) => store.load_clone_with_fingerprint(clone)?,
            None => store.load_instance_with_fingerprint(instance)?,
        };
        let versions = self
            .core
            .modrinth_client()
            .list_project_versions(
                text(args, "project_id"),
                &[config.game.loader],
                std::slice::from_ref(&config.game.mc_version),
                cancel.clone(),
            )
            .await?;
        let version = versions
            .into_iter()
            .find(|version| {
                version.id == text(args, "version_id")
                    && version.project_id == text(args, "project_id")
                    && version.supports(config.game.loader, &config.game.mc_version)
            })
            .ok_or_else(|| DmcError::not_found("未找到兼容的模组版本，请重新核实项目和版本 ID"))?;
        let file = version
            .files
            .iter()
            .find(|file| file.primary)
            .or_else(|| version.files.first())
            .filter(|file| {
                file.filename.ends_with(".jar") && !file.filename.contains(['/', '\\', ':'])
            })
            .ok_or_else(|| DmcError::invalid_params("市场版本没有有效的模组 JAR"))?;
        let (hash, expected) = if let Some(sha) = file.hashes.get("sha256") {
            (HashSpec::Sha256(sha.clone()), Some(sha.clone()))
        } else {
            let sha = file
                .hashes
                .get("sha1")
                .ok_or_else(|| DmcError::hash_mismatch("市场文件缺少可核验的哈希"))?;
            (HashSpec::Sha1(sha.clone()), None)
        };
        let task = format!("ai_mod_{}", Ulid::new());
        let staging = paths.data_root.join("cache").join(&task);
        tokio::fs::create_dir(&staging).await?;
        let temp = staging.join("verified.jar");
        let outcome = async {
            self.core
                .downloader()
                .download_one(
                    &task,
                    DownloadItem {
                        url: file.url.clone(),
                        asset_kind: AssetKind::Mod,
                        dest_path: temp.clone(),
                        hash: Some(hash),
                        expected_size: Some(file.size),
                        allow_mirrors: false,
                    },
                    cancel.clone(),
                )
                .await?;
            let sha = match expected {
                Some(sha) => sha.to_ascii_lowercase(),
                None => {
                    let staged = temp.clone();
                    crate::blocking::run(move || sha256_file_sync(&staged)).await?
                }
            };
            let rel = format!("mods/{}", file.filename);
            let db = Arc::clone(self.core.db()?);
            let locks = self.core.instance_locks();
            if let Some(id) = clone {
                let guard = locks.acquire_for_clone(id, &db).await?;
                if cancel.is_cancelled() {
                    return Err(DmcError::cancelled("模组尚未提交"));
                }
                if store.load_clone_with_fingerprint(id)?.1 != baseline {
                    return Err(DmcError::instance_busy("副本配置在下载期间已变更"));
                }
                let root = clone_root_for_instance(&paths.data_root, instance, id)?;
                let result = commit_clone_mod(&root, &rel, &temp, &sha, cancel).await?;
                if file.url.starts_with("https://") {
                    db.set_with_ttl(&format!("mod_source:{sha}"), &file.url, None)?;
                }
                drop(guard);
                return Ok(result);
            }
            self.commit_verified_formal_mod(
                instance,
                &baseline,
                &file.filename,
                &temp,
                &sha,
                &file.url,
                cancel,
            )
            .await
        }
        .await;
        let _ = tokio::fs::remove_dir_all(staging).await;
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    /// 持正式实例写锁提交已核验的模组并生成撤回凭据。
    pub(crate) async fn commit_verified_formal_mod(
        &self,
        instance: &str,
        baseline: &str,
        filename: &str,
        temp: &Path,
        sha: &str,
        remote: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<Executed> {
        let paths = self.core.paths()?;
        let db = Arc::clone(self.core.db()?);
        let store = InstanceStore::new(paths.clone(), Arc::clone(&db))?;
        let guard = self
            .core
            .instance_locks()
            .acquire_for_write(instance, &db)
            .await?;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("模组尚未提交"));
        }
        store.require_no_pending_op(instance)?;
        if store.load_instance_with_fingerprint(instance)?.1 != baseline {
            return Err(DmcError::instance_busy("正式实例配置在下载期间已变更"));
        }
        let rel = format!("mods/{filename}");
        let root = self.core.instance_dir(instance)?;
        let (instance_id, filename, remote) =
            (instance.to_owned(), filename.to_owned(), remote.to_owned());
        let snapshots = self.core.snapshot_manager();
        let trash = self.core.trash_store()?;
        let temp = temp.to_owned();
        let committed_sha = sha.to_ascii_lowercase();
        let result = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            install_verified_mod_file(
                &root,
                &instance_id,
                &filename,
                &temp,
                &committed_sha,
                Some(&remote),
                &snapshots,
                &trash,
                &db,
            )
        })
        .await
        .map_err(|_| DmcError::internal("模组安装任务异常结束"))??;
        let expected = BTreeMap::from([(rel, Some(sha.to_ascii_lowercase()))]);
        let receipt = Receipt::from_mod(instance, &result, expected);
        Executed::new(result, receipt)
    }
}

async fn commit_clone_mod(
    root: &Path,
    rel: &str,
    staged: &Path,
    sha: &str,
    cancel: &CancellationToken,
) -> DmcResult<Executed> {
    let (target_root, target_path) = (root.to_owned(), rel.to_owned());
    let current =
        crate::blocking::run(move || crate::undo::actual_fingerprint(&target_root, &target_path))
            .await?;
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("模组尚未提交"));
    }
    if current.as_deref() == Some(sha) {
        return Executed::new(json!({"changed": false, "changed_paths": []}), None);
    }
    let dest = root.canonicalize()?.join(rel);
    tokio::fs::create_dir_all(root.join("mods")).await?;
    tokio::fs::rename(staged, dest).await?;
    Executed::new(json!({"changed": true, "changed_paths": [rel]}), None)
}

#[cfg(test)]
#[path = "../tests/clone_install.rs"]
mod tests;
