//! Modrinth 项目详情/版本查询及单包 Mod 校验下载与 5 步事务安装处理器。
//!
//! 严格遵循 INV-05（隔离副本独立锁写盘不扰正式实例）与 INV-06（正式实例自动快照、回收区备份、
//! `pending_op.json` 防半残、`mutation_rev + 1` 与 `mod_source:<sha256>` 来源登记）。

use std::{fs::File, path::Path, sync::Arc};

use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use ulid::Ulid;

use crate::commands::schema::result;
use crate::commands::schema_gui::{GetProjectParams, InstallModParams, ListProjectVersionsParams};
use crate::commands::{check_cancel, Invocation};
use crate::content::mods::{install_verified_mod_file, mod_rel, ModMutationResult};
use crate::content::search::{
    format_bilingual_title, mcmod_url,
    modrinth::{file_hash, primary_file},
    public_mod_url,
};
use crate::mc::clones;
use crate::storage::{clone_io, sha1_file_sync, sha256_file_sync, validate_id};
use crate::types::{AssetKind, DownloadItem, HashSpec, InstanceConfig, LoaderKind};
use crate::{DmcError, DmcResult};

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
    let _ = ctx.core().ensure_zh_mod_index_seeded();
    let project = ctx
        .core()
        .modrinth_client()
        .get_project(slug_or_id, ctx.cancel.clone())
        .await?;
    let zh_row = ctx
        .core()
        .db()
        .ok()
        .and_then(|db| db.lookup_zh_mod_by_slug(&project.slug).ok().flatten());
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
    let (mc_version, loader) =
        load_target_env(&ctx, &data_root, &p.instance_id, p.clone_id.as_deref())?;
    let spec = resolve_mod_download(&ctx, &p, loader, &mc_version).await?;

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

    let commit_res = commit_downloaded_mod(&ctx, &data_root, &p, &spec, &tmp_jar).await;
    let _ = tokio::fs::remove_file(&tmp_jar).await;
    result(commit_res?)
}

struct ResolvedModDownload {
    url: String,
    file_name: String,
    primary_hash: Option<HashSpec>,
    sha256: Option<String>,
    sha1: Option<String>,
    sha512: Option<String>,
    expected_size: Option<u64>,
}

fn read_clone_config(clone_root: &Path) -> DmcResult<InstanceConfig> {
    let raw = clone_io::read_config(clone_root)?;
    let text =
        std::str::from_utf8(&raw).map_err(|_| DmcError::invalid_params("副本配置编码无效。"))?;
    toml::from_str(text).map_err(|_| DmcError::invalid_params("副本配置损坏。"))
}

fn load_target_env(
    ctx: &Invocation<'_>,
    data_root: &Path,
    instance_id: &str,
    clone_id: Option<&str>,
) -> DmcResult<(String, LoaderKind)> {
    let cfg = match clone_id {
        Some(cid) => {
            clones::validate_clone_id(cid)?;
            read_clone_config(&clones::clone_root_for_instance(
                data_root,
                instance_id,
                cid,
            )?)?
        }
        None => ctx.core().load_instance(instance_id)?,
    };
    Ok((cfg.game.mc_version, cfg.game.loader))
}

