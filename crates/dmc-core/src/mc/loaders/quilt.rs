//! Quilt Meta v3 版本查询与启动补丁生成，并附带 QSL 推荐前置。

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{default_http_client, fetch_text_cancellable, StandardProfileJson};
use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::maven_coord_to_rel_path;
use crate::net::NetClient;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

/// Quilt 官方 Meta v3 API 根地址。
pub const QUILT_META_BASE_URL: &str = "https://meta.quiltmc.org";
/// Quilt 官方 Maven 发布仓库根地址。
pub const QUILT_MAVEN_BASE_URL: &str = "https://maven.quiltmc.org/repository/release";

#[derive(Deserialize)]
struct QuiltLoaderListEntry {
    loader: QuiltLoaderMeta,
}

#[derive(Deserialize)]
struct QuiltLoaderMeta {
    version: String,
}

/// 使用 Quilt Meta v3 API 的 Quilt 模组加载器。
#[derive(Clone)]
pub struct QuiltLoader {
    client: reqwest::Client,
    meta_base_url: String,
}

impl QuiltLoader {
    /// 使用默认 HTTP 客户端与 Quilt 官方 Meta 地址构造加载器。
    pub fn new() -> Self {
        Self::with_base_url(default_http_client(), QUILT_META_BASE_URL)
    }

    /// 复用当前网络客户端的代理、超时和 DoH 设置。
    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self::with_base_url(net_client.http().clone(), QUILT_META_BASE_URL)
    }

    /// 使用指定 HTTP 客户端与 Meta 根地址，供镜像和测试使用。
    pub fn with_base_url(client: reqwest::Client, meta_base_url: impl Into<String>) -> Self {
        Self {
            client,
            meta_base_url: meta_base_url.into(),
        }
    }
}

impl Default for QuiltLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModLoader for QuiltLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Quilt
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        validate_version(mc_version)?;
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!("{base}/v3/versions/loader/{mc_version}");
        let body = fetch_text_cancellable(&self.client, &url, &cancel)
            .await
            .map_err(metadata_error)?;
        parse_versions(mc_version, &body)
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        validate_version(&req.mc_version)?;
        validate_version(&req.loader_version)?;
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!(
            "{base}/v3/versions/loader/{}/{}/profile/json",
            req.mc_version, req.loader_version
        );
        let body = fetch_text_cancellable(&self.client, &url, &cancel)
            .await
            .map_err(metadata_error)?;
        parse_profile(req, &body)
    }
}

fn metadata_error(mut err: DmcError) -> DmcError {
    // 自定义端点可能带认证查询串，保留原有错误码及重试语义但省略地址。
    err.message = "Quilt metadata request failed".to_owned();
    err
}

fn validate_version(version: &str) -> DmcResult<()> {
    if version.is_empty()
        || version == "."
        || version.contains("..")
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
    {
        return Err(DmcError::invalid_params(
            "Invalid Quilt or Minecraft version",
        ));
    }
    Ok(())
}

pub(super) fn parse_versions(mc_version: &str, body: &str) -> DmcResult<Vec<LoaderVersion>> {
    let entries: Vec<QuiltLoaderListEntry> = serde_json::from_str(body)
        .map_err(|_| DmcError::invalid_params("Invalid Quilt versions JSON"))?;
    entries
        .into_iter()
        .map(|entry| {
            let version = entry.loader.version;
            validate_version(&version)?;
            let lower = version.to_ascii_lowercase();
            Ok(LoaderVersion {
                version,
                mc_version: mc_version.to_owned(),
                stable: !lower.contains("-beta") && !lower.contains("-alpha"),
                released_at: None,
            })
        })
        .collect()
}

pub(super) fn parse_profile(
    req: &LoaderInstallRequest,
    body: &str,
) -> DmcResult<LoaderProfilePatch> {
    let invalid = || DmcError::invalid_params("Invalid Quilt launch profile");
    let profile: StandardProfileJson = serde_json::from_str(body).map_err(|_| invalid())?;
    if profile.main_class.trim().is_empty() {
        return Err(invalid());
    }
    let mut libraries = Vec::with_capacity(profile.libraries.len());
    for lib in profile.libraries {
        if !lib
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-:@".contains(&byte))
        {
            return Err(invalid());
        }
        let rel = maven_coord_to_rel_path(&lib.name).map_err(|_| invalid())?;
        let base = lib
            .url
            .as_deref()
            .filter(|url| !url.is_empty())
            .unwrap_or(QUILT_MAVEN_BASE_URL)
            .trim_end_matches('/');
        let url = format!("{base}/{rel}");
        let parsed = url::Url::parse(&url).map_err(|_| invalid())?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(invalid());
        }
        libraries.push(LoaderLibrary {
            name: lib.name,
            path: req.pool_dir.join("libraries").join(rel),
            url: Some(url),
            sha1: lib.sha1,
            size: lib.size,
        });
    }
    let (extra_jvm_args, extra_game_args) = match profile.arguments {
        Some(args) => (args.jvm, args.game),
        None => (Vec::new(), Vec::new()),
    };
    Ok(LoaderProfilePatch {
        loader: LoaderKind::Quilt,
        loader_version: req.loader_version.clone(),
        main_class: profile.main_class,
        libraries,
        extra_jvm_args,
        extra_game_args,
        recommended_companion_mods: vec!["qsl".to_string()],
    })
}
