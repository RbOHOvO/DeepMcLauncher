//! NeoForge 模组加载器（`NeoForgeLoader`）：Maven 元数据解析、官方摘要验证缓存与 `version.json` 解析。
//!
//! 负责从 NeoForge Maven 仓库拉取可用版本并按两段/三段/新年份规则筛选，优先读取经官方摘要校验的共享池缓存
//! 或拉取 `neoforge-<ver>-installer.jar`（强验官方 `.sha256`/`.sha1`）提取依赖库与启动参数（兼容 20.x–26.x）。

use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use super::forge_profile::read_installer_profile;
use super::forge_profile::{parse_profile_for, MAX_INSTALLER_BYTES, MAX_PROFILE_BYTES};
use super::installer_cache::{
    cache_installer_bytes_verified, try_resolve_cached_installer,
    verify_installer_bytes_and_profile,
};
use super::installer_verify::{
    fetch_maven_artifact_digest, trusted_official_maven_base, ResolvedLoaderPatch,
};
use super::{default_http_client, fetch_text_cancellable};
use crate::error::{DmcError, DmcResult};
use crate::net::{NetClient, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{LoaderInstallRequest, LoaderKind, LoaderProfilePatch, LoaderVersion};

/// NeoForge 官方 Maven Releases 仓库根地址。
pub const NEOFORGE_MAVEN_BASE_URL: &str = "https://maven.neoforged.net/releases";

const NEOFORGE_MAVEN_PATH: &str = "net/neoforged/neoforge";
const INSTALLER_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// 返回指定 NeoForge 版本安装器在共享池 `libraries/` 下的相对路径。
pub(crate) fn neoforge_installer_rel_path(loader_version: &str) -> DmcResult<String> {
    validate_version_segment(loader_version)?;
    Ok(format!(
        "{NEOFORGE_MAVEN_PATH}/{loader_version}/neoforge-{loader_version}-installer.jar"
    ))
}

/// 返回指定 NeoForge 版本官方安装器 JAR 下载地址。
pub(crate) fn neoforge_installer_url(loader_version: &str) -> DmcResult<String> {
    let rel = neoforge_installer_rel_path(loader_version)?;
    Ok(format!("{NEOFORGE_MAVEN_BASE_URL}/{rel}"))
}

/// 基于 NeoForge Maven 元数据与官方安装器 `version.json` 的 NeoForge 模组加载器实现。
#[derive(Debug, Clone)]
pub struct NeoForgeLoader {
    client: reqwest::Client,
    maven_base_url: String,
    official_maven_base_url: Option<String>,
}

impl NeoForgeLoader {
    /// 使用默认 HTTP 客户端与 NeoForge 官方 Maven 地址构造加载器。
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
            official_maven_base_url: None,
        }
    }

    /// 复用全局 `NetClient`（继承代理、超时与 DoH 配置）构造 NeoForge 加载器。
    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self {
            client: net_client.http().clone(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
            official_maven_base_url: None,
        }
    }

    /// 使用自定义 HTTP 客户端与 Maven 根地址构造加载器（用于镜像切换或单测 Mock）。
    pub fn with_base_url(client: reqwest::Client, maven_base_url: impl Into<String>) -> Self {
        Self {
            client,
            maven_base_url: maven_base_url.into(),
            official_maven_base_url: None,
        }
    }

    /// 显式指定用于查询安装器 `.sha256`/`.sha1` 摘要的官方 Maven 根地址（供镜像防篡改单测使用）。
    pub fn with_official_base_url(mut self, official_url: impl Into<String>) -> Self {
        self.official_maven_base_url = Some(official_url.into());
        self
    }

    /// 拉取完整 `maven-metadata.xml` 中的全部 NeoForge 版本号，供上层跨 MC 版本复用过滤。
    pub async fn fetch_all_versions(&self, cancel: &CancellationToken) -> DmcResult<Vec<String>> {
        let base = self.maven_base_url.trim_end_matches('/');
        let url = format!("{base}/{NEOFORGE_MAVEN_PATH}/maven-metadata.xml");
        let xml = fetch_text_cancellable(&self.client, &url, cancel).await?;
        Ok(parse_maven_metadata_versions(&xml))
    }

    /// 解析 NeoForge 启动补丁并返回实际经官方摘要验证通过的安装器路径（覆盖缓存命中与回退下载分支）。
    /// 解析 NeoForge 启动补丁并返回已验真安装器路径（默认优先命中本地已验真 SHA-256 凭据，支持完全离线与纯镜像启动）。
    pub async fn install_profile_with_installer(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ResolvedLoaderPatch> {
        self.install_profile_with_installer_options(req, false, cancel)
            .await
    }

    /// 解析 NeoForge 启动补丁：`force_online_reverify = true` 时强制联官方 Maven 复核本地缓存摘要。
    pub async fn install_profile_with_installer_options(
        &self,
        req: &LoaderInstallRequest,
        force_online_reverify: bool,
        cancel: CancellationToken,
    ) -> DmcResult<ResolvedLoaderPatch> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("NeoForge install_profile cancelled"));
        }
        validate_version_segment(&req.mc_version)?;
        let rel = neoforge_installer_rel_path(&req.loader_version)?;
        let official_base = self.official_maven_base_url.clone().unwrap_or_else(|| {
            trusted_official_maven_base(&self.maven_base_url, NEOFORGE_MAVEN_BASE_URL)
        });
        let off_base = official_base.trim_end_matches('/');
        let cache_dest = req.pool_dir.join("libraries").join(&rel);

        if let Some((cached_path, json)) = try_resolve_cached_installer(
            &self.client,
            &req.pool_dir,
            off_base,
            &rel,
            force_online_reverify,
            &cancel,
        )
        .await?
        {
            let patch = parse_neoforge_json_blocking(req, json, &cancel).await?;
            return Ok(ResolvedLoaderPatch {
                patch,
                verified_installer_path: Some(cached_path),
            });
        }

        let ver = &req.loader_version;
        let official_profile_url = format!("{off_base}/{NEOFORGE_MAVEN_PATH}/{ver}/profile.json");
        if let Some(json) = self
            .fetch_optional_bytes(
                &official_profile_url,
                MAX_PROFILE_BYTES,
                DEFAULT_REQUEST_TIMEOUT,
                &cancel,
            )
            .await?
        {
            let patch = parse_neoforge_json_blocking(req, json, &cancel).await?;
            return Ok(ResolvedLoaderPatch {
                patch,
                verified_installer_path: None,
            });
        }

        let expected_hash = fetch_maven_artifact_digest(&self.client, off_base, &rel, &cancel)
            .await?
            .ok_or_else(|| DmcError::not_found("NeoForge official installer digest not found"))?;

        let base = self.maven_base_url.trim_end_matches('/');
        let mirror_url = format!("{base}/{rel}");
        let official_jar_url = format!("{off_base}/{rel}");
        let mut verified = None;
        let mut last_mismatch = None;
        if let Some(jar) = self
            .fetch_optional_bytes(
                &mirror_url,
                MAX_INSTALLER_BYTES,
                INSTALLER_DOWNLOAD_TIMEOUT,
                &cancel,
            )
            .await?
        {
            match verify_installer_bytes_and_profile(&jar, &expected_hash) {
                Ok((json, sha256)) => verified = Some((jar, json, sha256)),
                Err(err) => last_mismatch = Some(err),
            }
        }
        if verified.is_none() && base != off_base {
            if let Some(jar) = self
                .fetch_optional_bytes(
                    &official_jar_url,
                    MAX_INSTALLER_BYTES,
                    INSTALLER_DOWNLOAD_TIMEOUT,
                    &cancel,
                )
                .await?
            {
                let (json, sha256) = verify_installer_bytes_and_profile(&jar, &expected_hash)?;
                verified = Some((jar, json, sha256));
            }
        }
        let Some((jar, profile_json, actual_sha256)) = verified else {
            return Err(last_mismatch
                .unwrap_or_else(|| DmcError::not_found("NeoForge installer was not found")));
        };
        let patch = parse_neoforge_json_blocking(req, profile_json, &cancel).await?;
        let cached =
            cache_installer_bytes_verified(&req.pool_dir, &rel, &cache_dest, &jar, &actual_sha256)
                .then_some(cache_dest);
        Ok(ResolvedLoaderPatch {
            patch,
            verified_installer_path: cached,
        })
    }

    async fn fetch_optional_bytes(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<Vec<u8>>> {
        let fetch = async {
            let mut resp = self
                .client
                .get(url)
                .timeout(timeout)
                .send()
                .await
                .map_err(|_| DmcError::network("NeoForge metadata request failed"))?;
            match resp.status() {
                reqwest::StatusCode::NOT_FOUND => return Ok(None),
                status if !status.is_success() => {
                    return Err(DmcError::network(format!(
                        "NeoForge metadata returned HTTP {}",
                        status.as_u16()
                    )));
                }
                _ => {}
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|_| DmcError::network("Reading NeoForge metadata failed"))?
            {
                if chunk.len() > max_bytes - bytes.len() {
                    return Err(DmcError::invalid_params("Oversized NeoForge metadata"));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some(bytes))
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DmcError::cancelled("NeoForge metadata request cancelled")),
            result = fetch => result,
        }
    }
}

