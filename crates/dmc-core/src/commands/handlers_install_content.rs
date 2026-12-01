//! Modrinth / CurseForge 项目详情、版本查询及单包 Mod / 资源事务安装处理器。
//!
//! 严格遵循 INV-05（隔离副本独立锁写盘不扰正式实例）与 INV-06（正式实例自动快照、回收区备份、
//! `pending_op.json` 防半残、`mutation_rev + 1` 与 `mod_source:<sha256>` 来源登记）。

use std::{fs::File, path::Path, sync::Arc};

#[path = "asset_download.rs"]
mod asset_download;
#[path = "handlers_install_asset.rs"]
mod asset_ops;
#[path = "handlers_install_bbsmc.rs"]
mod bbsmc_ops;
#[path = "download_hashes.rs"]
mod hashes;
#[path = "mod_download.rs"]
mod mod_download;
#[path = "handlers_projects.rs"]
mod projects;
#[path = "install_receipt.rs"]
mod receipt;
#[cfg(test)]
#[path = "mod_install_tests.rs"]
mod tests;

use serde_json::Value;
use sha2::Digest;
use ulid::Ulid;

use crate::commands::schema_gui::InstallModParams;
use crate::commands::{check_cancel, Invocation};
use crate::content::existing_sha;
use crate::content::mods::{install_verified_mod_file_bound, mod_rel, ModMutationResult};
use crate::content::search::public_mod_url;
use crate::mc::clones;
use crate::storage::{clone_io, validate_id};
use crate::types::{AssetKind, DownloadItem, GameSpec, InstanceConfig};

use crate::{DmcError, DmcResult};
pub(in crate::commands) use asset_ops::install_content;
pub(in crate::commands) use hashes::verify_downloaded_hashes;
use mod_download::{resolve_mod_download, DownloadResolution, ResolvedModDownload};
pub(in crate::commands) use projects::{get_project, list_project_versions};

/// 校验下载单包 Mod 并走完整 5 步事务落盘（正式实例自动拍快照/进回收区/`mutation_rev + 1`；副本独立隔离落盘）。
pub(in crate::commands) async fn install_mod(
    ctx: Invocation<'_>,
    p: InstallModParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    let data_root = ctx.core().paths()?.data_root.clone();
    let target =
        load_target_env_async(&ctx, &data_root, &p.instance_id, p.clone_id.as_deref()).await?;
    let spec = match resolve_mod_download(&ctx, &p, &target.game).await? {
        DownloadResolution::Download(spec) => spec,
        DownloadResolution::ManualDownload(payload) => return Ok(payload),
    };

    let tmp_dir = data_root.join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_jar = tmp_dir.join(format!("mod_{}.jar", Ulid::new()));
    let download_res = ctx
        .core()
        .downloader()
        .download_batch_with_call_id(
            format!("mod_install_{}", Ulid::new()),
            "mod.install",
            p.clone_id.is_none().then(|| p.instance_id.clone()),
            ctx.call_id_owned(),
            vec![DownloadItem {
                url: spec.url.clone(),
                asset_kind: AssetKind::Mod,
                dest_path: tmp_jar.clone(),
                hash: spec.primary_hash.clone(),
                expected_size: spec.expected_size,
                allow_mirrors: false,
            }],
            ctx.cancel.clone(),
        )
        .await;
    if let Err(err) = download_res {
        let _ = tokio::fs::remove_file(&tmp_jar).await;
        return Err(err);
    }

    let commit_res = commit_downloaded_mod(&ctx, &data_root, &p, spec, &tmp_jar, target).await;
    let _ = tokio::fs::remove_file(&tmp_jar).await;
    if p.clone_id.is_none() {
        ctx.core()
            .meta_cache()
            .invalidate_inspection(&p.instance_id);
    }
    receipt::installed(commit_res?)
}

pub(super) struct TargetConfig {
    pub(super) game: GameSpec,
    pub(super) fingerprint: String,
}

impl TargetConfig {
    pub(super) fn verify(&self, fingerprint: &str) -> DmcResult<()> {
        if self.fingerprint != fingerprint {
            return Err(DmcError::conflict(
                "安装目标配置在下载期间已变更，请重新选择兼容版本。",
            ));
        }
        Ok(())
    }
}

pub(super) fn read_clone_config(
    clone_root: &Path,
    instance_id: &str,
) -> DmcResult<(InstanceConfig, String)> {
    let raw = clone_io::read_config(clone_root)?;
    let text =
        std::str::from_utf8(&raw).map_err(|_| DmcError::invalid_params("副本配置编码无效。"))?;
    let cfg: InstanceConfig =
        toml::from_str(text).map_err(|_| DmcError::invalid_params("副本配置损坏。"))?;
    if cfg.id != instance_id {
        return Err(DmcError::sandbox_violation("副本配置与指定版本不匹配。"));
    }
    Ok((cfg, hex::encode(sha2::Sha256::digest(&raw))))
}

