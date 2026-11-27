//! Forge 加载器的推荐版本发现、官方安装包元数据读取与启动补丁生成。

use std::cmp::Reverse;
use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::{NetClient, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{LoaderInstallRequest, LoaderKind, LoaderProfilePatch, LoaderVersion};

#[path = "forge_profile.rs"]
mod profile;
/// 解析已下载的 Forge 启动配置与安装器资料。
pub(super) use profile::{parse_profile, read_installer_profile};

/// Forge 官方推荐及最新版本清单地址。
pub const FORGE_PROMOTIONS_URL: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
/// Forge 官方 Maven 仓库根地址。
pub const FORGE_MAVEN_BASE_URL: &str = "https://maven.minecraftforge.net";

const FORGE_MAVEN_PATH: &str = "net/minecraftforge/forge";
const MAX_PROFILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_INSTALLER_BYTES: usize = 32 * 1024 * 1024;

/// 通过 Forge 官方推荐清单与 Maven 仓库生成启动补丁的加载器。
#[derive(Clone)]
pub struct ForgeLoader {
    client: reqwest::Client,
    promotions_url: String,
    maven_base_url: String,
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
        }
    }
    /// 覆盖推荐清单 URL，供独立镜像和测试使用。
    pub fn with_promotions_url(mut self, promotions_url: impl Into<String>) -> Self {
        self.promotions_url = promotions_url.into();
        self
    }
    /// 拉取完整 Forge `promotions_slim.json` 原文，供上层跨 MC 版本共享缓存并本地解析。
    pub async fn fetch_promotions_json(&self, cancel: &CancellationToken) -> DmcResult<String> {
        let bytes = self
            .fetch(&self.promotions_url, MAX_PROFILE_BYTES, cancel)
            .await?
            .ok_or_else(|| DmcError::not_found("Forge promotions were not found"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    async fn fetch(
        &self,
        url: &str,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<Vec<u8>>> {
        let fetch = async {
            let mut response = self
                .client
                .get(url)
                .timeout(DEFAULT_REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|_| DmcError::network("Forge metadata request failed"))?;
            match response.status() {
                reqwest::StatusCode::NOT_FOUND => return Ok(None),
                status if !status.is_success() => {
                    return Err(DmcError::network("Forge metadata HTTP error"))
                }
                _ => {}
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
    let prefix = format!("{mc_version}-");
    validate_version_segment(mc_version).is_ok()
        && raw_version
            .strip_prefix(&prefix)
            .is_some_and(valid_forge_version)
}

fn valid_forge_version(version: &str) -> bool {
    validate_version_segment(version).is_ok() && forge_version_key(version).0.len() >= 3
}

/// 校验裸 Forge 版本号：允许无后缀、非三段式标签（如 `-rc1`）或与目标 MC 一致的后缀（如 `10.13.4.1614-1.7.10`），
/// 仍严格拒绝夹带其他 MC 前缀的跨版本坐标（如 `1.20.2-48.0.0`）。
fn valid_bare_forge_version(mc_version: &str, version: &str) -> bool {
    let sfx = forge_version_key(version).1;
    valid_forge_version(version)
        && (sfx.is_empty() || sfx == mc_version || !valid_forge_version(sfx))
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
    versions.sort_by_cached_key(|entry| Reverse(forge_version_key(&entry.version).0));
    Ok(versions)
}

fn forge_version_key(version: &str) -> (Vec<u32>, &str) {
    let (core, suffix) = version.split_once('-').unwrap_or((version, ""));
    let numbers = core.split('.').map(str::parse);
    (
        numbers.collect::<Result<_, _>>().unwrap_or_default(),
        suffix,
    )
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
        let primary = forge_maven_version(req)?;
        let suffix = format!("-{}", req.mc_version);
        let mut candidates = vec![primary.clone()];
        if !primary.ends_with(&suffix) {
            candidates.push(format!("{primary}{suffix}"));
        }
        let base = self.maven_base_url.trim_end_matches('/');
        for ver in candidates {
            let dir = format!("{base}/{FORGE_MAVEN_PATH}/{ver}");
            let profile_url = format!("{dir}/profile.json");
            if let Some(json) = self.fetch(&profile_url, MAX_PROFILE_BYTES, &cancel).await? {
                return Metadata::Profile(json).parse(req, &cancel).await;
            }
            let jar_url = format!("{dir}/forge-{ver}-installer.jar");
            if let Some(jar) = self.fetch(&jar_url, MAX_INSTALLER_BYTES, &cancel).await? {
                return Metadata::Installer(jar).parse(req, &cancel).await;
            }
        }
        Err(DmcError::not_found("Forge installer was not found"))
    }
}

enum Metadata {
    Profile(Vec<u8>),
    Installer(Vec<u8>),
}

impl Metadata {
    async fn parse(
        self,
        req: &LoaderInstallRequest,
        cancel: &CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        let req = req.clone();
        let parse = async move {
            tokio::task::spawn_blocking(move || {
                let json = match self {
                    Self::Profile(json) => json,
                    Self::Installer(jar) => read_installer_profile(&jar)?,
                };
                parse_profile(&req, &json)
            })
            .await
            .map_err(|err| DmcError::internal(format!("Forge profile parse task failed: {err}")))?
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DmcError::cancelled("Forge metadata request cancelled")),
            result = parse => result,
        }
    }
}

fn forge_maven_version(req: &LoaderInstallRequest) -> DmcResult<String> {
    let (mc, version) = (&req.mc_version, &req.loader_version);
    if forge_matches_mc_version(mc, version) {
        return Ok(version.clone());
    }
    // 允许经典版自带同 MC 后缀（如 `10.13.4.1614-1.7.10`），仍阻断跨 MC 前缀坐标。
    if validate_version_segment(mc).is_ok() && valid_bare_forge_version(mc, version) {
        return Ok(format!("{mc}-{version}"));
    }
    Err(DmcError::invalid_params("Invalid Forge version"))
}

#[cfg(test)]
#[path = "forge_tests.rs"]
mod tests;
