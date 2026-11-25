//! Forge 加载器的推荐版本发现、官方安装包元数据读取与启动补丁生成。

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostPlatform;
use crate::mc::manifest::{
    maven_coord_to_rel_path, ArgumentSpec, ArgumentValue, ManifestRule, VersionArguments,
};
use crate::mc::rules::{evaluate_rules, RuleContext};
use crate::net::{NetClient, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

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
        Self {
            client,
            promotions_url: FORGE_PROMOTIONS_URL.to_owned(),
            maven_base_url: maven_base_url.into(),
        }
    }
    /// 覆盖推荐清单 URL，供独立镜像和测试使用。
    pub fn with_promotions_url(mut self, promotions_url: impl Into<String>) -> Self {
        self.promotions_url = promotions_url.into();
        self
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
        let bytes = self
            .fetch(&self.promotions_url, MAX_PROFILE_BYTES, &cancel)
            .await?
            .ok_or_else(|| DmcError::not_found("Forge promotions were not found"))?;
        parse_forge_promotions_versions(mc_version, &String::from_utf8_lossy(&bytes))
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
                return parse_profile(req, &json, base);
            }
            let jar_url = format!("{dir}/forge-{ver}-installer.jar");
            if let Some(jar) = self.fetch(&jar_url, MAX_INSTALLER_BYTES, &cancel).await? {
                return parse_profile(req, &read_installer_profile(&jar)?, base);
            }
        }
        Err(DmcError::not_found("Forge installer was not found"))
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

pub(super) fn read_installer_profile(bytes: &[u8]) -> DmcResult<Vec<u8>> {
    let invalid = || DmcError::invalid_params("Invalid Forge installer archive or profile");
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid())?;
    let index = archive
        .index_for_name("version.json")
        .or_else(|| archive.index_for_name("install_profile.json"))
        .ok_or_else(invalid)?;
    let file = archive.by_index(index).map_err(|_| invalid())?;
    let mut profile = Vec::new();
    file.take(MAX_PROFILE_BYTES as u64 + 1)
        .read_to_end(&mut profile)
        .map_err(|_| invalid())?;
    (profile.len() <= MAX_PROFILE_BYTES)
        .then_some(profile)
        .ok_or_else(invalid)
}

#[derive(Deserialize)]
struct Profile {
    #[serde(rename = "mainClass")]
    main_class: String,
    arguments: Option<VersionArguments>,
    #[serde(rename = "minecraftArguments")]
    minecraft_arguments: Option<String>,
    #[serde(default)]
    libraries: Vec<ForgeLibrary>,
}
#[derive(Deserialize)]
struct ForgeLibrary {
    name: String,
    #[serde(flatten)]
    artifact: ForgeArtifact,
    downloads: Option<ForgeDownloads>,
    clientreq: Option<bool>,
    #[serde(default)]
    rules: Vec<ManifestRule>,
}
#[derive(Deserialize)]
struct ForgeDownloads {
    artifact: Option<ForgeArtifact>,
}
#[derive(Default, Deserialize)]
struct ForgeArtifact {
    url: Option<String>,
    sha1: Option<String>,
    size: Option<u64>,
}

pub(super) fn parse_profile(
    req: &LoaderInstallRequest,
    json: &[u8],
    base: &str,
) -> DmcResult<LoaderProfilePatch> {
    let invalid = || DmcError::invalid_params("Invalid Forge launch profile");
    let mut value: serde_json::Value = serde_json::from_slice(json).map_err(|_| invalid())?;
    let nested = value.get_mut("versionInfo").map(serde_json::Value::take);
    let legacy = nested.is_some();
    let profile: Profile =
        serde_json::from_value(nested.unwrap_or(value)).map_err(|_| invalid())?;
    if profile.main_class.trim().is_empty() {
        return Err(invalid());
    }
    let ctx = RuleContext::for_platform(HostPlatform::current());
    let mut libraries = Vec::new();
    for lib in profile.libraries {
        if lib.clientreq == Some(false) || !evaluate_rules(&lib.rules, &ctx) {
            continue;
        }
        let artifact = match lib.downloads {
            Some(ForgeDownloads { artifact: None }) => continue,
            downloads => downloads.and_then(|downloads| downloads.artifact),
        };
        let mut coord = lib.name;
        if legacy
            && artifact.is_none()
            && coord.starts_with("net.minecraftforge:forge:")
            && coord.split(':').count() == 3
        {
            coord.push_str(":universal");
        }
        if !coord
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-:@".contains(&byte))
        {
            return Err(invalid());
        }
        let rel = maven_coord_to_rel_path(&coord).map_err(|_| invalid())?;
        let default_base = lib
            .artifact
            .url
            .as_deref()
            .filter(|url| !url.is_empty())
            .unwrap_or(base);
        let artifact_url = artifact.as_ref().and_then(|entry| entry.url.as_deref());
        let url = match artifact_url {
            Some(url) if !url.is_empty() => url.to_owned(),
            _ => format!("{}/{rel}", default_base.trim_end_matches('/')),
        };
        let parsed = url::Url::parse(&url).map_err(|_| invalid())?;
        let bad_url = !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some();
        if bad_url {
            return Err(invalid());
        }
        let artifact = artifact.unwrap_or_default();
        libraries.push(LoaderLibrary {
            name: coord,
            path: req.pool_dir.join("libraries").join(rel),
            url: Some(url),
            sha1: artifact.sha1.or(lib.artifact.sha1),
            size: artifact.size.or(lib.artifact.size),
        });
    }
    let args = profile.arguments.unwrap_or_default();
    let extra_game_args = if args.game.is_empty() {
        legacy_game_args(profile.minecraft_arguments.as_deref().unwrap_or_default())
    } else {
        expand_args(args.game, &ctx)
    };
    Ok(LoaderProfilePatch {
        loader: LoaderKind::Forge,
        loader_version: req.loader_version.clone(),
        main_class: profile.main_class,
        libraries,
        extra_jvm_args: expand_args(args.jvm, &ctx),
        extra_game_args,
        recommended_companion_mods: Vec::new(),
    })
}

fn expand_args(args: Vec<ArgumentSpec>, ctx: &RuleContext) -> Vec<String> {
    args.into_iter()
        .flat_map(|arg| match arg {
            ArgumentSpec::Plain(value) => vec![value],
            ArgumentSpec::Conditional { rules, value } if evaluate_rules(&rules, ctx) => {
                match value {
                    ArgumentValue::Single(value) => vec![value],
                    ArgumentValue::Multiple(values) => values,
                }
            }
            _ => Vec::new(),
        })
        .collect()
}

fn legacy_game_args(args: &str) -> Vec<String> {
    #[rustfmt::skip]
    const INHERITED: &[&str] = &[
        "--username", "--version", "--gameDir", "--assetsDir", "--assetIndex",
        "--uuid", "--accessToken", "--userType", "--versionType",
    ];
    let (mut args, mut extra) = (args.split_whitespace(), Vec::new());
    // 原版清单已经提供这些参数；重复传值会让老版 jopt-simple 拒绝启动。
    while let Some(arg) = args.next() {
        if INHERITED.contains(&arg) {
            args.next();
        } else {
            extra.push(arg.to_owned());
        }
    }
    extra
}