pub(super) async fn load_target_env_async(
    ctx: &Invocation<'_>,
    data_root: &Path,
    instance_id: &str,
    clone_id: Option<&str>,
) -> DmcResult<TargetConfig> {
    let (core, data_root, instance_id, clone_id) = (
        ctx.core().clone(),
        data_root.to_owned(),
        instance_id.to_owned(),
        clone_id.map(str::to_owned),
    );
    tokio::task::spawn_blocking(move || {
        let (cfg, fingerprint) = match clone_id.as_deref() {
            Some(cid) => {
                clones::validate_clone_id(cid)?;
                let clone_root = clones::clone_root_for_instance(&data_root, &instance_id, cid)?;
                clones::bisect::require_inactive(&clone_root)?;
                read_clone_config(&clone_root, &instance_id)?
            }
            None => core.load_instance_with_fingerprint(&instance_id)?,
        };
        Ok(TargetConfig {
            game: cfg.game,
            fingerprint,
        })
    })
    .await
    .map_err(|err| DmcError::internal(format!("加载安装目标配置任务异常：{err}")))?
}

async fn commit_downloaded_mod(
    ctx: &Invocation<'_>,
    data_root: &Path,
    p: &InstallModParams,
    spec: ResolvedModDownload,
    tmp_jar: &Path,
    target: TargetConfig,
) -> DmcResult<ModMutationResult> {
    let db = Arc::clone(ctx.core().db()?);
    let tmp = tmp_jar.to_owned();
    if let Some(ref cid) = p.clone_id {
        clones::validate_clone_id(cid)?;
        let guard = ctx
            .core()
            .instance_locks()
            .acquire_for_clone(cid, &db)
            .await?;
        let data_root = data_root.to_owned();
        let (instance_id, cid) = (p.instance_id.clone(), cid.clone());
        return tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let actual_sha256 = spec.verify(&tmp)?;
            let clone_root = clones::clone_root_for_instance(&data_root, &instance_id, &cid)?;
            clones::bisect::require_inactive(&clone_root)?;
            let (cfg, fingerprint) = read_clone_config(&clone_root, &instance_id)?;
            target.verify(&fingerprint)?;
            let result = install_clone_file(
                &clone_root,
                mod_rel(&spec.file_name)?,
                &tmp,
                &actual_sha256,
                cfg.mutation_rev,
            )?;
            if public_mod_url(&spec.url) {
                db.set_with_ttl(&format!("mod_source:{actual_sha256}"), &spec.url, None)?;
            }
            Ok(result)
        })
        .await
        .map_err(|err| DmcError::internal(format!("副本安装模组任务失败: {err}")))?;
    }

    let guard = ctx
        .core()
        .instance_locks()
        .acquire_for_write(&p.instance_id, &db)
        .await?;
    let core = ctx.core().clone();
    let (snapshots, trash) = (ctx.core().snapshot_manager(), ctx.core().trash_store()?);
    let instance_id = p.instance_id.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let actual_sha256 = spec.verify(&tmp)?;
        let (bound, _, fingerprint) = core.bind_instance(&instance_id)?;
        target.verify(&fingerprint)?;
        install_verified_mod_file_bound(
            &bound,
            &instance_id,
            Some(&target.fingerprint),
            &spec.file_name,
            &tmp,
            &actual_sha256,
            Some(&spec.url),
            &snapshots,
            &trash,
            &db,
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("安装模组写事务失败: {err}")))?
}

/// 在已锁定且配置指纹已复核的副本内安装文件，沿用校验式替换与撤回指纹。
fn install_clone_file(
    root: &Path,
    rel: String,
    tmp: &Path,
    sha256: &str,
    mutation_rev: u64,
) -> DmcResult<ModMutationResult> {
    let prev = existing_sha(root, &rel)?;
    let changed = prev.as_deref() != Some(sha256);
    if changed {
        clone_io::replace_file(root, &rel, &mut File::open(tmp)?, sha256)?;
    }
    Ok(ModMutationResult {
        mutation_rev,
        warnings: Vec::new(),
        pre_snapshot_id: None,
        changed_paths: if changed {
            vec![rel.clone()]
        } else {
            Vec::new()
        },
        before_fingerprints: [(rel.clone(), prev)].into_iter().collect(),
        after_fingerprints: [(rel, Some(sha256.to_owned()))].into_iter().collect(),
    })
}
