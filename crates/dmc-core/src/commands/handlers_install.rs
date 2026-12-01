//! MC 版本目录、模组加载器版本与实例核心共享池安装指令处理器。
//!
//! 严格复用 `MirrorRegistry`（热切源兜底）与 `MultiSourceDownloader`（自动广播 100ms 进度批次），
//! 将 Java 运行时与脚本导出、Modrinth 市场与单包事务安装分拆至同级职责子模块。

#[path = "handlers_install_content.rs"]
mod content_ops;
#[path = "handlers_export.rs"]
mod export_ops;
#[path = "handlers_import.rs"]
mod import_ops;
#[path = "handlers_java.rs"]
mod java_ops;
#[path = "handlers_loader_change.rs"]
mod loader_change_ops;
#[path = "loader_install.rs"]
mod loader_install;
#[path = "loader_resolve.rs"]
mod loader_resolve;
#[path = "mirror_select.rs"]
mod mirror_select;
#[path = "pool_metadata.rs"]
mod pool_metadata;

/// 下载缺失库并执行 Forge / NeoForge 安装器处理器。
pub(super) use loader_install::download_core_and_run_processors;
/// 解析加载器补丁与已验证安装器路径。
pub(in crate::commands) use loader_resolve::{
    resolve_loader_patch, resolve_loader_patch_with_installer,
};
/// 检查当前 Minecraft 下载源状态。
use mirror_select::ensure_mc_mirror;
/// 读取或下载已校验的游戏版本详情清单。
pub(super) use pool_metadata::{
    load_asset_index, load_launch_version, load_or_download_version_json,
};

use std::time::Duration;

use serde_json::{json, Value};

