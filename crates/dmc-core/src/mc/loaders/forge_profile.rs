//! Forge / NeoForge 共享安装器 ZIP 读取、本地缓存与 `version.json` 启动补丁解析。
//!
//! 同时支持现代 Forge 1.13+、经典 Forge `<= 1.12.2`（`versionInfo`）与 NeoForge 20.x–26.x
//! 安装器 JAR，提取完整依赖库坐标、条件启动参数与主类，并对空 URL 处理器产物保留无远端地址标记。

use std::io::{Cursor, Read};
use std::path::Path;

use serde::Deserialize;
use zip::ZipArchive;

use crate::java::platform::HostPlatform;
use crate::mc::manifest::{
    maven_coord_to_rel_path, ArgumentSpec, ArgumentValue, ManifestRule, VersionArguments,
};
use crate::mc::rules::{evaluate_rules, RuleContext};
use crate::types::{LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch};
use crate::{DmcError, DmcResult};

use super::forge::FORGE_MAVEN_BASE_URL;

pub(in crate::mc::loaders) const MAX_PROFILE_BYTES: usize = 2 * 1024 * 1024;
pub(in crate::mc::loaders) const MAX_INSTALLER_BYTES: usize = 32 * 1024 * 1024;

/// 从安装 JAR 提取现代 `version.json` 或旧版 `install_profile.json` 配置 JSON。
pub(in crate::mc::loaders) fn read_installer_profile(bytes: &[u8]) -> DmcResult<Vec<u8>> {
    let invalid = || DmcError::invalid_params("Invalid installer archive or launch profile");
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

/// 仅当 `pool_dir` 实际存在时，将已验真的安装器 JAR 原子缓存至共享池供后续启动与处理器复用，返回是否落盘成功。
pub(in crate::mc::loaders) fn cache_installer_bytes(
    pool_dir: &Path,
    dest: &Path,
    bytes: &[u8],
) -> bool {
    if !pool_dir.is_dir() || bytes.is_empty() || bytes.len() > MAX_INSTALLER_BYTES {
        return false;
    }
    let Some(parent) = dest.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("installer.jar"),
        ulid::Ulid::new()
    ));
    if std::fs::write(&tmp, bytes).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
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
    path: Option<String>,
    url: Option<String>,
    sha1: Option<String>,
    size: Option<u64>,
}

/// 将 Forge 启动配置转换为使用官方制品地址的启动补丁（兼容旧调用签名）。
pub(in crate::mc::loaders) fn parse_profile(
    req: &LoaderInstallRequest,
    json: &[u8],
) -> DmcResult<LoaderProfilePatch> {
    parse_profile_for(LoaderKind::Forge, FORGE_MAVEN_BASE_URL, req, json)
}

/// 在阻塞线程解析已验真安装器内嵌的配置。
pub(crate) async fn parse_verified_profile(
    loader: LoaderKind,
    req: &LoaderInstallRequest,
    json: Vec<u8>,
) -> DmcResult<LoaderProfilePatch> {
    let base = match loader {
        LoaderKind::Forge => FORGE_MAVEN_BASE_URL,
        LoaderKind::NeoForge => super::NEOFORGE_MAVEN_BASE_URL,
        _ => return Err(DmcError::invalid_params("此加载器不使用安装器配置。")),
    };
    let req = req.clone();
    tokio::task::spawn_blocking(move || parse_profile_for(loader, base, &req, &json))
        .await
        .map_err(|err| DmcError::internal(format!("安装器配置解析任务异常：{err}")))?
}

/// 将 Forge 或 NeoForge `version.json` / 旧版 `install_profile.json` 转换为标准启动补丁。
pub(in crate::mc::loaders) fn parse_profile_for(
    loader: LoaderKind,
    default_maven_base: &str,
    req: &LoaderInstallRequest,
    json: &[u8],
) -> DmcResult<LoaderProfilePatch> {
    let invalid = || DmcError::invalid_params("Invalid loader launch profile");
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
        let rel = match artifact.as_ref().and_then(|a| a.path.as_deref()) {
            Some(p) if !p.is_empty() => p.to_owned(),
            _ => maven_coord_to_rel_path(&coord).map_err(|_| invalid())?,
        };
        let fallback_base = lib
            .artifact
            .url
            .as_deref()
            .filter(|url| !url.is_empty())
            .unwrap_or(default_maven_base);
        // `downloads.artifact.url == Some("")` 是 Forge/NeoForge 处理器本地生成或内嵌制品的显式标记，不发远端下载。
        let url_opt = match artifact.as_ref().and_then(|entry| entry.url.as_deref()) {
            Some("") => None,
            Some(explicit) => Some(validate_and_canonical_url(
                explicit,
                default_maven_base,
                &rel,
            )?),
            None => {
                let constructed = format!("{}/{rel}", fallback_base.trim_end_matches('/'));
                Some(validate_and_canonical_url(
                    &constructed,
                    default_maven_base,
                    &rel,
                )?)
            }
        };
        let artifact = artifact.unwrap_or_default();
        libraries.push(LoaderLibrary {
            name: coord,
            path: req.pool_dir.join("libraries").join(rel),
            url: url_opt,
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
        loader,
        loader_version: req.loader_version.clone(),
        main_class: profile.main_class,
        libraries,
        extra_jvm_args: expand_args(args.jvm, &ctx),
        extra_game_args,
        recommended_companion_mods: Vec::new(),
    })
}

fn validate_and_canonical_url(raw: &str, official_base: &str, rel: &str) -> DmcResult<String> {
    let invalid = || DmcError::invalid_params("Invalid loader launch profile");
    let url = super::canonical_maven_url(raw, official_base, rel);
    let parsed = url::Url::parse(&url).map_err(|_| invalid())?;
    let bad_url = !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some();
    if bad_url {
        return Err(invalid());
    }
    Ok(url)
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

pub(in crate::mc::loaders) enum ForgeMetadataSource {
    Profile(Vec<u8>),
    #[cfg(test)]
    Installer(Vec<u8>),
}

impl ForgeMetadataSource {
    pub(in crate::mc::loaders) async fn parse(
        self,
        req: &LoaderInstallRequest,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        let req = req.clone();
        let parse = async move {
            tokio::task::spawn_blocking(move || {
                let json = match self {
                    Self::Profile(json) => json,
                    #[cfg(test)]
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
