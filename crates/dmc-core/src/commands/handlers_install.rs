//! MC 版本目录、模组加载器版本与实例核心共享池安装指令处理器。
//!
//! 严格复用 `MirrorRegistry`（热切源兜底）与 `MultiSourceDownloader`（自动广播 100ms 进度批次），
//! 将 Java 运行时与脚本导出、Modrinth 市场与单包事务安装分拆至同级职责子模块。

#[path = "handlers_install_content.rs"]
mod content_ops;
#[path = "handlers_java.rs"]
mod java_ops;
#[path = "mirror_select.rs"]
mod mirror_select;
#[path = "pool_metadata.rs"]
mod pool_metadata;

/// 检查当前 Minecraft 下载源状态。
pub(super) use mirror_select::ensure_mc_mirror;
/// 读取或下载已校验的游戏版本详情清单。
pub(super) use pool_metadata::{load_or_download_version_json, read_cached_version};

use std::path::PathBuf;

use serde_json::{json, Value};
use ulid::Ulid;

use crate::java::HostPlatform;
use crate::mc::{
    FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader, RuleContext, SharedPool, VanillaLoader,
    VersionJson, VersionManifestV2, FABRIC_META_BASE_URL, FORGE_MAVEN_BASE_URL,
    MOJANG_VERSION_MANIFEST_V2_URL, NEOFORGE_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::storage::locks::validate_version_segment;
use crate::types::{
    AssetKind, InstanceConfig, JavaMode, LoaderInstallRequest, LoaderKind, LoaderLibrary,
    LoaderProfilePatch, LoaderVersion,
};
use crate::{DmcResult, ModLoader};

use super::schema::result;
use super::schema_gui::{InstallInstanceParams, ListLoaderVersions, ListMcVersions};
use super::{check_cancel, Invocation};
use mirror_select::with_mc_mirror;
use pool_metadata::load_asset_index;

/// 市场查询与单包模组安装命令。
pub(super) use content_ops::{get_project, install_mod, list_project_versions};
/// Java 管理及启动脚本命令。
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

    let http = ctx.core().net_client().current_http();
    let mc_version = &p.mc_version;
    let cancel = &ctx.cancel;
    let versions = with_mc_mirror(ctx.core().mirrors(), cancel, |snap| {
        let loader = select_loader(p.loader, &http, snap.mirror.id())?;
        Some(async move { loader.list_versions(mc_version, cancel.clone()).await })
    })
    .await?;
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
    ensure_mc_mirror(ctx.core().mirrors())?;
    let version = load_or_download_version_json(&ctx, &pool, &game.mc_version).await?;
    let asset_index = load_asset_index(&ctx, &pool, &version).await?;
    let (extra_libs, companion_mods, _) =
        resolve_loader_patch(&ctx, &instance, &pool, &version).await?;

    let mut missing = pool
        .collect_missing_files_async(
            version.clone(),
            extra_libs,
            asset_index.filter(|_| p.download_assets),
            RuleContext::for_platform(HostPlatform::current()),
            false,
        )
        .await?;
    // 索引只能经由清单读取、校验和发布流程写入。
    missing.retain(|file| file.asset_kind != AssetKind::Manifest);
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

async fn fetch_manifest_with_mirrors(ctx: &Invocation<'_>) -> DmcResult<VersionManifestV2> {
    let http = ctx.core().net_client().current_http();
    let cancel = &ctx.cancel;
    with_mc_mirror(ctx.core().mirrors(), cancel, |snap| {
        let url = snap
            .mirror
            .rewrite_url(MOJANG_VERSION_MANIFEST_V2_URL, AssetKind::Manifest)?;
        let loader = VanillaLoader::with_manifest_url(http.clone(), url);
        Some(async move { loader.fetch_manifest(cancel).await })
    })
    .await
}

/// 解析当前游戏加载器所需的补丁与伴生模组。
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
    let http = ctx.core().net_client().current_http();
    let req = LoaderInstallRequest {
        mc_version: game.mc_version.clone(),
        loader_version: game.loader_version.clone(),
        pool_dir: pool.pool_root().to_owned(),
        java_path: resolve_loader_java(ctx, instance, version).await,
    };
    let cancel = &ctx.cancel;
    let req = &req;
    let patch = with_mc_mirror(ctx.core().mirrors(), cancel, |snap| {
        let loader = select_loader(game.loader, &http, snap.mirror.id())?;
        Some(async move { loader.install_profile(req, cancel.clone()).await })
    })
    .await?;
    for library in &patch.libraries {
        pool.loader_library_path(&library.path)?;
    }
    Ok((
        patch.libraries.clone(),
        patch.recommended_companion_mods.clone(),
        Some(patch),
    ))
}

fn select_loader(
    kind: LoaderKind,
    http: &reqwest::Client,
    mirror: &str,
) -> Option<Box<dyn ModLoader>> {
    let use_bmclapi = mirror == "bmclapi";
    if use_bmclapi && kind == LoaderKind::Quilt {
        return None;
    }
    Some(build_loader(kind, http.clone(), use_bmclapi))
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

/// 推导加载器安装器可以使用的本地 Java 路径。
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
