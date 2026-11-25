//! 原版 Minecraft（`VanillaLoader`）官方版本清单拉取与按平台 `rules` 过滤的启动配置生成。
//!
//! 直接对接 Mojang `version_manifest_v2.json` 与单版本 `<mc_version>.json`，生成标准
//! `LoaderProfilePatch` 供下载引擎与命令行拼装器消费。

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{default_http_client, fetch_text_cancellable};
use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostPlatform;
use crate::mc::manifest::{
    maven_coord_to_rel_path, RuleContext, VersionJson, VersionManifestV2,
    MOJANG_LIBRARIES_BASE_URL, MOJANG_VERSION_MANIFEST_V2_URL,
};
use crate::net::NetClient;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

/// Mojang 官方原版加载器实现，负责拉取 `version_manifest_v2.json` 并解析版本详情。
#[derive(Debug, Clone)]
pub struct VanillaLoader {
    client: reqwest::Client,
    manifest_url: String,
}

impl VanillaLoader {
    /// 使用默认 HTTP 客户端与 Mojang 官方清单地址构造原版加载器。
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            manifest_url: MOJANG_VERSION_MANIFEST_V2_URL.to_string(),
        }
    }

    /// 复用全局 `NetClient`（继承代理、超时与 DoH 配置）构造原版加载器。
    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self {
            client: net_client.http().clone(),
            manifest_url: MOJANG_VERSION_MANIFEST_V2_URL.to_string(),
        }
    }

    /// 使用自定义 HTTP 客户端与清单 URL 构造加载器（便于镜像切源或本地 Mock 测试）。
    pub fn with_manifest_url(client: reqwest::Client, manifest_url: impl Into<String>) -> Self {
        Self {
            client,
            manifest_url: manifest_url.into(),
        }
    }

    /// 拉取并反序列化 Mojang 全量版本目录（`version_manifest_v2.json`）。
    pub async fn fetch_manifest(&self, cancel: &CancellationToken) -> DmcResult<VersionManifestV2> {
        let body = fetch_text_cancellable(&self.client, &self.manifest_url, cancel).await?;
        serde_json::from_str(&body).map_err(DmcError::from)
    }

    /// 拉取指定 Minecraft 版本 ID 对应的详细配置 JSON（`<mc_version>.json`）。
    pub async fn fetch_version_json(
        &self,
        mc_version: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<VersionJson> {
        let manifest = self.fetch_manifest(cancel).await?;
        let entry = manifest.find_version(mc_version).ok_or_else(|| {
            DmcError::not_found(format!(
                "Minecraft version '{mc_version}' not found in Mojang manifest"
            ))
        })?;
        let body = fetch_text_cancellable(&self.client, &entry.url, cancel).await?;
        serde_json::from_str(&body).map_err(DmcError::from)
    }
}

impl Default for VanillaLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModLoader for VanillaLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Vanilla
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let manifest = self.fetch_manifest(&cancel).await?;
        let mut versions = Vec::new();
        for entry in manifest.versions {
            if !mc_version.is_empty() && entry.id != mc_version {
                continue;
            }
            versions.push(LoaderVersion {
                version: entry.id.clone(),
                mc_version: entry.id,
                stable: entry.version_type == "release",
                released_at: Some(entry.release_time),
            });
        }
        Ok(versions)
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        let version = self.fetch_version_json(&req.mc_version, &cancel).await?;
        let rule_ctx = RuleContext::for_platform(HostPlatform::current());
        let mut libraries = Vec::new();

        for lib in version.active_libraries(&rule_ctx) {
            match &lib.downloads {
                Some(downloads) => {
                    if let Some(ref artifact) = downloads.artifact {
                        let rel = match &artifact.path {
                            Some(p) if !p.is_empty() => p.clone(),
                            _ => maven_coord_to_rel_path(&lib.name)?,
                        };
                        libraries.push(LoaderLibrary {
                            name: lib.name.clone(),
                            path: req.pool_dir.join("libraries").join(rel),
                            url: Some(artifact.url.clone()),
                            sha1: Some(artifact.sha1.clone()),
                            size: Some(artifact.size),
                        });
                    } else if downloads.classifiers.is_empty() && lib.natives.is_empty() {
                        // 跳过纯原生库（仅含 `classifiers`/`natives`），避免为无主 JAR 的原生条目拼出 404 Maven 链接。
                        let rel = maven_coord_to_rel_path(&lib.name)?;
                        let base = lib
                            .url
                            .as_deref()
                            .unwrap_or(MOJANG_LIBRARIES_BASE_URL)
                            .trim_end_matches('/');
                        libraries.push(LoaderLibrary {
                            name: lib.name.clone(),
                            path: req.pool_dir.join("libraries").join(&rel),
                            url: Some(format!("{base}/{rel}")),
                            sha1: None,
                            size: None,
                        });
                    }
                }
                None => {
                    let rel = maven_coord_to_rel_path(&lib.name)?;
                    let base = lib
                        .url
                        .as_deref()
                        .unwrap_or(MOJANG_LIBRARIES_BASE_URL)
                        .trim_end_matches('/');
                    libraries.push(LoaderLibrary {
                        name: lib.name.clone(),
                        path: req.pool_dir.join("libraries").join(&rel),
                        url: Some(format!("{base}/{rel}")),
                        sha1: None,
                        size: None,
                    });
                }
            }
        }

        Ok(LoaderProfilePatch {
            loader: LoaderKind::Vanilla,
            loader_version: version.id,
            main_class: version.main_class,
            libraries,
            extra_jvm_args: Vec::new(),
            extra_game_args: Vec::new(),
            recommended_companion_mods: Vec::new(),
        })
    }
}