/// 将完整 NeoForge Maven 版本号列表按目标 MC 版本过滤并转为降序 `LoaderVersion`。
pub fn filter_neoforge_versions(all_versions: &[String], mc_version: &str) -> Vec<LoaderVersion> {
    let mut list: Vec<LoaderVersion> = all_versions
        .iter()
        .filter(|ver| neoforge_matches_mc_version(ver, mc_version))
        .map(|ver| {
            let lower = ver.to_ascii_lowercase();
            let stable = !lower.contains("beta") && !lower.contains("alpha");
            LoaderVersion {
                version: ver.clone(),
                mc_version: mc_version.to_string(),
                stable,
                released_at: None,
            }
        })
        .collect();
    list.reverse();
    list
}

impl Default for NeoForgeLoader {
    fn default() -> Self {
        Self::new()
    }
}

/// 从 Maven `maven-metadata.xml` 中顺序提取所有 `<version>...</version>` 版本号文本。
pub fn parse_maven_metadata_versions(xml: &str) -> Vec<String> {
    let mut versions = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<version>") {
        let after_start = &rest[start + "<version>".len()..];
        let Some(end) = after_start.find("</version>") else {
            break;
        };
        let ver = after_start[..end].trim();
        if !ver.is_empty() {
            versions.push(ver.to_string());
        }
        rest = &after_start[end + "</version>".len()..];
    }
    versions
}

