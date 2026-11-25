//! Mojang 官方版本清单（`version_manifest_v2.json` / `<id>.json`）数据模型与参数展开。
//! Mojang version manifest models (`VersionManifestV2`, `VersionJson`, `AssetIndexJson`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::java::platform::HostOs;
use crate::types::TargetArch;

pub use crate::mc::rules::{evaluate_rules, maven_coord_to_rel_path, RuleContext};

/// Official Mojang `version_manifest_v2.json` endpoint.
pub const MOJANG_VERSION_MANIFEST_V2_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// Official Mojang assets download root (`https://resources.download.minecraft.net/<hh>/<hash>`).
pub const MOJANG_RESOURCES_BASE_URL: &str = "https://resources.download.minecraft.net";

/// Official Mojang Maven libraries root.
pub const MOJANG_LIBRARIES_BASE_URL: &str = "https://libraries.minecraft.net";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifestV2 {
    pub latest: LatestVersions,
    pub versions: Vec<VersionManifestEntry>,
}

impl VersionManifestV2 {
    pub fn find_version(&self, id: &str) -> Option<&VersionManifestEntry> {
        self.versions.iter().find(|v| v.id == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestVersions {
    pub release: String,
    pub snapshot: String,
}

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

/// Mojang `<mc_version>.json` model (supports both modern `arguments` and legacy `minecraftArguments`).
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    #[serde(rename = "totalSize", default)]
    pub total_size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionDownloads {
    #[serde(default)]
    pub client: Option<ArtifactDownload>,
    #[serde(default)]
    pub server: Option<ArtifactDownload>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactDownload {
    #[serde(default)]
    pub path: Option<String>,
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaVersionSpec {
    pub component: String,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDownloads {
    #[serde(default)]
    pub artifact: Option<ArtifactDownload>,
    #[serde(default)]
    pub classifiers: BTreeMap<String, ArtifactDownload>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRuleSpec>,
    #[serde(default)]
    pub features: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsRuleSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionArguments {
    #[serde(default)]
    pub game: Vec<ArgumentSpec>,
    #[serde(default)]
    pub jvm: Vec<ArgumentSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentSpec {
    Plain(String),
    Conditional {
        #[serde(default)]
        rules: Vec<ManifestRule>,
        value: ArgumentValue,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentValue {
    Single(String),
    Multiple(Vec<String>),
}

/// Mojang asset index file (`<DataRoot>/pool/assets/indexes/<id>.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndexJson {
    pub objects: BTreeMap<String, AssetObject>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

impl VersionJson {
    /// Returns metadata-driven Java major version (reads `javaVersion.majorVersion`; falls back
    /// to 8 only for pre-1.17 manifests that omit `javaVersion`).
    pub fn required_java_major(&self) -> u32 {
        self.java_version
            .as_ref()
            .map(|j| j.major_version)
            .unwrap_or(8)
    }

    /// Returns the Mojang Java runtime component name if present in the manifest.
    pub fn java_component(&self) -> Option<&str> {
        self.java_version.as_ref().map(|j| j.component.as_str())
    }

    /// Returns all libraries matching the given OS/architecture/feature context.
    pub fn active_libraries(&self, ctx: &RuleContext) -> Vec<&VersionLibrary> {
        self.libraries
            .iter()
            .filter(|lib| evaluate_rules(&lib.rules, ctx))
            .collect()
    }

    /// Resolves JVM arguments from `arguments.jvm` (modern 1.13+ manifests).
    pub fn resolved_jvm_args(&self, ctx: &RuleContext) -> Vec<String> {
        let Some(ref args) = self.arguments else {
            return Vec::new();
        };
        expand_argument_specs(&args.jvm, ctx)
    }

    /// Resolves game arguments from `arguments.game` or legacy `minecraftArguments` (<=1.12.2).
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

    /// Resolves `(classifier, artifact)` for a library's OS native classifier, if any.
    pub fn resolve_native_classifier_and_artifact(
        lib: &VersionLibrary,
        os: HostOs,
        arch: TargetArch,
    ) -> Option<(String, &ArtifactDownload)> {
        let raw_classifier = lib.natives.get(os.mojang_os_name())?;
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

    /// Resolves the native classifier artifact for a library on the current OS, if any.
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
