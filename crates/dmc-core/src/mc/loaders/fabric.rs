//! Fabric 模组加载器（`FabricLoader`）：对接 Fabric Meta v2 API 并附带 `fabric-api` 推荐前置提示。
//!
//! 通过 `/v2/versions/loader/<mc>` 查询可用加载器版本，通过 `/profile/json` 生成标准启动补丁。

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{
    canonical_maven_url, default_http_client, fetch_text_cancellable, StandardProfileJson,
};
use crate::error::DmcResult;
use crate::mc::manifest::maven_coord_to_rel_path;
use crate::net::NetClient;
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

/// Fabric 官方 Meta v2 API 根地址。
pub const FABRIC_META_BASE_URL: &str = "https://meta.fabricmc.net";
/// Fabric 官方 Maven 依赖库根地址。
pub const FABRIC_MAVEN_BASE_URL: &str = "https://maven.fabricmc.net";

#[derive(Debug, Deserialize)]
struct FabricLoaderListEntry {
    loader: FabricLoaderMeta,
}

#[derive(Debug, Deserialize)]
struct FabricLoaderMeta {
    version: String,
    #[serde(default)]
    stable: bool,
}

/// 基于 Fabric Meta v2 API（`/v2/versions/loader/<mc>`）的 Fabric 模组加载器实现。
#[derive(Debug, Clone)]
pub struct FabricLoader {
    client: reqwest::Client,
    meta_base_url: String,
    /// 为 `true` 时会在安装补丁的 `recommended_companion_mods` 中附带 `"fabric-api"` 供一键顺带安装。
    pub include_fabric_api: bool,
}

impl FabricLoader {
    /// 使用默认 HTTP 客户端与 Fabric 官方 Meta 地址构造加载器（默认推荐附装 `fabric-api`）。
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            meta_base_url: FABRIC_META_BASE_URL.to_string(),
            include_fabric_api: true,
        }
    }

    /// 复用全局 `NetClient` 构造 Fabric 加载器，并指定是否推荐伴随安装 `fabric-api`。
    pub fn from_net_client(net_client: &NetClient, include_fabric_api: bool) -> Self {
        Self {
            client: net_client.http().clone(),
            meta_base_url: FABRIC_META_BASE_URL.to_string(),
            include_fabric_api,
        }
    }

    /// 使用自定义 HTTP 客户端与 Meta 根地址构造加载器（用于镜像切换或单测 Mock）。
    pub fn with_base_url(
        client: reqwest::Client,
        meta_base_url: impl Into<String>,
        include_fabric_api: bool,
    ) -> Self {
        Self {
            client,
            meta_base_url: meta_base_url.into(),
            include_fabric_api,
        }
    }
}

impl Default for FabricLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModLoader for FabricLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Fabric
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        validate_version_segment(mc_version)?;
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!("{base}/v2/versions/loader/{mc_version}");
        let body = fetch_text_cancellable(&self.client, &url, &cancel).await?;
        let entries: Vec<FabricLoaderListEntry> = serde_json::from_str(&body)?;

        Ok(entries
            .into_iter()
            .map(|e| LoaderVersion {
                version: e.loader.version,
                mc_version: mc_version.to_string(),
                stable: e.loader.stable,
                released_at: None,
            })
            .collect())
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        validate_version_segment(&req.mc_version)?;
        validate_version_segment(&req.loader_version)?;
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!(
            "{base}/v2/versions/loader/{}/{}/profile/json",
            req.mc_version, req.loader_version
        );
        let body = fetch_text_cancellable(&self.client, &url, &cancel).await?;
        let profile: StandardProfileJson = serde_json::from_str(&body)?;

        let mut libraries = Vec::with_capacity(profile.libraries.len());
        for lib in profile.libraries {
            let rel = maven_coord_to_rel_path(&lib.name)?;
            let maven_base = lib
                .url
                .as_deref()
                .unwrap_or(FABRIC_MAVEN_BASE_URL)
                .trim_end_matches('/');
            libraries.push(LoaderLibrary {
                name: lib.name,
                path: req.pool_dir.join("libraries").join(&rel),
                url: Some(canonical_maven_url(
                    &format!("{maven_base}/{rel}"),
                    FABRIC_MAVEN_BASE_URL,
                    &rel,
                )),
                sha1: lib.sha1,
                size: lib.size,
            });
        }

        let (extra_jvm_args, extra_game_args) = match profile.arguments {
            Some(args) => (args.jvm, args.game),
            None => (Vec::new(), Vec::new()),
        };

        let recommended_companion_mods = if self.include_fabric_api {
            vec!["fabric-api".to_string()]
        } else {
            Vec::new()
        };

        Ok(LoaderProfilePatch {
            loader: LoaderKind::Fabric,
            loader_version: req.loader_version.clone(),
            main_class: profile.main_class,
            libraries,
            extra_jvm_args,
            extra_game_args,
            recommended_companion_mods,
        })
    }
}
