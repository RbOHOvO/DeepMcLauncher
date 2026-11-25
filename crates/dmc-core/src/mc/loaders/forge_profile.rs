//! Forge 安装器 ZIP 与启动配置解析，生成规范制品坐标与启动参数。

use std::io::{Cursor, Read};

use serde::Deserialize;
use zip::ZipArchive;

use crate::java::platform::HostPlatform;
use crate::mc::manifest::{
    maven_coord_to_rel_path, ArgumentSpec, ArgumentValue, ManifestRule, VersionArguments,
};
use crate::mc::rules::{evaluate_rules, RuleContext};
use crate::types::{LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch};
use crate::{DmcError, DmcResult};

use super::{FORGE_MAVEN_BASE_URL, MAX_PROFILE_BYTES};

/// 从安装 JAR 提取现代或旧版启动配置 JSON。
pub(in crate::mc::loaders) fn read_installer_profile(bytes: &[u8]) -> DmcResult<Vec<u8>> {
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

/// 将 Forge 启动配置转换为使用官方制品地址的启动补丁。
pub(in crate::mc::loaders) fn parse_profile(
    req: &LoaderInstallRequest,
    json: &[u8],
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
            .unwrap_or(FORGE_MAVEN_BASE_URL);
        let artifact_url = artifact.as_ref().and_then(|entry| entry.url.as_deref());
        let url = match artifact_url {
            Some(url) if !url.is_empty() => url.to_owned(),
            _ => format!("{}/{rel}", default_base.trim_end_matches('/')),
        };
        let url = super::super::canonical_maven_url(&url, FORGE_MAVEN_BASE_URL, &rel);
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