use crate::app::meta_cache::MetaCache;
use crate::mc::{
    filter_neoforge_versions, parse_forge_promotions_versions, ForgeLoader, NeoForgeLoader,
    SharedPool, VanillaLoader, VersionManifestV2, FORGE_MAVEN_BASE_URL,
    MOJANG_VERSION_MANIFEST_V2_URL, NEOFORGE_MAVEN_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::storage::locks::validate_version_segment;
use crate::types::{AssetKind, LoaderKind, LoaderVersion};
use crate::DmcResult;

use super::schema::result;
use super::schema_gui::{InstallInstanceParams, ListLoaderVersions, ListMcVersions};
use super::{check_cancel, Invocation};
use loader_resolve::select_loader;
use mirror_select::with_mc_mirror;

const MANIFEST_CACHE_TTL: Duration = Duration::from_secs(600);
const LOADER_CACHE_TTL: Duration = Duration::from_secs(600);

/// 市场查询与单包模组/资源安装命令。
pub(super) use content_ops::{
    get_project, install_content, install_mod, list_project_versions, verify_downloaded_hashes,
};
/// 正式实例导出整合包命令。
pub(super) use export_ops::export_instance;
/// 本地整合包导入与失败回滚辅助。
pub(super) use import_ops::{import_instance, import_instance_authorized, rollback_failed_import};
/// Java 管理及启动脚本命令。
pub(super) use java_ops::{install_java, match_java, mc_export_script};
/// 已安装版本原地变更加载器命令。
pub(super) use loader_change_ops::mc_change_loader;

/// 拉取 Mojang 版本清单（遵循当前镜像优先级，带二级缓存与单飞合并，镜像全关时仍守住 `PAUSED_NO_MIRROR`）。
pub(super) async fn mc_list_versions(ctx: Invocation<'_>, p: ListMcVersions) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let mut manifest = fetch_manifest_with_mirrors_opts(&ctx, p.force_refresh).await?;
    if !p.include_snapshots {
        manifest.versions.retain(|v| v.version_type == "release");
    }
    result(manifest)
}

/// 校验版本号段后拉取对应加载器可用版本列表：
/// - `NeoForge` / `Forge` 全量索引跨 MC 版本复用，切换任意游戏版本 0ms 零额外网络请求；
/// - `Fabric` / `Quilt` 按版本二级缓存与单飞合并；`Vanilla` 直接复用已缓存清单。
pub(super) async fn mc_list_loader_versions(
    ctx: Invocation<'_>,
    p: ListLoaderVersions,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_version_segment(&p.mc_version)?;
    ensure_mc_mirror(ctx.core().mirrors())?;
    let core = ctx.core().clone();
    let scope = MetaCache::mirror_scope(core.mirrors());

    match p.loader {
        LoaderKind::Vanilla => {
            let manifest = fetch_manifest_with_mirrors_opts(&ctx, p.force_refresh).await?;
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
            result(versions)
        }
        LoaderKind::NeoForge => {
            let key = format!("loader_raw:neoforge:{scope}");
            let core_fetch = core.clone();
            let all_versions: Vec<String> = core
                .meta_cache()
                .get_or_fetch_json(
                    core.db_opt(),
                    &key,
                    LOADER_CACHE_TTL,
                    p.force_refresh,
                    &ctx.cancel,
                    |list: &Vec<String>| !list.is_empty(),
                    move |leader_cancel| async move {
                        let http = core_fetch.net_client().current_http();
                        let bmcl = DEFAULT_BMCLAPI_BASE_URL.trim_end_matches('/');
                        with_mc_mirror(core_fetch.mirrors(), &leader_cancel, |snap| {
                            let base = if snap.mirror.id() == "bmclapi" {
                                format!("{bmcl}/maven")
                            } else {
                                NEOFORGE_MAVEN_BASE_URL.to_owned()
                            };
                            let loader = NeoForgeLoader::with_base_url(http.clone(), base);
                            let cancel = leader_cancel.clone();
                            Some(async move { loader.fetch_all_versions(&cancel).await })
                        })
                        .await
                    },
                )
                .await?;
            result(filter_neoforge_versions(&all_versions, &p.mc_version))
        }
        LoaderKind::Forge => {
            let key = "loader_raw:forge:official";
            let core_fetch = core.clone();
            let raw_json: String = core
                .meta_cache()
                .get_or_fetch_json(
                    core.db_opt(),
                    key,
                    LOADER_CACHE_TTL,
                    p.force_refresh,
                    &ctx.cancel,
                    |body: &String| !body.is_empty(),
                    move |leader_cancel| async move {
                        let http = core_fetch.net_client().current_http();
                        let loader = ForgeLoader::with_base_url(http, FORGE_MAVEN_BASE_URL);
                        loader.fetch_promotions_json(&leader_cancel).await
                    },
                )
                .await?;
            result(parse_forge_promotions_versions(&p.mc_version, &raw_json)?)
        }
        LoaderKind::Fabric | LoaderKind::Quilt => {
            let key_scope = if p.loader == LoaderKind::Quilt {
                "official"
            } else {
                scope.as_str()
            };
            let key = format!("loader_list:{}:{}:{key_scope}", p.loader, p.mc_version);
            let core_fetch = core.clone();
            let mc_version = p.mc_version.clone();
            let loader_kind = p.loader;
            let versions: Vec<LoaderVersion> = core
                .meta_cache()
                .get_or_fetch_json(
                    core.db_opt(),
                    &key,
                    LOADER_CACHE_TTL,
                    p.force_refresh,
                    &ctx.cancel,
                    |_| true,
                    move |leader_cancel| async move {
                        let http = core_fetch.net_client().current_http();
                        with_mc_mirror(core_fetch.mirrors(), &leader_cancel, |snap| {
                            let loader = select_loader(loader_kind, &http, snap.mirror.id())?;
                            let mc = mc_version.clone();
                            let cancel = leader_cancel.clone();
                            Some(async move { loader.list_versions(&mc, cancel).await })
                        })
                        .await
                    },
                )
                .await?;
            result(versions)
        }
    }
}

/// 校验并下载实例缺失的原版核心、加载器补丁、依赖库与资源索引至共享池，返回安装摘要与推荐伴生 Mod。
pub(super) async fn mc_install_instance(
    ctx: Invocation<'_>,
    p: InstallInstanceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let _install_guard = ctx.core().begin_instance_install(&p.instance_id)?;
    mc_install_instance_inner(ctx, p).await
}

/// 在调用方已持有单实例安装守卫时执行核心与加载器安装（供 `mc.install_instance` 与 `instance.import` 复用）。
pub(super) async fn mc_install_instance_inner(
    ctx: Invocation<'_>,
    p: InstallInstanceParams,
) -> DmcResult<Value> {
    mc_install_instance_with_label(ctx, p, "mc.install_instance").await
}

/// 同 `mc_install_instance_inner`，允许自定义任务中心进度标签（如 `mc.change_loader` / `mc.verify_instance`）。
pub(super) async fn mc_install_instance_with_label(
    ctx: Invocation<'_>,
    p: InstallInstanceParams,
    progress_label: &str,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let (instance, inst_fp) = ctx
        .core()
        .load_instance_with_fingerprint_async(&p.instance_id)
        .await?;
    let game = &instance.game;
    validate_version_segment(&game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    ensure_mc_mirror(ctx.core().mirrors())?;
    let version = load_or_download_version_json(&ctx, &pool, &game.mc_version).await?;
    let asset_index = load_asset_index(&ctx, &pool, &version).await?;
    let force_online_reverify = progress_label == "mc.verify_instance";
    let (extra_libs, companion_mods, _, installer_path) =
        resolve_loader_patch_with_installer(&ctx, &instance, &pool, force_online_reverify).await?;

    let (downloaded_files, downloaded_bytes) = download_core_and_run_processors(
        &ctx,
        &instance,
        &inst_fp,
        false,
        &version,
        &pool,
        extra_libs,
        asset_index.filter(|_| p.download_assets),
        installer_path,
        progress_label,
    )
    .await?;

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
    fetch_manifest_with_mirrors_opts(ctx, false).await
}

async fn fetch_manifest_with_mirrors_opts(
    ctx: &Invocation<'_>,
    force_refresh: bool,
) -> DmcResult<VersionManifestV2> {
    let core = ctx.core().clone();
    ensure_mc_mirror(core.mirrors())?;
    let scope = MetaCache::mirror_scope(core.mirrors());
    let key = format!("mc_manifest:{scope}");
    let core_fetch = core.clone();
    core.meta_cache()
        .get_or_fetch_json(
            core.db_opt(),
            &key,
            MANIFEST_CACHE_TTL,
            force_refresh,
            &ctx.cancel,
            |manifest: &VersionManifestV2| !manifest.versions.is_empty(),
            move |leader_cancel| async move {
                let http = core_fetch.net_client().current_http();
                with_mc_mirror(core_fetch.mirrors(), &leader_cancel, |snap| {
                    let url = snap
                        .mirror
                        .rewrite_url(MOJANG_VERSION_MANIFEST_V2_URL, AssetKind::Manifest)?;
                    let loader = VanillaLoader::with_manifest_url(http.clone(), url);
                    let cancel = leader_cancel.clone();
                    Some(async move { loader.fetch_manifest(&cancel).await })
                })
                .await
            },
        )
        .await
}
