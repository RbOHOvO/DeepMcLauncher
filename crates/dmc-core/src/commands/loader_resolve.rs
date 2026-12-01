//! 模组加载器启动补丁解析与经官方摘要验证的安装器路径关联。

use std::path::PathBuf;

use crate::commands::{check_cancel, Invocation};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::mc::loaders::{
    installer_cache::read_verified_profile_offline, parse_verified_profile, patch_cache,
    ResolvedLoaderPatch,
};
use crate::mc::{
    FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader, SharedPool, FABRIC_META_BASE_URL,
    FORGE_MAVEN_BASE_URL, NEOFORGE_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
use crate::net::DEFAULT_BMCLAPI_BASE_URL;
use crate::storage::locks::validate_version_segment;
use crate::types::{
    InstanceConfig, LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch,
};
use crate::ModLoader;

use super::loader_install::fetch_verified_installer;
use super::mirror_select::{repair_missing, with_mc_mirror};

/// 解析当前游戏加载器所需的补丁与伴生模组（仅供纯脚本预览/导出使用，不要求后处理安装器）。
pub(in crate::commands) async fn resolve_loader_patch(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
) -> DmcResult<(Vec<LoaderLibrary>, Vec<String>, Option<LoaderProfilePatch>)> {
    let game = &instance.game;
    if game.loader == LoaderKind::Vanilla {
        return Ok((Vec::new(), Vec::new(), None));
    }
    let patch = resolve_profile(ctx, instance, pool, false).await?;
    for library in &patch.libraries {
        pool.loader_library_path(&library.path)?;
    }
    Ok((
        patch.libraries.clone(),
        patch.recommended_companion_mods.clone(),
        Some(patch),
    ))
}

fn install_request(instance: &InstanceConfig, pool: &SharedPool) -> LoaderInstallRequest {
    LoaderInstallRequest {
        mc_version: instance.game.mc_version.clone(),
        loader_version: instance.game.loader_version.clone(),
        pool_dir: pool.pool_root().to_owned(),
        java_path: None,
    }
}

async fn resolve_profile(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
    force_online_reverify: bool,
) -> DmcResult<LoaderProfilePatch> {
    let game = &instance.game;
    let cacheable = matches!(game.loader, LoaderKind::Fabric | LoaderKind::Quilt);
    if cacheable && !force_online_reverify {
        if let Some(cached) =
            patch_cache::read(pool, &game.mc_version, game.loader, &game.loader_version).await?
        {
            return Ok(cached);
        }
    }
    let http = ctx.core().net_client().current_http();
    let req = install_request(instance, pool);
    let req = &req;
    let cancel = &ctx.cancel;
    let component = format!(
        "{} {} 加载器补丁（Minecraft {}）",
        game.loader, game.loader_version, game.mc_version
    );
    let patch = repair_missing(
        ctx.core().mirrors(),
        &component,
        with_mc_mirror(ctx.core().mirrors(), cancel, |snap| {
            let loader: Box<dyn ModLoader> = match game.loader {
                LoaderKind::Fabric => {
                    let base = snap
                        .mirror
                        .rewrite_url(FABRIC_META_BASE_URL, crate::types::AssetKind::Manifest)?;
                    Box::new(FabricLoader::with_base_url(http.clone(), base, false))
                }
                LoaderKind::Quilt => {
                    let base = snap
                        .mirror
                        .rewrite_url(QUILT_META_BASE_URL, crate::types::AssetKind::Manifest)?;
                    Box::new(QuiltLoader::with_base_url(http.clone(), base))
                }
                _ => select_loader(game.loader, &http, snap.mirror.id())?,
            };
            Some(async move { loader.install_profile(req, cancel.clone()).await })
        }),
    )
    .await?;
    if cacheable {
        patch_cache::write(pool, &game.mc_version, &patch).await?;
    }
    Ok(patch)
}

/// 安装、校验、切换加载器和启动共用的解析路径。Forge 系列始终向后处理阶段返回已验真安装器。
pub(in crate::commands) async fn resolve_loader_patch_with_installer(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
    force_online_reverify: bool,
) -> DmcResult<(
    Vec<LoaderLibrary>,
    Vec<String>,
    Option<LoaderProfilePatch>,
    Option<PathBuf>,
)> {
    check_cancel(&ctx.cancel)?;
    let game = &instance.game;
    if game.loader == LoaderKind::Vanilla {
        return Ok((Vec::new(), Vec::new(), None, None));
    }
    validate_version_segment(&game.mc_version)?;
    validate_version_segment(&game.loader_version)?;
    let (patch, installer) = if matches!(game.loader, LoaderKind::Forge | LoaderKind::NeoForge) {
        let (patch, installer) =
            resolve_installer_profile(ctx, instance, pool, force_online_reverify).await?;
        (patch, Some(installer))
    } else {
        (
            resolve_profile(ctx, instance, pool, force_online_reverify).await?,
            None,
        )
    };
    check_cancel(&ctx.cancel)?;
    Ok((
        patch.libraries.clone(),
        patch.recommended_companion_mods.clone(),
        Some(patch),
        installer,
    ))
}

async fn resolve_installer_profile(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
    force_online_reverify: bool,
) -> DmcResult<(LoaderProfilePatch, PathBuf)> {
    let game = &instance.game;
    if !force_online_reverify {
        let cached =
            patch_cache::read(pool, &game.mc_version, game.loader, &game.loader_version).await?;
        if let Some((path, json)) = read_verified_profile_offline(
            pool.pool_root(),
            game.loader,
            &game.mc_version,
            &game.loader_version,
        )
        .await?
        {
            // 安装器可能同号重发；从受信任字节按当前平台重新评估规则。
            let patch =
                parse_verified_profile(game.loader, &install_request(instance, pool), json).await?;
            if cached.as_ref() != Some(&patch) {
                patch_cache::write(pool, &game.mc_version, &patch).await?;
            }
            return Ok((patch, path));
        }
    }

    let component = format!(
        "{} {} 已验真安装器（Minecraft {}）",
        game.loader, game.loader_version, game.mc_version
    );
    let (patch, path) = repair_missing(
        ctx.core().mirrors(),
        &component,
        fetch_installer_profile(ctx, instance, pool, force_online_reverify),
    )
    .await?;
    patch_cache::write(pool, &game.mc_version, &patch).await?;
    Ok((patch, path))
}

async fn fetch_installer_profile(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    pool: &SharedPool,
    force_online_reverify: bool,
) -> DmcResult<(LoaderProfilePatch, PathBuf)> {
    let req = install_request(instance, pool);
    let kind = instance.game.loader;
    let prefetch_error = match fetch_verified_installer(ctx, instance, pool).await {
        Ok(Some((path, json))) => {
            return Ok((parse_verified_profile(kind, &req, json).await?, path));
        }
        Ok(None) => None,
        Err(err)
            if matches!(
                err.code,
                ErrorCode::Cancelled | ErrorCode::PausedNoMirror | ErrorCode::HashMismatch
            ) =>
        {
            return Err(err);
        }
        Err(err) => Some(err),
    };

    let http = ctx.core().net_client().current_http();
    let req = &req;
    let cancel = &ctx.cancel;
    let resolved = with_mc_mirror(ctx.core().mirrors(), cancel, |snap| {
        let official_base = match kind {
            LoaderKind::Forge => FORGE_MAVEN_BASE_URL,
            LoaderKind::NeoForge => NEOFORGE_MAVEN_BASE_URL,
            _ => return None,
        };
        let base = snap
            .mirror
            .rewrite_url(official_base, crate::types::AssetKind::Library)?;
        let http = http.clone();
        Some(async move {
            if kind == LoaderKind::Forge {
                ForgeLoader::with_base_url(http, base)
                    .install_profile_with_installer_options(
                        req,
                        force_online_reverify,
                        cancel.clone(),
                    )
                    .await
            } else {
                NeoForgeLoader::with_base_url(http, base)
                    .install_profile_with_installer_options(
                        req,
                        force_online_reverify,
                        cancel.clone(),
                    )
                    .await
            }
        })
    })
    .await?;
    match resolved {
        ResolvedLoaderPatch {
            patch,
            verified_installer_path: Some(path),
        } => Ok((patch, path)),
        _ => Err(prefetch_error.unwrap_or_else(|| {
            DmcError::not_found(format!(
                "缺少经官方摘要验证的 {kind} 安装器，无法运行安装处理器。"
            ))
        })),
    }
}

fn maven_base_for_mirror(mirror_id: &str, official_base: &str) -> String {
    if mirror_id == "bmclapi" {
        format!("{}/maven", DEFAULT_BMCLAPI_BASE_URL.trim_end_matches('/'))
    } else {
        official_base.to_owned()
    }
}

pub(super) fn select_loader(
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
            maven_base_for_mirror(
                if use_bmclapi { "bmclapi" } else { "mojang" },
                NEOFORGE_MAVEN_BASE_URL,
            ),
        )),
        LoaderKind::Forge => Box::new(ForgeLoader::with_base_url(
            http,
            maven_base_for_mirror(
                if use_bmclapi { "bmclapi" } else { "mojang" },
                FORGE_MAVEN_BASE_URL,
            ),
        )),
        LoaderKind::Quilt => Box::new(QuiltLoader::with_base_url(http, QUILT_META_BASE_URL)),
    }
}
