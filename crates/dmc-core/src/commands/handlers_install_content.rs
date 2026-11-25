//! Modrinth 项目详情/版本查询及单包 Mod 校验下载与 5 步事务安装处理器。
//!
//! 严格遵循 INV-05（隔离副本独立锁写盘不扰正式实例）与 INV-06（正式实例自动快照、回收区备份、
//! `pending_op.json` 防半残、`mutation_rev + 1` 与 `mod_source:<sha256>` 来源登记）。

use std::{fs::File, path::Path, sync::Arc};

#[path = "mod_download.rs"]
mod mod_download;
#[cfg(test)]
#[path = "mod_install_tests.rs"]
mod tests;

use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use ulid::Ulid;

use crate::commands::schema::result;
use crate::commands::schema_gui::{GetProjectParams, InstallModParams, ListProjectVersionsParams};
use crate::commands::{check_cancel, Invocation};
use crate::content::mods::{
    hash_mod_stream, install_verified_mod_file_bound, mod_rel, ModMutationResult,
};
use crate::content::search::{format_bilingual_title, mcmod_url, public_mod_url};
use crate::mc::clones;
use crate::storage::{clone_io, validate_id};
use crate::types::{AssetKind, DownloadItem, GameSpec, InstanceConfig};

use crate::{DmcError, DmcResult};
use mod_download::{resolve_mod_download, ResolvedModDownload};

/// 查询 Modrinth 项目详情并关联本地中文词典译名与 MC 百科链接。
pub(in crate::commands) async fn get_project(
    ctx: Invocation<'_>,
    p: GetProjectParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let slug_or_id = p.id_or_slug.trim();
    if slug_or_id.is_empty() {
        return Err(DmcError::invalid_params("id_or_slug 不能为空。"));
    }
    let project = ctx
        .core()
        .modrinth_client()
        .get_project(slug_or_id, ctx.cancel.clone())
        .await?;
    let core = ctx.core().clone();
    let slug = project.slug.clone();
    let zh_row = tokio::task::spawn_blocking(move || {
        let _ = core.ensure_zh_mod_index_seeded();
        core.db().ok()?.lookup_zh_mod_by_slug(&slug).ok().flatten()
    })
    .await
    .unwrap_or_default();
    let zh_name = zh_row.as_ref().map(|r| r.zh_name.clone());
    let display_title = format_bilingual_title(zh_name.as_deref(), &project.title);
    let mcmod = zh_row.as_ref().and_then(|r| r.mcmod_id.map(mcmod_url));
    Ok(json!({
        "id": project.id,
        "slug": project.slug,
        "title": project.title,
        "display_title": display_title,
        "zh_name": zh_name,
        "project_type": project.project_type,
        "description": project.description,
        "mcmod_url": mcmod,
    }))
}

/// 按可选加载器与游戏版本过滤列出 Modrinth 项目可用发布版本。
pub(in crate::commands) async fn list_project_versions(
    ctx: Invocation<'_>,
    p: ListProjectVersionsParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let slug_or_id = p.id_or_slug.trim();
    if slug_or_id.is_empty() {
        return Err(DmcError::invalid_params("id_or_slug 不能为空。"));
    }
    let versions = ctx
        .core()
        .modrinth_client()
        .list_project_versions(slug_or_id, &p.loaders, &p.game_versions, ctx.cancel.clone())
        .await?;
    result(versions)
}

/// 校验下载单包 Mod 并走完整 5 步事务落盘（正式实例自动拍快照/进回收区/`mutation_rev + 1`；副本独立隔离落盘）。
pub(in crate::commands) async fn install_mod(
    ctx: Invocation<'_>,
    p: InstallModParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    let data_root = ctx.core().paths()?.data_root.clone();
    let target = load_target_env(&ctx, &data_root, &p.instance_id, p.clone_id.as_deref())?;
    let spec = resolve_mod_download(&ctx, &p, &target.game).await?;

    let tmp_dir = data_root.join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_jar = tmp_dir.join(format!("mod_{}.jar", Ulid::new()));
    let download_res = ctx
        .core()
        .downloader()
        .download_one(
            "mod.install",
            DownloadItem {
                url: spec.url.clone(),
                asset_kind: AssetKind::Mod,
                dest_path: tmp_jar.clone(),
                hash: spec.primary_hash.clone(),
                expected_size: spec.expected_size,
                allow_mirrors: false,
            },
            ctx.cancel.clone(),
        )
        .await;
    if let Err(err) = download_res {
        let _ = tokio::fs::remove_file(&tmp_jar).await;
        return Err(err);
    }

    let commit_res = commit_downloaded_mod(&ctx, &data_root, &p, &spec, &tmp_jar, target).await;
    let _ = tokio::fs::remove_file(&tmp_jar).await;
    result(commit_res?)
}

struct TargetConfig {
    game: GameSpec,
    fingerprint: String,
}

impl TargetConfig {
    fn verify(&self, fingerprint: &str) -> DmcResult<()> {
        if self.fingerprint != fingerprint {
            return Err(DmcError::conflict(
                "安装目标配置在下载期间已变更，请重新选择兼容版本。",
            ));
        }
        Ok(())
    }
}

