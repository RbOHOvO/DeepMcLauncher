//! 模组加载器与 JAR 体检元数据结构（Mod loader & JAR inspector content types）。
//!
//! 承载 `ModLoader` 版本查询、安装补丁及类路径依赖库，以及 M2 3 层 Jar-in-Jar
//! 体检解析器产出的模组与依赖边结构。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::instance::LoaderKind;

/// Version metadata entry returned by `ModLoader::list_versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderVersion {
    pub version: String,
    pub mc_version: String,
    pub stable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
}

/// Input parameters for `ModLoader::install_profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderInstallRequest {
    pub mc_version: String,
    pub loader_version: String,
    pub pool_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
}

/// Single classpath library required by a game or loader profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderLibrary {
    pub name: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Launch profile patch produced by installing a mod loader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderProfilePatch {
    pub loader: LoaderKind,
    pub loader_version: String,
    pub main_class: String,
    #[serde(default)]
    pub libraries: Vec<LoaderLibrary>,
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
    #[serde(default)]
    pub extra_game_args: Vec<String>,
    #[serde(default)]
    pub recommended_companion_mods: Vec<String>,
}

/// Parsed dependency edge extracted from a mod JAR descriptor (M2 inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedModDependency {
    pub target_mod_id: String,
    pub kind: String,
    pub version_range: String,
}

/// Single mod entry parsed from a JAR archive (M2 inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedModInfo {
    pub mod_id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<ParsedModDependency>,
}

/// Metadata parsed from a single JAR layer (M2 3-layer Jar-in-Jar inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedJarMeta {
    pub loader: LoaderKind,
    #[serde(default)]
    pub mods: Vec<ParsedModInfo>,
    #[serde(default)]
    pub nested_jar_paths: Vec<String>,
    #[serde(default)]
    pub top_level_packages: Vec<String>,
}