/// 判断 NeoForge 版本号是否匹配目标 Minecraft 版本。
pub fn neoforge_matches_mc_version(neoforge_version: &str, mc_version: &str) -> bool {
    let trimmed = mc_version.trim();
    if trimmed.is_empty() {
        return true;
    }
    let expected_prefix = if let Some(stripped) = trimmed.strip_prefix("1.") {
        if stripped.contains('.') {
            format!("{stripped}.")
        } else {
            format!("{stripped}.0.")
        }
    } else {
        format!("{trimmed}.")
    };
    neoforge_version.starts_with(&expected_prefix)
}

#[async_trait]
impl ModLoader for NeoForgeLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::NeoForge
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let all = self.fetch_all_versions(&cancel).await?;
        Ok(filter_neoforge_versions(&all, mc_version))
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

async fn parse_neoforge_json_blocking(
    req: &LoaderInstallRequest,
    json: Vec<u8>,
    cancel: &CancellationToken,
) -> DmcResult<LoaderProfilePatch> {
    let req = req.clone();
    let parse = async move {
        tokio::task::spawn_blocking(move || {
            parse_profile_for(LoaderKind::NeoForge, NEOFORGE_MAVEN_BASE_URL, &req, &json)
        })
        .await
        .map_err(|err| DmcError::internal(format!("NeoForge profile parse task failed: {err}")))?
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DmcError::cancelled("NeoForge install_profile cancelled")),
        res = parse => res,
    }
}

#[cfg(test)]
#[path = "neoforge_tests.rs"]
mod tests;
