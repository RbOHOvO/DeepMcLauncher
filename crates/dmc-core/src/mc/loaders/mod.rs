//! Minecraft 模组加载器元数据拉取与安装补丁生成（一加载器一文件）。
//!
//! 为各加载器提供统一的取消感知 HTTP 文本拉取、脱敏错误封装及通用启动配置 JSON 反序列化模型。

pub mod fabric;
pub mod forge;
pub mod neoforge;
pub mod quilt;
pub mod vanilla;

#[cfg(test)]
mod m2_tests;
#[cfg(test)]
mod tests;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::{redact_url_userinfo, sanitize_reqwest_error, NetClient, DEFAULT_REQUEST_TIMEOUT};

pub use fabric::{FabricLoader, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL};
pub use forge::{
    forge_matches_mc_version, parse_forge_promotions_versions, ForgeLoader, FORGE_MAVEN_BASE_URL,
    FORGE_PROMOTIONS_URL,
};
pub use neoforge::{
    neoforge_matches_mc_version, parse_maven_metadata_versions, NeoForgeLoader,
    NEOFORGE_MAVEN_BASE_URL,
};
pub use quilt::{QuiltLoader, QUILT_MAVEN_BASE_URL, QUILT_META_BASE_URL};
pub use vanilla::VanillaLoader;

/// 返回由 [`NetClient::default`] 构造的标准 `reqwest::Client`（自带合规 `User-Agent`、连接超时与可选 DoH）。
pub(crate) fn default_http_client() -> reqwest::Client {
    NetClient::default().http().clone()
}

/// 带取消令牌与超时保护的文本拉取辅助函数；报错时统一经 `redact_url_userinfo` / `sanitize_reqwest_error` 脱敏。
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
                redact_url_userinfo(url)
            )));
        }
        res = send_fut => res.map_err(|err| sanitize_reqwest_error("Loader metadata GET failed", &err))?,
    };

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "GET {} returned HTTP {}",
            redact_url_userinfo(url),
            resp.status().as_u16()
        )));
    }

    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            Err(DmcError::cancelled(format!(
                "response body cancelled: {}",
                redact_url_userinfo(url)
            )))
        }
        res = resp.text() => res.map_err(|err| sanitize_reqwest_error("Reading loader metadata body failed", &err)),
    }
}

/// Fabric / Quilt / 预提取 NeoForge 共用的标准启动器 profile JSON 子集模型。
#[derive(Debug, Deserialize)]
pub(crate) struct StandardProfileJson {
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(default)]
    pub arguments: Option<StandardProfileArgs>,
    #[serde(default)]
    pub libraries: Vec<StandardProfileLibrary>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StandardProfileArgs {
    #[serde(default)]
    pub jvm: Vec<String>,
    #[serde(default)]
    pub game: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StandardProfileLibrary {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}
