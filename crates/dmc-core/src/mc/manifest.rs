//! Mojang 官方版本清单（`version_manifest_v2.json`、`<id>.json` 与资源索引）数据模型与参数展开。
//!
//! 统一兼容老版 `minecraftArguments`（`MC <= 1.12.2`）与现代结构化 `arguments`（`MC >= 1.13`
//! 至 `MC 26.1+`），为下载清单枚举、Java 版本动态规划与 JVM 命令行拼装提供强类型源数据。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::java::platform::HostOs;
use crate::types::TargetArch;

pub use crate::mc::rules::{evaluate_rules, maven_coord_to_rel_path, RuleContext};

/// Mojang 官方总版本目录（`version_manifest_v2.json`）地址。
pub const MOJANG_VERSION_MANIFEST_V2_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// Mojang 官方散列资源对象下载根地址（格式：`https://resources.download.minecraft.net/<hh>/<hash>`）。
pub const MOJANG_RESOURCES_BASE_URL: &str = "https://resources.download.minecraft.net";

/// Mojang 官方 Maven 依赖库根地址。
pub const MOJANG_LIBRARIES_BASE_URL: &str = "https://libraries.minecraft.net";

/// Mojang `version_manifest_v2.json` 顶层结构：记录最新正式/快照版及全量版本列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifestV2 {
    pub latest: LatestVersions,
    pub versions: Vec<VersionManifestEntry>,
}

impl VersionManifestV2 {
    /// 按版本 ID（如 `"1.21.1"`、`"26.1"`）在版本清单中精确查找对应条目。
    pub fn find_version(&self, id: &str) -> Option<&VersionManifestEntry> {
        self.versions.iter().find(|v| v.id == id)
    }
}

/// Mojang 清单中标注的最新正式版与最新快照版 ID。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestVersions {
    pub release: String,
    pub snapshot: String,
}

/// `version_manifest_v2.json` 中的单个 Minecraft 版本索引条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifestEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub version_type: String,
    pub url: String,
    pub time: String,
    #[serde(rename = "releaseTime")]
    pub release_time: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(rename = "complianceLevel", default)]
    pub compliance_level: Option<u32>,
}

/// Mojang 单版本详情文件（`<mc_version>.json`），同时兼容现代 `arguments` 与老版 `minecraftArguments`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionJson {
    pub id: String,
    #[serde(rename = "inheritsFrom", default)]
    pub inherits_from: Option<String>,
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(rename = "assetIndex", default)]
    pub asset_index: Option<AssetIndexRef>,
    #[serde(default)]
    pub downloads: Option<VersionDownloads>,
    #[serde(rename = "javaVersion", default)]
    pub java_version: Option<JavaVersionSpec>,
    #[serde(default)]
    pub libraries: Vec<VersionLibrary>,
    #[serde(default)]
    pub arguments: Option<VersionArguments>,
    #[serde(rename = "minecraftArguments", default)]
    pub minecraft_arguments: Option<String>,
    #[serde(rename = "type", default)]
    pub version_type: Option<String>,
}

/// 资源索引文件（`assetIndex`）的下载引用与总大小元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    #[serde(rename = "totalSize", default)]
    pub total_size: Option<u64>,
    pub url: String,
}

/// 单版本核心主程序下载项集合（客户端 `client`、混淆映射 `client_mappings` 与服务端 `server` JAR）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionDownloads {
    #[serde(default)]
    pub client: Option<ArtifactDownload>,
    #[serde(default)]
    pub client_mappings: Option<ArtifactDownload>,
    #[serde(default)]
    pub server: Option<ArtifactDownload>,
}

/// 单个可下载构建产物元数据（可选相对路径、SHA-1、字节大小与官方 URL）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactDownload {
    #[serde(default)]
    pub path: Option<String>,
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

/// 版本清单声明的元数据驱动 Java 需求（组件名与主版本号，如 `java-runtime-delta` / `21` 或 `25`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaVersionSpec {
    pub component: String,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

/// 版本清单中的单条依赖库声明（支持跨平台 `rules` 过滤与原生动态库 `natives` 映射）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionLibrary {
    pub name: String,
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub rules: Vec<ManifestRule>,
    #[serde(default)]
    pub natives: BTreeMap<String, String>,
}

/// 依赖库的下载描述：包含主 JAR（`artifact`）与按平台分类的原生库字典（`classifiers`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDownloads {
    #[serde(default)]
    pub artifact: Option<ArtifactDownload>,
    #[serde(default)]
    pub classifiers: BTreeMap<String, ArtifactDownload>,
}

/// 单条 Mojang 平台/特性条件规则（`action` 为 `"allow"` 或 `"disallow"`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRuleSpec>,
    #[serde(default)]
    pub features: BTreeMap<String, bool>,
}

/// 规则中的操作系统限定条件（系统名、版本正则与 CPU 架构）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsRuleSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
}