fn read_clone_config(clone_root: &Path, instance_id: &str) -> DmcResult<(InstanceConfig, String)> {
    let raw = clone_io::read_config(clone_root)?;
    let text =
        std::str::from_utf8(&raw).map_err(|_| DmcError::invalid_params("副本配置编码无效。"))?;
    let cfg: InstanceConfig =
        toml::from_str(text).map_err(|_| DmcError::invalid_params("副本配置损坏。"))?;
    if cfg.id != instance_id {
        return Err(DmcError::sandbox_violation("副本配置与指定实例不匹配。"));
    }
    Ok((cfg, hex::encode(sha2::Sha256::digest(&raw))))
}

fn load_target_env(
    ctx: &Invocation<'_>,
    data_root: &Path,
    instance_id: &str,
    clone_id: Option<&str>,
) -> DmcResult<TargetConfig> {
    let (cfg, fingerprint) = match clone_id {
        Some(cid) => {
            clones::validate_clone_id(cid)?;
            let clone_root = clones::clone_root_for_instance(data_root, instance_id, cid)?;
            read_clone_config(&clone_root, instance_id)?
        }
        None => ctx.core().load_instance_with_fingerprint(instance_id)?,
    };
    Ok(TargetConfig {
        game: cfg.game,
        fingerprint,
    })
}

async fn commit_downloaded_mod(
    ctx: &Invocation<'_>,
    data_root: &Path,
    p: &InstallModParams,
    spec: &ResolvedModDownload,
    tmp_jar: &Path,
    target: TargetConfig,
) -> DmcResult<ModMutationResult> {
    let db = Arc::clone(ctx.core().db()?);
    if let Some(ref cid) = p.clone_id {
        clones::validate_clone_id(cid)?;
        let guard = ctx
            .core()
            .instance_locks()
            .acquire_for_clone(cid, &db)
            .await?;
        let (data_root, instance_id, cid, url, file_name, tmp) = (
            data_root.to_owned(),
            p.instance_id.clone(),
            cid.clone(),
            spec.url.clone(),
            spec.file_name.clone(),
            tmp_jar.to_owned(),
        );
        let (exp256, exp1, exp512) = (spec.sha256.clone(), spec.sha1.clone(), spec.sha512.clone());
        return tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let actual_sha256 = verify_downloaded_hashes(
                &tmp,
                exp256.as_deref(),
                exp1.as_deref(),
                exp512.as_deref(),
            )?;
            let clone_root = clones::clone_root_for_instance(&data_root, &instance_id, &cid)?;
            let (cfg, fingerprint) = read_clone_config(&clone_root, &instance_id)?;
            target.verify(&fingerprint)?;
            let rel = mod_rel(&file_name)?;
            let mut src = File::open(&tmp)?;
            clone_io::replace_file(&clone_root, &rel, &mut src, &actual_sha256)?;
            if public_mod_url(&url) {
                db.set_with_ttl(&format!("mod_source:{actual_sha256}"), &url, None)?;
            }
            Ok(ModMutationResult {
                mutation_rev: cfg.mutation_rev,
                pre_snapshot_id: None,
                changed_paths: vec![rel],
                before_fingerprints: Default::default(),
            })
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
    let (instance_id, file_name, url, tmp) = (
        p.instance_id.clone(),
        spec.file_name.clone(),
        spec.url.clone(),
        tmp_jar.to_owned(),
    );
    let (exp256, exp1, exp512) = (spec.sha256.clone(), spec.sha1.clone(), spec.sha512.clone());
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let actual_sha256 =
            verify_downloaded_hashes(&tmp, exp256.as_deref(), exp1.as_deref(), exp512.as_deref())?;
        let (bound, _, fingerprint) = core.bind_instance(&instance_id)?;
        target.verify(&fingerprint)?;
        install_verified_mod_file_bound(
            &bound,
            &instance_id,
            Some(&target.fingerprint),
            &file_name,
            &tmp,
            &actual_sha256,
            Some(&url),
            &snapshots,
            &trash,
            &db,
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("安装模组写事务失败: {err}")))?
}

fn verify_downloaded_hashes(
    path: &Path,
    exp_sha256: Option<&str>,
    exp_sha1: Option<&str>,
    exp_sha512: Option<&str>,
) -> DmcResult<String> {
    let mut sha1 = exp_sha1.map(|_| sha1::Sha1::new());
    let mut sha512 = exp_sha512.map(|_| Sha512::new());
    let (actual_sha256, _) = hash_mod_stream(File::open(path)?, |chunk| {
        if let Some(hasher) = &mut sha1 {
            hasher.update(chunk);
        }
        if let Some(hasher) = &mut sha512 {
            hasher.update(chunk);
        }
    })?;
    if let Some(exp) = exp_sha256 {
        if !actual_sha256.eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-256 校验不匹配。"));
        }
    }
    if let Some((hasher, exp)) = sha1.zip(exp_sha1) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-1 校验不匹配。"));
        }
    }
    if let Some((hasher, exp)) = sha512.zip(exp_sha512) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-512 校验不匹配。"));
        }
    }
    Ok(actual_sha256)
}
