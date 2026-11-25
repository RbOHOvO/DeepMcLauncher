//! Minecraft 模组加载器元数据拉取与安装补丁生成（一加载器一文件，M2 直接平铺新增 `forge.rs` / `quilt.rs`）。
//! Mod loader version metadata fetching and launch profile patch builders.

pub mod fabric;
pub mod neoforge;
pub mod vanilla;

#[cfg(test)]
mod tests;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::{redact_url_userinfo, sanitize_reqwest_error, NetClient, DEFAULT_REQUEST_TIMEOUT};

pub use fabric::{FabricLoader, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL};
pub use neoforge::{
    neoforge_matches_mc_version, parse_maven_metadata_versions, NeoForgeLoader,
    NEOFORGE_MAVEN_BASE_URL,
};
pub use vanilla::VanillaLoader;

/// Returns a pre-configured `reqwest::Client` backed by [`NetClient::default`] (with polite
/// `User-Agent`, connect timeout, and optional DoH resolver).
pub(crate) fn default_http_client() -> reqwest::Client {
    NetClient::default().http().clone()
}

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

/// Standard launcher profile JSON subset shared by Fabric / Quilt / pre-extracted NeoForge profiles.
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
