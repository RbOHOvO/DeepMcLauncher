//! 统一市场资源安装处理器：支持 Modrinth 与 CurseForge 的模组、资源包、光影包、数据包与整合包一键安装。

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use ulid::Ulid;

use crate::commands::handlers_install::import_instance_authorized;
use crate::commands::schema_gui::{ImportModpackParams, InstallContentParams, InstallModParams};
use crate::commands::{check_cancel, Invocation};
use crate::content::asset_install::{
    asset_rel, install_verified_asset_file_bound, PlayerAssetKind,
};
use crate::content::mods::ModMutationResult;
use crate::mc::clones;
use crate::storage::validate_id;
use crate::types::{AssetKind, DownloadItem};
use crate::{DmcError, DmcResult};

use super::asset_download::resolve_non_mod_download;
use super::mod_download::{is_curseforge_source, DownloadResolution, ResolvedModDownload};
use super::{
    install_clone_file, install_mod, load_target_env_async, read_clone_config,
    verify_downloaded_hashes, TargetConfig,
};

/// 统一分发安装请求：模组复用 `mod.install`，资源包/光影包/数据包走五步事务落盘，整合包自动下载并建版。
pub(in crate::commands) async fn install_content(
    ctx: Invocation<'_>,
    p: InstallContentParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let kind = p.content_kind.trim().to_ascii_lowercase();
    match kind.as_str() {
        "mod" => {
            let instance_id = p
                .instance_id
                .ok_or_else(|| DmcError::invalid_params("安装模组必须指定 instance_id。"))?;
            install_mod(
                ctx,
                InstallModParams {
                    instance_id,
                    clone_id: p.clone_id,
                    source: p.source,
                    project_id_or_slug: Some(p.project_id_or_slug),
                    version_id: p.version_id,
                    download_url: None,
                    file_name: None,
                    expected_sha256: None,
                    expected_sha1: None,
                    expected_sha512: None,
                },
            )
            .await
        }
        "resourcepack" => install_player_asset(ctx, p, PlayerAssetKind::ResourcePack).await,
        "shader" | "shaderpack" => install_player_asset(ctx, p, PlayerAssetKind::ShaderPack).await,
        "datapack" => install_player_asset(ctx, p, PlayerAssetKind::DataPack).await,
        "modpack" => install_remote_modpack(ctx, p).await,
        _ => Err(DmcError::invalid_params(format!(
            "不支持的资源安装类型：{kind}"
        ))),
    }
}

async fn install_player_asset(
    ctx: Invocation<'_>,
    p: InstallContentParams,
    asset_kind: PlayerAssetKind,
) -> DmcResult<Value> {
    let instance_id = p
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DmcError::invalid_params("安装资源包/光影/数据包必须指定 instance_id。"))?
        .to_owned();
    validate_id(&instance_id)?;
    let data_root = ctx.core().paths()?.data_root.clone();
    let target =
        load_target_env_async(&ctx, &data_root, &instance_id, p.clone_id.as_deref()).await?;
    let kind_label = match asset_kind {
        PlayerAssetKind::ResourcePack => "resourcepack",
        PlayerAssetKind::ShaderPack => "shader",
        PlayerAssetKind::DataPack => "datapack",
    };
    let spec = match resolve_non_mod_download(
        &ctx,
        &p.project_id_or_slug,
        p.source.as_deref(),
        p.version_id.as_deref(),
        Some(target.game.mc_version.as_str()),
        kind_label,
        |name| asset_rel(asset_kind, name).is_ok(),
    )
    .await?
    {
        DownloadResolution::Download(spec) => spec,
        DownloadResolution::ManualDownload(payload) => return Ok(payload),
    };

    let tmp_dir = data_root.join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_zip = tmp_dir.join(format!("asset_{}.zip", Ulid::new()));
    download_single_asset(
        &ctx,
        p.clone_id.is_none().then(|| instance_id.clone()),
        &spec,
        &tmp_zip,
    )
    .await?;

    let committed = commit_downloaded_asset(
        &ctx,
        &data_root,
        &instance_id,
        p.clone_id.as_deref(),
        asset_kind,
        spec,
        &tmp_zip,
        target,
    )
    .await;
    let _ = tokio::fs::remove_file(&tmp_zip).await;
    super::receipt::installed(committed?)
}