/// 现代版本清单（`MC >= 1.13`）中的结构化启动参数组（分 `game` 与 `jvm` 两段）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionArguments {
    #[serde(default)]
    pub game: Vec<ArgumentSpec>,
    #[serde(default)]
    pub jvm: Vec<ArgumentSpec>,
}

/// 单条启动参数规格：既可是无条件纯字符串，也可是带 `rules` 过滤的条件参数块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentSpec {
    /// 无条件直接追加的单个参数。
    Plain(String),
    /// 仅当 `rules` 全部满足时才展开追加的参数块。
    Conditional {
        #[serde(default)]
        rules: Vec<ManifestRule>,
        value: ArgumentValue,
    },
}

/// 条件参数块携带的参数值：支持单字符串或字符串数组两种 JSON 形态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentValue {
    /// 单个参数字符串。
    Single(String),
    /// 多个按序展开的参数列表。
    Multiple(Vec<String>),
}

/// Mojang 资源索引文件（`<DataRoot>/pool/assets/indexes/<id>.json`），映射逻辑资源名到哈希对象。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndexJson {
    pub objects: BTreeMap<String, AssetObject>,
}

/// 资源索引中的单个散列资源对象（SHA-1 哈希与字节数）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

impl VersionJson {
    /// 读取元数据驱动的目标 Java 主版本号（如 `17`、`21`、`25`）。
    ///
    /// 仅在 `MC <= 1.16.5` 清单未提供 `javaVersion` 字段时默认回退到 Java 8。
    pub fn required_java_major(&self) -> u32 {
        self.java_version
            .as_ref()
            .map(|j| j.major_version)
            .unwrap_or(8)
    }

    /// 返回版本清单声明的 Mojang Java 运行时组件名（若存在）。
    pub fn java_component(&self) -> Option<&str> {
        self.java_version.as_ref().map(|j| j.component.as_str())
    }

    /// 过滤并返回当前平台/架构/特性上下文下生效的所有依赖库。
    pub fn active_libraries(&self, ctx: &RuleContext) -> Vec<&VersionLibrary> {
        self.libraries
            .iter()
            .filter(|lib| evaluate_rules(&lib.rules, ctx))
            .collect()
    }

    /// 展开现代清单（`MC >= 1.13`）中的 `arguments.jvm` 条件参数；老版清单返回空列表。
    pub fn resolved_jvm_args(&self, ctx: &RuleContext) -> Vec<String> {
        let Some(ref args) = self.arguments else {
            return Vec::new();
        };
        expand_argument_specs(&args.jvm, ctx)
    }

    /// 展开游戏参数：优先使用现代 `arguments.game`，老版本（`MC <= 1.12.2`）自动回退拆分 `minecraftArguments`。
    pub fn resolved_game_args(&self, ctx: &RuleContext) -> Vec<String> {
        if let Some(ref args) = self.arguments {
            if !args.game.is_empty() {
                return expand_argument_specs(&args.game, ctx);
            }
        }
        if let Some(ref legacy) = self.minecraft_arguments {
            return legacy.split_whitespace().map(str::to_string).collect();
        }
        Vec::new()
    }

    /// 解析某依赖库在当前操作系统上的原生库 `(classifier, ArtifactDownload)`（如 LWJGL 平台 `.dll`/`.dylib`/`.so`）。
    pub fn resolve_native_classifier_and_artifact(
        lib: &VersionLibrary,
        os: HostOs,
        arch: TargetArch,
    ) -> Option<(String, &ArtifactDownload)> {
        let raw_classifier = lib.natives.get(os.mojang_os_name())?;
        // 现代桌面端仅支持 64 位架构，将老清单里的 `${arch}` 占位符统一替换为 `"64"`。
        let arch_bits = match arch {
            TargetArch::Arm64 | TargetArch::X86_64 => "64",
        };
        let classifier = raw_classifier.replace("${arch}", arch_bits);
        let artifact = lib
            .downloads
            .as_ref()
            .and_then(|d| d.classifiers.get(&classifier))?;
        Some((classifier, artifact))
    }

    /// 解析某依赖库在当前平台对应的原生库下载项（`resolve_native_classifier_and_artifact` 便捷包装）。
    pub fn resolve_native_artifact(
        lib: &VersionLibrary,
        os: HostOs,
        arch: TargetArch,
    ) -> Option<&ArtifactDownload> {
        Self::resolve_native_classifier_and_artifact(lib, os, arch).map(|(_, a)| a)
    }
}

fn expand_argument_specs(specs: &[ArgumentSpec], ctx: &RuleContext) -> Vec<String> {
    let mut out = Vec::new();
    for spec in specs {
        match spec {
            ArgumentSpec::Plain(s) => out.push(s.clone()),
            ArgumentSpec::Conditional { rules, value } => {
                if evaluate_rules(rules, ctx) {
                    match value {
                        ArgumentValue::Single(s) => out.push(s.clone()),
                        ArgumentValue::Multiple(list) => out.extend(list.iter().cloned()),
                    }
                }
            }
        }
    }
    out
}
