//! 通过核心 `mod.install` 事务统一核实并安装 Modrinth / CurseForge 模组，生成正式版本撤回回执。

#[cfg(test)]
use std::collections::BTreeMap;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use dmc_core::content::mods::install_verified_mod_file;
use dmc_core::content::mods::ModMutationResult;
#[cfg(test)]
use dmc_core::storage::{sha256_file_sync, InstanceStore};
use dmc_core::{DmcError, DmcResult};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    execute::{text, Executed},
    mutation::Receipt,
    ToolBatchScheduler,
};

impl ToolBatchScheduler {
    /// 统一委托核心 `mod.install` 核对市场兼容性、验证哈希并提交目标文件（Modrinth / CurseForge 共用）。
    pub(super) async fn install_mod(
        &self,
        instance: &str,
        clone: Option<&str>,
        args: &Value,
        cancel: &CancellationToken,
    ) -> DmcResult<Executed> {
        let provider = text(args, "provider");
        if !matches!(provider, "modrinth" | "curseforge") {
            return Err(DmcError::invalid_params(
                "仅支持 modrinth 或 curseforge 已核实版本的安装",
            ));
        }
        let mut params = json!({
            "instance_id": instance,
            "source": provider,
            "project_id_or_slug": text(args, "project_id"),
            "version_id": text(args, "version_id"),
        });
        if let Some(id) = clone {
            params["clone_id"] = json!(id);
        }
        let value = self
            .dispatcher
            .dispatch(
                dmc_core::CallRequest {
                    command: "mod.install".into(),
                    params,
                    confirm_token: None,
                },
                cancel.clone(),
            )
            .await?;
        let receipt = if clone.is_none() {
            ModMutationResult::deserialize(&value)
                .ok()
                .and_then(|mut change| {
                    let expected = std::mem::take(&mut change.after_fingerprints);
                    Receipt::from_mod(instance, &change, expected)
                })
        } else {
            None
        };
        Ok(Executed::from_value(value, receipt))
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    /// 持正式实例写锁提交已核验的模组并生成撤回凭据（仅供单元测试复用）。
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
        let paths = self.core.paths()?.clone();
        let db = Arc::clone(self.core.db()?);
        let guard = self
            .core
            .instance_locks()
            .acquire_for_write(instance, &db)
            .await?;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("模组尚未提交"));
        }
        let rel = format!("mods/{filename}");
        let root = self.core.instance_dir(instance)?;
        let (instance_id, filename, remote, expected_baseline) = (
            instance.to_owned(),
            filename.to_owned(),
            remote.to_owned(),
            baseline.to_owned(),
        );
        let snapshots = self.core.snapshot_manager();
        let trash = self.core.trash_store()?;
        let temp = temp.to_owned();
        let committed_sha = sha.to_ascii_lowercase();
        let result = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let store = InstanceStore::new(paths, Arc::clone(&db))?;
            store.require_no_pending_op(&instance_id)?;
            if store.load_instance_with_fingerprint(&instance_id)?.1 != expected_baseline {
                return Err(DmcError::instance_busy("正式实例配置在下载期间已变更"));
            }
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

#[cfg(test)]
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
    let (root_owned, rel_owned, staged_owned, sha_owned) = (
        root.to_owned(),
        rel.to_owned(),
        staged.to_owned(),
        sha.to_owned(),
    );
    crate::blocking::run(move || {
        let mut src = std::fs::File::open(&staged_owned)?;
        dmc_core::storage::clone_io::replace_file(&root_owned, &rel_owned, &mut src, &sha_owned)
    })
    .await?;
    Executed::new(json!({"changed": true, "changed_paths": [rel]}), None)
}

#[cfg(test)]
#[path = "../tests/clone_install.rs"]
mod tests;