async fn install_remote_modpack(ctx: Invocation<'_>, p: InstallContentParams) -> DmcResult<Value> {
    if super::bbsmc_ops::is_bbsmc_source(p.source.as_deref(), &p.project_id_or_slug) {
        return super::bbsmc_ops::install_bbsmc_modpack(ctx, p).await;
    }
    let data_root = ctx.core().paths()?.data_root.clone();
    let is_cf = is_curseforge_source(p.source.as_deref(), &p.project_id_or_slug);
    let spec = match resolve_non_mod_download(
        &ctx,
        &p.project_id_or_slug,
        p.source.as_deref(),
        p.version_id.as_deref(),
        None,
        "modpack",
        |name| {
            let lower = name.to_ascii_lowercase();
            !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
                && !name.chars().any(char::is_control)
                && (lower.ends_with(".mrpack") || lower.ends_with(".zip"))
        },
    )
    .await?
    {
        DownloadResolution::Download(spec) => spec,
        DownloadResolution::ManualDownload(payload) => return Ok(payload),
    };
    let ext = if spec.file_name.to_ascii_lowercase().ends_with(".mrpack") {
        "mrpack"
    } else if is_cf || spec.file_name.to_ascii_lowercase().ends_with(".zip") {
        "zip"
    } else {
        return Err(DmcError::invalid_params(
            "整合包文件必须是 .mrpack 或 .zip。",
        ));
    };
    let tmp_dir = data_root.join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_pack = tmp_dir.join(format!("pack_{}.{ext}", Ulid::new()));
    download_single_asset(&ctx, None, &spec, &tmp_pack).await?;
    let tmp_for_verify = tmp_pack.clone();
    let verify_res = tokio::task::spawn_blocking(move || {
        verify_downloaded_hashes(
            &tmp_for_verify,
            spec.sha256.as_deref(),
            spec.sha1.as_deref(),
            spec.sha512.as_deref(),
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("整合包校验任务异常：{err}")))?;
    if let Err(err) = verify_res {
        let _ = tokio::fs::remove_file(&tmp_pack).await;
        return Err(err);
    }
    let imported = import_instance_authorized(
        ctx,
        ImportModpackParams {
            archive_path: tmp_pack.clone(),
            name: p.name,
            install_core: p.install_core,
        },
    )
    .await;
    let _ = tokio::fs::remove_file(&tmp_pack).await;
    super::receipt::installed(imported?)
}

pub(super) async fn download_single_asset(
    ctx: &Invocation<'_>,
    instance_id: Option<String>,
    spec: &ResolvedModDownload,
    dest_path: &Path,
) -> DmcResult<()> {
    let res = ctx
        .core()
        .downloader()
        .download_batch_with_call_id(
            format!("content_install_{}", Ulid::new()),
            "content.install",
            instance_id,
            ctx.call_id_owned(),
            vec![DownloadItem {
                url: spec.url.clone(),
                asset_kind: AssetKind::Mod,
                dest_path: dest_path.to_owned(),
                hash: spec.primary_hash.clone(),
                expected_size: spec.expected_size,
                allow_mirrors: false,
            }],
            ctx.cancel.clone(),
        )
        .await;
    if let Err(err) = res {
        let _ = tokio::fs::remove_file(dest_path).await;
        return Err(err);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn commit_downloaded_asset(
    ctx: &Invocation<'_>,
    data_root: &Path,
    instance_id: &str,
    clone_id: Option<&str>,
    kind: PlayerAssetKind,
    spec: ResolvedModDownload,
    tmp_zip: &Path,
    target: TargetConfig,
) -> DmcResult<ModMutationResult> {
    let db = Arc::clone(ctx.core().db()?);
    let tmp = tmp_zip.to_owned();
    if let Some(cid) = clone_id {
        clones::validate_clone_id(cid)?;
        let guard = ctx
            .core()
            .instance_locks()
            .acquire_for_clone(cid, &db)
            .await?;
        let data_root = data_root.to_owned();
        let (instance_id, cid) = (instance_id.to_owned(), cid.to_owned());
        return tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let actual_sha256 = spec.verify(&tmp)?;
            let clone_root = clones::clone_root_for_instance(&data_root, &instance_id, &cid)?;
            clones::bisect::require_inactive(&clone_root)?;
            let (cfg, fingerprint) = read_clone_config(&clone_root, &instance_id)?;
            target.verify(&fingerprint)?;
            install_clone_file(
                &clone_root,
                asset_rel(kind, &spec.file_name)?,
                &tmp,
                &actual_sha256,
                cfg.mutation_rev,
            )
        })
        .await
        .map_err(|err| DmcError::internal(format!("副本安装资源任务失败：{err}")))?;
    }

    let guard = ctx
        .core()
        .instance_locks()
        .acquire_for_write(instance_id, &db)
        .await?;
    let core = ctx.core().clone();
    let (snapshots, trash) = (ctx.core().snapshot_manager(), ctx.core().trash_store()?);
    let instance_id = instance_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let actual_sha256 = spec.verify(&tmp)?;
        let (bound, _, fingerprint) = core.bind_instance(&instance_id)?;
        target.verify(&fingerprint)?;
        install_verified_asset_file_bound(
            &bound,
            &instance_id,
            Some(&target.fingerprint),
            kind,
            &spec.file_name,
            &tmp,
            &actual_sha256,
            &snapshots,
            &trash,
            &db,
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("安装资源写事务失败：{err}")))?
}
