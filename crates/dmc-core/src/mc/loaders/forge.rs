//! Forge 加载器的推荐版本发现、官方摘要强校验安装包缓存与启动补丁生成。

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::{NetClient, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{LoaderInstallRequest, LoaderKind, LoaderProfilePatch, LoaderVersion};

#[cfg(test)]
pub(super) use super::forge_profile::{parse_profile, read_installer_profile};
use super::forge_profile::{ForgeMetadataSource, MAX_INSTALLER_BYTES, MAX_PROFILE_BYTES};
pub(crate) use super::installer_cache::forge_installer_candidates;
use super::installer_cache::{
    cache_installer_bytes_verified, try_resolve_cached_installer,
    verify_installer_bytes_and_profile,
};
use super::installer_verify::{
    fetch_maven_artifact_digest, trusted_official_maven_base, ResolvedLoaderPatch,
};

/// Forge 官方推荐及最新版本清单地址。
pub const FORGE_PROMOTIONS_URL: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
/// Forge 官方 Maven 仓库根地址。
pub const FORGE_MAVEN_BASE_URL: &str = "https://maven.minecraftforge.net";

pub(super) const FORGE_MAVEN_PATH: &str = "net/minecraftforge/forge";
const INSTALLER_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// 通过 Forge 官方推荐清单与 Maven 仓库生成启动补丁的加载器。
#[derive(Clone)]
pub struct ForgeLoader {
    client: reqwest::Client,
    promotions_url: String,
    maven_base_url: String,
    official_maven_base_url: Option<String>,
}

impl ForgeLoader {
    /// 使用默认 HTTP 客户端及 Forge 官方端点构造加载器。
    pub fn new() -> Self {
        Self::from_net_client(&NetClient::default())
    }
    /// 复用当前网络客户端的代理、超时和 DoH 设置。
    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self::with_base_url(net_client.http().clone(), FORGE_MAVEN_BASE_URL)
    }
    /// 指定 HTTP 客户端和 Forge Maven 根地址。
    pub fn with_base_url(client: reqwest::Client, maven_base_url: impl Into<String>) -> Self {
        let maven_base_url = maven_base_url.into();
        let base = maven_base_url.trim_end_matches('/');
        let promotions_url = if base == FORGE_MAVEN_BASE_URL {
            FORGE_PROMOTIONS_URL.to_owned()
        } else {
            format!("{base}/{FORGE_MAVEN_PATH}/promotions_slim.json")
        };
        Self {
            client,
            promotions_url,
            maven_base_url,
            official_maven_base_url: None,
        }
    }
    /// 覆盖推荐清单 URL，供独立镜像和测试使用。
    pub fn with_promotions_url(mut self, promotions_url: impl Into<String>) -> Self {
        self.promotions_url = promotions_url.into();
        self
    }
    /// 显式指定用于查询安装器 `.sha256`/`.sha1` 摘要的官方 Maven 根地址（供镜像防篡改单测使用）。
    pub fn with_official_base_url(mut self, official_url: impl Into<String>) -> Self {
        self.official_maven_base_url = Some(official_url.into());
        self
    }
    /// 拉取完整 Forge `promotions_slim.json` 原文，供上层跨 MC 版本共享缓存并本地解析。
    pub async fn fetch_promotions_json(&self, cancel: &CancellationToken) -> DmcResult<String> {
        let bytes = self
            .fetch(
                &self.promotions_url,
                MAX_PROFILE_BYTES,
                DEFAULT_REQUEST_TIMEOUT,
                cancel,
            )
            .await?
            .ok_or_else(|| DmcError::not_found("Forge promotions were not found"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// 解析 Forge 启动补丁并返回已验真安装器路径（默认优先命中本地已验真 SHA-256 凭据，支持完全离线与纯镜像启动）。
    pub async fn install_profile_with_installer(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ResolvedLoaderPatch> {
        self.install_profile_with_installer_options(req, false, cancel)
            .await
    }

    /// 解析 Forge 启动补丁：`force_online_reverify = true` 时强制联官方 Maven 复核本地缓存摘要。
    pub async fn install_profile_with_installer_options(
        &self,
        req: &LoaderInstallRequest,
        force_online_reverify: bool,
        cancel: CancellationToken,
    ) -> DmcResult<ResolvedLoaderPatch> {
        let candidates = forge_installer_candidates(&req.mc_version, &req.loader_version)?;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Forge metadata request cancelled"));
        }
        let official_base = self.official_maven_base_url.clone().unwrap_or_else(|| {
            trusted_official_maven_base(&self.maven_base_url, FORGE_MAVEN_BASE_URL)
        });

        for (_, rel, _) in &candidates {
            if let Some((cached_path, json)) = try_resolve_cached_installer(
                &self.client,
                &req.pool_dir,
                &official_base,
                rel,
                force_online_reverify,
                &cancel,
            )
            .await?
            {
                let patch = ForgeMetadataSource::Profile(json)
                    .parse(req, &cancel)
                    .await?;
                return Ok(ResolvedLoaderPatch {
                    patch,
                    verified_installer_path: Some(cached_path),
                });
            }
        }

        let base = self.maven_base_url.trim_end_matches('/');
        let off_base = official_base.trim_end_matches('/');
        for (ver, _, _) in &candidates {
            let official_profile_url = format!("{off_base}/{FORGE_MAVEN_PATH}/{ver}/profile.json");
            if let Some(json) = self
                .fetch(
                    &official_profile_url,
                    MAX_PROFILE_BYTES,
                    DEFAULT_REQUEST_TIMEOUT,
                    &cancel,
                )
                .await?
            {
                let patch = ForgeMetadataSource::Profile(json)
                    .parse(req, &cancel)
                    .await?;
                return Ok(ResolvedLoaderPatch {
                    patch,
                    verified_installer_path: None,
                });
            }
        }

        let mut last_mismatch = None;
        for (_, rel, _) in candidates {
            let Some(expected_hash) =
                fetch_maven_artifact_digest(&self.client, off_base, &rel, &cancel).await?
            else {
                continue;
            };
            // Try the configured source first, then the official Maven if it is distinct.
            for source in std::iter::once(base).chain((base != off_base).then_some(off_base)) {
                let url = format!("{source}/{rel}");
                let Some(jar) = self
                    .fetch(
                        &url,
                        MAX_INSTALLER_BYTES,
                        INSTALLER_DOWNLOAD_TIMEOUT,
                        &cancel,
                    )
                    .await?
                else {
                    continue;
                };
                let (profile_json, actual_sha256) =
                    match verify_installer_bytes_and_profile(&jar, &expected_hash) {
                        Ok(verified) => verified,
                        Err(err) if source == base => {
                            last_mismatch = Some(err);
                            continue;
                        }
                        Err(err) => return Err(err),
                    };
                let cache_dest = req.pool_dir.join("libraries").join(&rel);
                let patch = ForgeMetadataSource::Profile(profile_json)
                    .parse(req, &cancel)
                    .await?;
                let cached = cache_installer_bytes_verified(
                    &req.pool_dir,
                    &rel,
                    &cache_dest,
                    &jar,
                    &actual_sha256,
                )
                .then_some(cache_dest);
                return Ok(ResolvedLoaderPatch {
                    patch,
                    verified_installer_path: cached,
                });
            }
        }
        Err(last_mismatch.unwrap_or_else(|| DmcError::not_found("Forge installer was not found")))
    }

    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<Vec<u8>>> {
        let fetch = async {
            let mut response = self
                .client
                .get(url)
                .timeout(timeout)
                .send()
                .await
                .map_err(|_| DmcError::network("Forge metadata request failed"))?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !response.status().is_success() {
                return Err(DmcError::network("Forge metadata HTTP error"));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| DmcError::network("Reading Forge metadata failed"))?
            {
                if chunk.len() > max_bytes - bytes.len() {
                    return Err(DmcError::invalid_params("Oversized Forge metadata"));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(bytes))
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DmcError::cancelled("Forge metadata request cancelled")),
            result = fetch => result,
        }
    }
}

impl Default for ForgeLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct Promotions {
    promos: BTreeMap<String, String>,
}

/// 判断带 Minecraft 前缀的完整 Forge Maven 版本是否与目标游戏版本精确匹配。
pub fn forge_matches_mc_version(mc_version: &str, raw_version: &str) -> bool {
    validate_version_segment(mc_version).is_ok()
        && raw_version
            .strip_prefix(mc_version)
            .and_then(|suffix| suffix.strip_prefix('-'))
            .is_some_and(valid_forge_version)
}

fn valid_forge_version(version: &str) -> bool {
    let mut parts = forge_version_numbers(version);
    validate_version_segment(version).is_ok()
        && parts.clone().nth(2).is_some()
        && parts.all(|part| part.is_some())
}

/// 校验裸 Forge 版本号：允许无后缀、非三段式标签（如 `-rc1`）或与目标 MC 一致的后缀（如 `10.13.4.1614-1.7.10`）。
fn valid_bare_forge_version(mc_version: &str, version: &str) -> bool {
    valid_forge_version(version)
        && version.split_once('-').is_none_or(|(_, suffix)| {
            suffix.is_empty() || suffix == mc_version || !valid_forge_version(suffix)
        })
}

/// 解析 Forge 推荐清单，按数字版本降序返回去重后的推荐及最新构建。
pub fn parse_forge_promotions_versions(
    mc_version: &str,
    json_text: &str,
) -> DmcResult<Vec<LoaderVersion>> {
    let promotions: Promotions = serde_json::from_str(json_text)
        .map_err(|_| DmcError::invalid_params("Invalid Forge promotions JSON"))?;
    let prefix = format!("{mc_version}-");
    let mut versions: Vec<LoaderVersion> = Vec::with_capacity(2);
    for (promotion, stable) in [("recommended", true), ("latest", false)] {
        let Some(raw) = promotions.promos.get(&format!("{prefix}{promotion}")) else {
            continue;
        };
        let version = raw.strip_prefix(&prefix).unwrap_or(raw);
        let valid = (version == raw && valid_bare_forge_version(mc_version, version))
            || (version != raw && valid_forge_version(version));
        if !valid {
            return Err(DmcError::invalid_params("Invalid Forge promotion version"));
        }
        if versions.first().is_some_and(|e| e.version == version) {
            continue;
        }
        versions.push(LoaderVersion {
            version: version.to_owned(),
            mc_version: mc_version.to_owned(),
            stable,
            released_at: None,
        });
    }
    versions
        .sort_by(|a, b| forge_version_numbers(&b.version).cmp(forge_version_numbers(&a.version)));
    Ok(versions)
}

fn forge_version_numbers(version: &str) -> impl Iterator<Item = Option<u32>> + Clone + '_ {
    let core = version.split_once('-').map_or(version, |(core, _)| core);
    core.split('.').map(|part| part.parse().ok())
}

#[async_trait]
impl ModLoader for ForgeLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Forge
    }
    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let json = self.fetch_promotions_json(&cancel).await?;
        parse_forge_promotions_versions(mc_version, &json)
    }
    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        self.install_profile_with_installer(req, cancel)
            .await
            .map(|res| res.patch)
    }
}

pub(super) fn forge_maven_version(mc: &str, version: &str) -> DmcResult<String> {
    if forge_matches_mc_version(mc, version) {
        return Ok(version.to_owned());
    }
    if validate_version_segment(mc).is_ok() && valid_bare_forge_version(mc, version) {
        return Ok(format!("{mc}-{version}"));
    }
    Err(DmcError::invalid_params("Invalid Forge version"))
}

#[cfg(test)]
use ForgeMetadataSource as Metadata;
#[cfg(test)]
#[path = "forge_tests.rs"]
mod tests;
