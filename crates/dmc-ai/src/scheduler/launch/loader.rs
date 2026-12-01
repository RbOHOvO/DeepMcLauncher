//! Resolve loader patches from the shared cache or a currently enabled download mirror.

use dmc_core::mc::loaders::{
    patch_cache, verify_cached_installer_offline, FabricLoader, ForgeLoader, NeoForgeLoader,
    QuiltLoader, FABRIC_META_BASE_URL, FORGE_MAVEN_BASE_URL, NEOFORGE_MAVEN_BASE_URL,
    QUILT_META_BASE_URL,
};
use dmc_core::mc::SharedPool;
use dmc_core::{
    AssetKind, DmcError, DmcResult, DownloadMirror, ErrorCode, GameSpec, LoaderInstallRequest,
    LoaderKind, LoaderProfilePatch, ModLoader,
};
use std::{collections::BTreeSet, path::Path};
use tokio_util::sync::CancellationToken;

use super::ToolBatchScheduler;

pub(super) fn validate_version_segment(value: &str) -> DmcResult<()> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || matches!(trimmed, "." | "..")
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(DmcError::invalid_params("无效的 Minecraft 或加载器版本号"));
    }
    Ok(())
}

fn loader_base_url_for_mirror(kind: LoaderKind, mirror: &dyn DownloadMirror) -> Option<String> {
    let (official, asset_kind) = match kind {
        LoaderKind::Vanilla => return None,
        LoaderKind::Fabric => (FABRIC_META_BASE_URL, AssetKind::LoaderMeta),
        LoaderKind::Forge => (FORGE_MAVEN_BASE_URL, AssetKind::Library),
        LoaderKind::NeoForge => (NEOFORGE_MAVEN_BASE_URL, AssetKind::Library),
        LoaderKind::Quilt => (QUILT_META_BASE_URL, AssetKind::LoaderMeta),
    };
    mirror.rewrite_url(official, asset_kind)
}

fn build_loader(http: reqwest::Client, kind: LoaderKind, base: String) -> Box<dyn ModLoader> {
    match kind {
        LoaderKind::Vanilla => unreachable!(),
        LoaderKind::Fabric => Box::new(FabricLoader::with_base_url(http, base, false)),
        LoaderKind::Forge => Box::new(ForgeLoader::with_base_url(http, base)),
        LoaderKind::NeoForge => Box::new(NeoForgeLoader::with_base_url(http, base)),
        LoaderKind::Quilt => Box::new(QuiltLoader::with_base_url(http, base)),
    }
}

impl ToolBatchScheduler {
    pub(super) async fn resolve_clone_loader_patch(
        &self,
        game: &GameSpec,
        pool: &SharedPool,
        java_path: &Path,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<LoaderProfilePatch>> {
        if game.loader == LoaderKind::Vanilla {
            return Ok(None);
        }
        validate_version_segment(&game.loader_version)?;
        if matches!(game.loader, LoaderKind::Fabric | LoaderKind::Quilt) {
            let cached = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("已取消副本加载器准备")),
                patch = patch_cache::read(pool, &game.mc_version, game.loader, &game.loader_version) => patch?,
            };
            if cached.is_some() {
                return Ok(cached);
            }
        }
        let req = LoaderInstallRequest {
            mc_version: game.mc_version.clone(),
            loader_version: game.loader_version.clone(),
            pool_dir: pool.pool_root().to_owned(),
            java_path: Some(java_path.to_owned()),
        };
        let http = self.core.net_client().current_http();
        // 优先命中本地已验真 SHA-256 凭据的 Forge / NeoForge 安装器缓存（0 网络、完全支持离线试跑）。
        if matches!(game.loader, LoaderKind::Forge | LoaderKind::NeoForge)
            && verify_cached_installer_offline(
                pool.pool_root(),
                game.loader,
                &game.mc_version,
                &game.loader_version,
            )
            .await?
            .is_some()
        {
            let resolved = match game.loader {
                LoaderKind::Forge => {
                    ForgeLoader::with_base_url(http.clone(), FORGE_MAVEN_BASE_URL)
                        .install_profile_with_installer_options(&req, false, cancel.clone())
                        .await?
                }
                LoaderKind::NeoForge => {
                    NeoForgeLoader::with_base_url(http.clone(), NEOFORGE_MAVEN_BASE_URL)
                        .install_profile_with_installer_options(&req, false, cancel.clone())
                        .await?
                }
                _ => unreachable!(),
            };
            return Ok(Some(resolved.patch));
        }

        self.install_from_mirrors(game.loader, http, &req, cancel)
            .await
    }

    async fn install_from_mirrors(
        &self,
        kind: LoaderKind,
        http: reqwest::Client,
        req: &LoaderInstallRequest,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<LoaderProfilePatch>> {
        let mirrors = self.core.mirrors();
        let mut last_error = None;
        let mut attempted = BTreeSet::new();
        while let Some(snap) = mirrors
            .active_snapshots()
            .into_iter()
            .find(|snapshot| attempted.insert(snapshot.mirror.id()))
        {
            let mirror_cancel = snap.cancel_token.clone();
            let Some(base) = loader_base_url_for_mirror(kind, snap.mirror.as_ref()) else {
                continue;
            };
            let loader = build_loader(http.clone(), kind, base);
            let attempt = cancel.child_token();
            let _cancel_attempt = attempt.clone().drop_guard();
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("已取消副本加载器准备")),
                () = mirror_cancel.cancelled() => continue,
                result = loader.install_profile(req, attempt) => result,
            };
            match result {
                Ok(patch) => return Ok(Some(patch)),
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => last_error = Some(error),
            }
        }
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("已取消副本加载器准备"));
        }
        if !mirrors.has_any_active_mirror()
            || !mirrors
                .active_snapshots()
                .iter()
                .any(|snap| loader_base_url_for_mirror(kind, snap.mirror.as_ref()).is_some())
        {
            return Err(DmcError::paused_no_mirror(
                "没有可为当前加载器提供元数据的已启用下载源。",
            ));
        }
        Err(last_error.unwrap_or_else(|| DmcError::network("当前下载源暂不可用，请重试。")))
    }
}

#[cfg(test)]
#[path = "../launch_cache_tests.rs"]
mod cache_tests;
