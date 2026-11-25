//! MC 版本目录、模组加载器版本与实例核心共享池安装指令处理器。
//!
//! 严格复用 `MirrorRegistry`（热切源兜底）与 `MultiSourceDownloader`（自动广播 100ms 进度批次），
//! 将 Java 运行时与脚本导出、Modrinth 市场与单包事务安装分拆至同级职责子模块。

#[path = "handlers_install_content.rs"]
mod content_ops;
#[path = "handlers_java.rs"]
mod java_ops;

use std::path::PathBuf;

use serde_json::{json, Value};
use ulid::Ulid;

use crate::java::HostPlatform;
use crate::mc::{
    verify_file_integrity, AssetIndexJson, FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader,
    RuleContext, SharedPool, VanillaLoader, VersionJson, VersionManifestV2, FABRIC_META_BASE_URL,
    FORGE_MAVEN_BASE_URL, MOJANG_VERSION_MANIFEST_V2_URL, NEOFORGE_MAVEN_BASE_URL,
    QUILT_META_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::storage::locks::validate_version_segment;
use crate::types::{
    AssetKind, DownloadItem, HashSpec, InstanceConfig, JavaMode, LoaderInstallRequest, LoaderKind,
    LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};
use crate::{DmcError, DmcResult, ErrorCode, ModLoader};

use super::schema::result;
use super::schema_gui::{InstallInstanceParams, ListLoaderVersions, ListMcVersions};
use super::{check_cancel, Invocation};

pub(super) use content_ops::{get_project, install_mod, list_project_versions};
pub(super) use java_ops::{install_java, match_java, mc_export_script};

/// 拉取 Mojang 版本清单（遵循当前镜像优先级并在镜像关闭或故障时自动回退下一可用源）。
pub(super) async fn mc_list_versions(ctx: Invocation<'_>, p: ListMcVersions) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let mut manifest = fetch_manifest_with_mirrors(&ctx).await?;
    if !p.include_snapshots {
        manifest.versions.retain(|v| v.version_type == "release");
    }
    result(manifest)
}

/// 校验版本号段后拉取对应加载器（Vanilla / Fabric / NeoForge / Forge / Quilt）可用版本列表。
pub(super) async fn mc_list_loader_versions(
    ctx: Invocation<'_>,
    p: ListLoaderVersions,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_version_segment(&p.mc_version)?;
    if p.loader == LoaderKind::Vanilla {
        let manifest = fetch_manifest_with_mirrors(&ctx).await?;
        let versions: Vec<LoaderVersion> = manifest
            .versions
            .into_iter()
            .filter(|entry| entry.id == p.mc_version)
            .map(|entry| LoaderVersion {
                version: entry.id.clone(),
                mc_version: entry.id,
                stable: entry.version_type == "release",
                released_at: Some(entry.release_time),
            })
            .collect();
        return result(versions);
    }

    let cfg = ctx.core().config_snapshot().await;
    let http = ctx.core().net_client().current_http();
    let use_bmclapi = cfg.mirrors.bmclapi.enabled && p.loader != LoaderKind::Quilt;
    let primary = build_loader(p.loader, http.clone(), use_bmclapi)
        .list_versions(&p.mc_version, ctx.cancel.clone())
        .await;
    let versions = match primary {
        Ok(list) => list,
        Err(err)
            if use_bmclapi && cfg.mirrors.mojang.enabled && err.code != ErrorCode::Cancelled =>
        {
            build_loader(p.loader, http, false)
                .list_versions(&p.mc_version, ctx.cancel.clone())
                .await?
        }
        Err(err) => return Err(err),
    };
    result(versions)
}

/// 校验并下载实例缺失的原版核心、加载器补丁、依赖库与资源索引至共享池，返回安装摘要与推荐伴生 Mod。
pub(super) async fn mc_install_instance(
    ctx: Invocation<'_>,
    p: InstallInstanceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let instance = ctx.core().load_instance(&p.instance_id)?;
    let game = &instance.game;
    validate_version_segment(&game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    let version = load_or_download_version_json(&ctx, &pool, &game.mc_version).await?;
    let (extra_libs, companion_mods, _) =
        resolve_loader_patch(&ctx, &instance, &pool, &version).await?;

    let asset_index = if let Some(ref idx_ref) = version.asset_index {
        let idx_path = pool.asset_index_path(&idx_ref.id);
        if !verify_file_integrity(&idx_path, Some(idx_ref.size), Some(&idx_ref.sha1), true) {
            ctx.core()
                .downloader()
                .download_one(
                    "asset_index",
                    DownloadItem {
                        url: idx_ref.url.clone(),
                        asset_kind: AssetKind::Manifest,
                        dest_path: idx_path.clone(),
                        hash: Some(HashSpec::Sha1(idx_ref.sha1.clone())),
                        expected_size: Some(idx_ref.size),
                        allow_mirrors: true,
                    },
                    ctx.cancel.clone(),
                )
                .await?;
        }
        if p.download_assets {
            let raw = tokio::fs::read(&idx_path).await?;
            Some(serde_json::from_slice::<AssetIndexJson>(&raw)?)
        } else {
            None
        }
    } else {
        None
    };

    let missing = pool
        .collect_missing_files_async(
            version.clone(),
            extra_libs,
            asset_index,
            RuleContext::for_platform(HostPlatform::current()),
            false,
        )
        .await?;
    let (downloaded_files, downloaded_bytes) = if missing.is_empty() {
        (0usize, 0u64)
    } else {
        let report = ctx
            .core()
            .downloader()
            .download_batch(
                format!("install_{}", Ulid::new()),
                "mc.install_instance",
                missing,
                ctx.cancel.clone(),
            )
            .await?;
        (report.completed_files, report.total_bytes)
    };

    Ok(json!({
        "instance_id": instance.id,
        "mc_version": game.mc_version,
        "loader": game.loader,
        "loader_version": game.loader_version,
        "required_java_major": version.required_java_major(),
        "downloaded_files": downloaded_files,
        "downloaded_bytes": downloaded_bytes,
        "recommended_companion_mods": companion_mods,
    }))
}

pub(in crate::commands) async fn fetch_manifest_with_mirrors(
    ctx: &Invocation<'_>,
) -> DmcResult<VersionManifestV2> {
    let snapshots = ctx.core().mirrors().active_snapshots();
    if snapshots.is_empty() {
        return Err(DmcError::network(
            "所有下载源均已禁用，请至少开启一个下载源。",
        ));
    }
    let http = ctx.core().net_client().current_http();
    let mut last_err = None;
    for snap in snapshots {
        let Some(url) = snap
            .mirror
            .rewrite_url(MOJANG_VERSION_MANIFEST_V2_URL, AssetKind::Manifest)
        else {
            continue;
        };
        let loader = VanillaLoader::with_manifest_url(http.clone(), url);
        let res = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Err(super::cancelled()),
            () = snap.cancel_token.cancelled() => {
                last_err = Some(DmcError::network("当前镜像源已关闭，正在回退下一源。"));
                continue;
            }
            out = loader.fetch_manifest(&ctx.cancel) => out,
        };
        match res {
            Ok(manifest) => return Ok(manifest),
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| DmcError::network("无法从任何可用下载源拉取版本清单。")))
}

pub(in crate::commands) async fn load_or_download_version_json(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    mc_version: &str,
) -> DmcResult<VersionJson> {
    let path = pool.version_json_path(mc_version);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        if let Ok(parsed) = serde_json::from_slice::<VersionJson>(&bytes) {
            if parsed.id == mc_version {
                return Ok(parsed);
            }
        }
    }
    let manifest = fetch_manifest_with_mirrors(ctx).await?;
    let entry = manifest.find_version(mc_version).ok_or_else(|| {
        DmcError::not_found(format!("未在版本清单中找到 Minecraft {mc_version}。"))
    })?;
    ctx.core()
        .downloader()
        .download_one(
            "version_json",
            DownloadItem {
                url: entry.url.clone(),
                asset_kind: AssetKind::Manifest,
                dest_path: path.clone(),
                hash: entry.sha1.clone().map(HashSpec::Sha1),
                expected_size: None,
                allow_mirrors: true,
            },
            ctx.cancel.clone(),
        )
        .await?;
    let bytes = tokio::fs::read(&path).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(in crate::commands) async fn resolve_loader_patch(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
    version: &VersionJson,
) -> DmcResult<(Vec<LoaderLibrary>, Vec<String>, Option<LoaderProfilePatch>)> {
    let game = &instance.game;
    if game.loader == LoaderKind::Vanilla {
        return Ok((Vec::new(), Vec::new(), None));
    }
    validate_version_segment(&game.loader_version)?;
    let cfg = ctx.core().config_snapshot().await;
    let http = ctx.core().net_client().current_http();
    let req = LoaderInstallRequest {
        mc_version: game.mc_version.clone(),
        loader_version: game.loader_version.clone(),
        pool_dir: pool.pool_root().to_owned(),
        java_path: resolve_loader_java(ctx, instance, version).await,
    };
    let use_bmclapi = cfg.mirrors.bmclapi.enabled && game.loader != LoaderKind::Quilt;
    let primary = build_loader(game.loader, http.clone(), use_bmclapi)
        .install_profile(&req, ctx.cancel.clone())
        .await;
    let patch = match primary {
        Ok(p) => p,
        Err(err)
            if use_bmclapi && cfg.mirrors.mojang.enabled && err.code != ErrorCode::Cancelled =>
        {
            build_loader(game.loader, http, false)
                .install_profile(&req, ctx.cancel.clone())
                .await?
        }
        Err(err) => return Err(err),
    };
    Ok((
        patch.libraries.clone(),
        patch.recommended_companion_mods.clone(),
        Some(patch),
    ))
}

fn build_loader(kind: LoaderKind, http: reqwest::Client, use_bmclapi: bool) -> Box<dyn ModLoader> {
    let bmcl = DEFAULT_BMCLAPI_BASE_URL.trim_end_matches('/');
    match kind {
        LoaderKind::Vanilla => unreachable!(),
        LoaderKind::Fabric => Box::new(FabricLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/fabric-meta")
            } else {
                FABRIC_META_BASE_URL.to_owned()
            },
            false,
        )),
        LoaderKind::NeoForge => Box::new(NeoForgeLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/maven")
            } else {
                NEOFORGE_MAVEN_BASE_URL.to_owned()
            },
        )),
        LoaderKind::Forge => Box::new(ForgeLoader::with_base_url(
            http,
            if use_bmclapi {
                format!("{bmcl}/maven")
            } else {
                FORGE_MAVEN_BASE_URL.to_owned()
            },
        )),
        LoaderKind::Quilt => Box::new(QuiltLoader::with_base_url(http, QUILT_META_BASE_URL)),
    }
}

pub(in crate::commands) async fn resolve_loader_java(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    version: &VersionJson,
) -> Option<PathBuf> {
    if instance.runtime.java_mode == JavaMode::Custom
        && !instance.runtime.java_path.trim().is_empty()
    {
        return Some(PathBuf::from(&instance.runtime.java_path));
    }
    let plan = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return None,
        res = ctx.core().match_java_for_mc(
            &instance.game.mc_version,
            version.required_java_major(),
            version.java_component(),
        ) => res.ok()?,
    };
    plan.existing_match.map(|j| j.path)
}
