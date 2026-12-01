//! Minecraft 模组加载器元数据拉取与安装补丁生成（一加载器一文件）。
//!
//! 为各加载器提供统一的取消感知 HTTP 文本拉取、脱敏错误封装及通用启动配置 JSON 反序列化模型。

/// Fabric 启动配置加载器。
pub mod fabric;
/// Forge 安装器及启动配置加载器。
pub mod forge;
/// Forge / NeoForge 共享安装器 ZIP 与 `version.json` 解析模块。
pub(super) mod forge_profile;
/// Forge / NeoForge 安装器本地已验真凭据缓存与离线复核。
pub mod installer_cache;
/// Forge / NeoForge `install_profile.json` 客户端处理器执行器。
pub mod installer_runner;
/// Forge / NeoForge 官方安装器摘要查询与完整性校验。
pub mod installer_verify;
/// NeoForge 启动配置加载器。
pub mod neoforge;
/// 已解析的加载器补丁共享池缓存。
pub mod patch_cache;
/// Quilt 启动配置加载器。
pub mod quilt;
/// 原版启动配置加载器。
pub mod vanilla;

#[cfg(test)]
mod m2_tests;
#[cfg(test)]
mod tests;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::{
    redact_url_for_diagnostics, sanitize_reqwest_error, NetClient, DEFAULT_REQUEST_TIMEOUT,
};

/// Fabric 加载器和官方元数据端点。
pub use fabric::{FabricLoader, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL};
/// Forge 加载器、版本匹配接口和官方端点。
pub use forge::{
    forge_matches_mc_version, parse_forge_promotions_versions, ForgeLoader, FORGE_MAVEN_BASE_URL,
    FORGE_PROMOTIONS_URL,
};
pub(crate) use forge_profile::parse_verified_profile;
/// 本地已验真安装器凭据与离线复核入口。
pub use installer_cache::{
    candidate_installer_rel_paths, record_verified_installer_sha256,
    verify_and_record_installer_archive, verify_and_record_installer_archive_sync,
    verify_cached_installer_offline,
};
/// 官方安装器摘要校验与带已验真安装器路径的加载器解析结果。
pub use installer_verify::{
    fetch_official_installer_spec, verify_installer_archive, verify_installer_archive_sync,
    verify_installer_bytes, ResolvedLoaderPatch, VerifiedInstallerSpec,
};
/// NeoForge 加载器、版本匹配接口和官方端点。
pub use neoforge::{
    filter_neoforge_versions, neoforge_matches_mc_version, parse_maven_metadata_versions,
    NeoForgeLoader, NEOFORGE_MAVEN_BASE_URL,
};
/// Quilt 加载器和官方元数据端点。
pub use quilt::{QuiltLoader, QUILT_MAVEN_BASE_URL, QUILT_META_BASE_URL};
/// 原版加载器。
pub use vanilla::VanillaLoader;

/// 返回由 [`NetClient::default`] 构造的标准 `reqwest::Client`（自带合规 `User-Agent`、连接超时与可选 DoH）。
pub(crate) fn default_http_client() -> reqwest::Client {
    NetClient::default().http().clone()
}

/// 带取消令牌与超时保护的文本拉取辅助函数；报错时统一经 `redact_url_for_diagnostics` / `sanitize_reqwest_error` 脱敏。
pub(crate) async fn fetch_text_cancellable(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> DmcResult<String> {
    let send_fut = client.get(url).timeout(DEFAULT_REQUEST_TIMEOUT).send();

    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(DmcError::cancelled(format!(
                "request cancelled: {}",
                redact_url_for_diagnostics(url)
            )));
        }
        res = send_fut => res.map_err(|err| sanitize_reqwest_error("Loader metadata GET failed", &err))?,
    };

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "GET {} returned HTTP {}",
            redact_url_for_diagnostics(url),
            resp.status().as_u16()
        )));
    }

    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            Err(DmcError::cancelled(format!(
                "response body cancelled: {}",
                redact_url_for_diagnostics(url)
            )))
        }
        res = resp.text() => res.map_err(|err| sanitize_reqwest_error("Reading loader metadata body failed", &err)),
    }
}

/// Fabric / Quilt / 预提取 NeoForge 共用的标准启动器 profile JSON 子集模型。
#[derive(Debug, Deserialize)]
pub(crate) struct StandardProfileJson {
    /// 加载后启动的 Java 主类。
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(default)]
    /// 加载器追加的 JVM 及游戏参数。
    pub arguments: Option<StandardProfileArgs>,
    #[serde(default)]
    /// 加载器依赖的额外 Maven 构件。
    pub libraries: Vec<StandardProfileLibrary>,
}

#[derive(Debug, Deserialize)]
/// 加载器声明的两类追加启动参数。
pub(crate) struct StandardProfileArgs {
    #[serde(default)]
    /// 追加到 Java 虚拟机的参数。
    pub jvm: Vec<String>,
    #[serde(default)]
    /// 追加到 Minecraft 主类的参数。
    pub game: Vec<String>,
}

#[derive(Debug, Deserialize)]
/// 标准配置中声明的单项 Maven 依赖。
pub(crate) struct StandardProfileLibrary {
    /// Maven 构件坐标。
    pub name: String,
    #[serde(default)]
    /// 该构件使用的 Maven 仓库地址。
    pub url: Option<String>,
    #[serde(default)]
    /// 构件的可选 SHA-1 摘要。
    pub sha1: Option<String>,
    #[serde(default)]
    /// 构件的可选预期字节数。
    pub size: Option<u64>,
}

/// 保留独立上游仓库；BMCLAPI 制品地址还原到加载器的官方 Maven。
fn canonical_maven_url(url: &str, official: &str, rel: &str) -> String {
    if url::Url::parse(url).is_ok_and(|url| url.host_str() == Some("bmclapi2.bangbang93.com")) {
        format!("{official}/{rel}")
    } else {
        url.to_owned()
    }
}
