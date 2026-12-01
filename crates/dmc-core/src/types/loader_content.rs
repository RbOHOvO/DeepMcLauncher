//! 模组加载器与 JAR 体检元数据结构（Mod loader & JAR inspector content types）。
//!
//! 承载 `ModLoader` 版本查询、安装补丁及类路径依赖库，以及 M2 3 层 Jar-in-Jar
//! 体检解析器产出的模组与依赖边结构。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::instance::LoaderKind;

/// `ModLoader::list_versions` 返回的单个可用加载器版本条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderVersion {
    pub version: String,
    pub mc_version: String,
    pub stable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
}

/// `ModLoader::install_profile` 所需的版本与公共共享池目录入参。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderInstallRequest {
    pub mc_version: String,
    pub loader_version: String,
    pub pool_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
}

/// 游戏或模组加载器启动所需的单个类路径依赖库描述。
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

/// 安装模组加载器后生成的启动配置补丁（主类、附加库、JVM/游戏参数与推荐伴生模组）。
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

/// 从模组 JAR 描述文件中提取的单条依赖关系边（M2 体检器使用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedModDependency {
    pub target_mod_id: String,
    pub kind: String,
    pub version_range: String,
    /// 同条依赖的可替代候选模组 ID（满足其中任一即可，如 Quilt `depends` 任选数组）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<String>,
    /// 条件豁免模组 ID（其中任一已安装时跳过本条依赖，如 Quilt `unless`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unless: Vec<String>,
    /// Accepted version predicates for each Quilt exemption. Older records allow any version.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unless_ranges: std::collections::BTreeMap<String, Vec<String>>,
}

/// 从模组 JAR 中解析出的单个 Mod 身份、别名（`provides`）与依赖列表（M2 体检器使用）。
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

/// 单层 JAR 解析产物，含内嵌 Jar-in-Jar 路径与顶层 Java 包名（M2 3 层套娃体检使用）。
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