async fn resolve_mod_download(
    ctx: &Invocation<'_>,
    p: &InstallModParams,
    loader: LoaderKind,
    mc_version: &str,
) -> DmcResult<ResolvedModDownload> {
    if let Some(raw_url) = p
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed = Url::parse(raw_url)
            .map_err(|_| DmcError::invalid_params("download_url 不是合法 URL。"))?;
        let is_loopback = matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "::1" | "[::1]" | "localhost")
        );
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || !(parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback))
        {
            return Err(DmcError::invalid_params(
                "download_url 必须是不含凭据的 HTTPS 地址（或本机回环测试地址）。",
            ));
        }
        let file_name = p
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| n.to_ascii_lowercase().ends_with(".jar") && mod_rel(n).is_ok())
            .ok_or_else(|| DmcError::invalid_params("直链安装必须提供合法的 .jar 文件名。"))?
            .to_owned();
        let sha256 = parse_hex_opt(p.expected_sha256.as_deref(), 64, "expected_sha256")?;
        let sha1 = parse_hex_opt(p.expected_sha1.as_deref(), 40, "expected_sha1")?;
        let sha512 = parse_hex_opt(p.expected_sha512.as_deref(), 128, "expected_sha512")?;
        if sha256.is_none() && sha1.is_none() && sha512.is_none() {
            return Err(DmcError::invalid_params(
                "直链安装必须提供 expected_sha256、expected_sha1 或 expected_sha512 之一。",
            ));
        }
        let primary_hash = sha256
            .clone()
            .map(HashSpec::Sha256)
            .or_else(|| sha1.clone().map(HashSpec::Sha1));
        return Ok(ResolvedModDownload {
            url: raw_url.to_owned(),
            file_name,
            primary_hash,
            sha256,
            sha1,
            sha512,
            expected_size: None,
        });
    }

    let proj = p
        .project_id_or_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DmcError::invalid_params("请提供 project_id_or_slug 或 download_url。"))?;
    let versions = if p.version_id.is_some() {
        ctx.core()
            .modrinth_client()
            .list_project_versions(proj, &[], &[], ctx.cancel.clone())
            .await?
    } else {
        ctx.core()
            .modrinth_client()
            .list_project_versions(
                proj,
                &[loader],
                &[mc_version.to_owned()],
                ctx.cancel.clone(),
            )
            .await?
    };
    let selected = match p
        .version_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(vid) => versions
            .into_iter()
            .find(|v| v.id == vid)
            .ok_or_else(|| DmcError::not_found("未找到指定的 Modrinth 发布版本。"))?,
        None => versions
            .into_iter()
            .find(|v| v.supports(loader, mc_version))
            .ok_or_else(|| DmcError::not_found("该项目暂无兼容当前实例加载器与游戏版本的发布。"))?,
    };
    let file = primary_file(&selected)
        .ok_or_else(|| DmcError::invalid_params("该发布版本缺少唯一可安全下载的主 JAR 文件。"))?;
    let (sha256, sha1, sha512) = (
        file_hash(file, "sha256", 64).map(str::to_owned),
        file_hash(file, "sha1", 40).map(str::to_owned),
        file_hash(file, "sha512", 128).map(str::to_owned),
    );
    let primary_hash = sha256
        .clone()
        .map(HashSpec::Sha256)
        .or_else(|| sha1.clone().map(HashSpec::Sha1));
    Ok(ResolvedModDownload {
        url: file.url.clone(),
        file_name: file.filename.clone(),
        primary_hash,
        sha256,
        sha1,
        sha512,
        expected_size: Some(file.size),
    })
}

async fn commit_downloaded_mod(
    ctx: &Invocation<'_>,
    data_root: &Path,
    p: &InstallModParams,
    spec: &ResolvedModDownload,
    tmp_jar: &Path,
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
            let cfg = read_clone_config(&clone_root)?;
            if cfg.id != instance_id {
                return Err(DmcError::sandbox_violation("副本配置与指定实例不匹配。"));
            }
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
            })
        })
        .await
        .map_err(|err| DmcError::internal(format!("副本安装模组任务失败: {err}")))?;
    }

    let root = ctx.core().instance_dir(&p.instance_id)?.canonicalize()?;
    let guard = ctx
        .core()
        .instance_locks()
        .acquire_for_write(&p.instance_id, &db)
        .await?;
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
        install_verified_mod_file(
            &root,
            &instance_id,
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
    let actual_sha256 = sha256_file_sync(path)?;
    if let Some(exp) = exp_sha256 {
        if !actual_sha256.eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-256 校验不匹配。"));
        }
    }
    if let Some(exp) = exp_sha1 {
        if !sha1_file_sync(path)?.eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-1 校验不匹配。"));
        }
    }
    if let Some(exp) = exp_sha512 {
        let mut hasher = Sha512::new();
        std::io::copy(&mut File::open(path)?, &mut hasher)?;
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-512 校验不匹配。"));
        }
    }
    Ok(actual_sha256)
}

fn parse_hex_opt(raw: Option<&str>, len: usize, field: &str) -> DmcResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() != len || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DmcError::invalid_params(format!(
            "{field} 必须是 {len} 位十六进制哈希。"
        )));
    }
    Ok(Some(trimmed.to_ascii_lowercase()))
}
