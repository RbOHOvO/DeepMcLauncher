//! MC 版本目录、模组加载器版本与实例核心共享池安装指令处理器。
//!
//! 严格复用 `MirrorRegistry`（热切源兜底）与 `MultiSourceDownloader`（自动广播 100ms 进度批次），
//! 将 Java 运行时与脚本导出、Modrinth 市场与单包事务安装分拆至同级职责子模块。

#[path = "handlers_install_content.rs"]
mod content_ops;
#[path = "handlers_import.rs"]
mod import_ops;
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

use std::time::Duration;

use serde_json::{json, Value};
use ulid::Ulid;

use crate::app::meta_cache::MetaCache;
use crate::java::HostPlatform;
use crate::mc::{
    filter_neoforge_versions, parse_forge_promotions_versions, FabricLoader, ForgeLoader,
    NeoForgeLoader, QuiltLoader, RuleContext, SharedPool, VanillaLoader, VersionManifestV2,
    FABRIC_META_BASE_URL, FORGE_MAVEN_BASE_URL, MOJANG_VERSION_MANIFEST_V2_URL,
    NEOFORGE_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::storage::locks::validate_version_segment;
use crate::types::{
    AssetKind, InstanceConfig, LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch,
    LoaderVersion,
};
use crate::{DmcResult, ModLoader};

use super::schema::result;
use super::schema_gui::{InstallInstanceParams, ListLoaderVersions, ListMcVersions};
use super::{check_cancel, Invocation};
use mirror_select::with_mc_mirror;
use pool_metadata::load_asset_index;

const MANIFEST_CACHE_TTL: Duration = Duration::from_secs(600);
const LOADER_CACHE_TTL: Duration = Duration::from_secs(600);

/// 市场查询与单包模组安装命令。
pub(super) use content_ops::{get_project, install_mod, list_project_versions};
/// 本地整合包导入命令。
pub(super) use import_ops::import_instance;
/// Java 管理及启动脚本命令。
pub(super) use java_ops::{install_java, match_java, mc_export_script};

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
            let key = format!("loader_raw:forge:{scope}");
            let core_fetch = core.clone();
            let raw_json: String = core
                .meta_cache()
                .get_or_fetch_json(
                    core.db_opt(),
                    &key,
                    LOADER_CACHE_TTL,
                    p.force_refresh,
                    &ctx.cancel,
                    |body: &String| !body.is_empty(),
                    move |leader_cancel| async move {
                        let http = core_fetch.net_client().current_http();
                        let bmcl = DEFAULT_BMCLAPI_BASE_URL.trim_end_matches('/');
                        with_mc_mirror(core_fetch.mirrors(), &leader_cancel, |snap| {
                            let base = if snap.mirror.id() == "bmclapi" {
                                format!("{bmcl}/maven")
                            } else {
                                FORGE_MAVEN_BASE_URL.to_owned()
                            };
                            let loader = ForgeLoader::with_base_url(http.clone(), base);
                            let cancel = leader_cancel.clone();
                            Some(async move { loader.fetch_promotions_json(&cancel).await })
                        })
                        .await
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
    let instance = ctx.core().load_instance(&p.instance_id)?;
    let game = &instance.game;
    validate_version_segment(&game.mc_version)?;
    let pool = SharedPool::from_data_root(&ctx.core().paths()?.data_root);
    ensure_mc_mirror(ctx.core().mirrors())?;
    let version = load_or_download_version_json(&ctx, &pool, &game.mc_version).await?;
    let asset_index = load_asset_index(&ctx, &pool, &version).await?;
    let (extra_libs, companion_mods, _) = resolve_loader_patch(&ctx, &instance, &pool).await?;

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

/// 解析当前游戏加载器所需的补丁与伴生模组。
pub(in crate::commands) async fn resolve_loader_patch(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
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
        // 四种内置加载器仅解析元数据，实际 JVM 由启动或脚本导出阶段匹配。
        java_path: None,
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
