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

pub use fabric::{FabricLoader, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL};
pub use neoforge::{
    neoforge_matches_mc_version, parse_maven_metadata_versions, NeoForgeLoader,
    NEOFORGE_MAVEN_BASE_URL,
};
pub use vanilla::VanillaLoader;

pub(crate) fn default_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("DeepMinecraft/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub(crate) async fn fetch_text_cancellable(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> DmcResult<String> {
    let req_fut = async {
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|err| DmcError::network(format!("GET {url} failed: {err}")))?;
        if !resp.status().is_success() {
            return Err(DmcError::network(format!(
                "GET {url} returned HTTP {}",
                resp.status()
            )));
        }
        resp.text()
            .await
            .map_err(|err| DmcError::network(format!("reading response body from {url}: {err}")))
    };

    tokio::select! {
        _ = cancel.cancelled() => Err(DmcError::cancelled(format!("request cancelled: {url}"))),
        res = req_fut => res,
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
