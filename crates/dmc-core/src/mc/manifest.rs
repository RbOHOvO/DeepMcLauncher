use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{DmcError, DmcResult};
use crate::java::probe::{HostOs, HostPlatform};
use crate::types::TargetArch;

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

/// Evaluation context for Mojang `rules` arrays on libraries and launch arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleContext {
    pub platform: HostPlatform,
    pub os_version: Option<String>,
    pub features: BTreeMap<String, bool>,
}

impl RuleContext {
    pub fn for_platform(platform: HostPlatform) -> Self {
        Self {
            platform,
            os_version: None,
            features: BTreeMap::new(),
        }
    }

    pub fn with_feature(mut self, key: impl Into<String>, enabled: bool) -> Self {
        self.features.insert(key.into(), enabled);
        self
    }

    pub fn matches_os(&self, os_rule: &OsRuleSpec) -> bool {
        if let Some(ref name) = os_rule.name {
            if !name.eq_ignore_ascii_case(self.platform.os.mojang_os_name()) {
                return false;
            }
        }

        if let Some(ref arch) = os_rule.arch {
            let matches_arch = match arch.to_ascii_lowercase().as_str() {
                "arm64" | "aarch64" => self.platform.arch == TargetArch::Arm64,
                "x86_64" | "x64" | "amd64" => self.platform.arch == TargetArch::X86_64,
                "x86" => false,
                _ => false,
            };
            if !matches_arch {
                return false;
            }
        }

        if let Some(ref ver_pattern) = os_rule.version {
            let Some(ref actual_ver) = self.os_version else {
                return false;
            };
            let Ok(re) = Regex::new(ver_pattern) else {
                return false;
            };
            if !re.is_match(actual_ver) {
                return false;
            }
        }

        true
    }
}

/// Evaluates Mojang rule arrays (`allow` / `disallow`). Empty rules default to allowed.
pub fn evaluate_rules(rules: &[ManifestRule], ctx: &RuleContext) -> bool {
    if rules.is_empty() {
        return true;
    }

    let mut allowed = false;
    for rule in rules {
        let os_ok = rule.os.as_ref().is_none_or(|os| ctx.matches_os(os));
        let features_ok = rule
            .features
            .iter()
            .all(|(k, expected)| ctx.features.get(k).copied().unwrap_or(false) == *expected);

        if os_ok && features_ok {
            allowed = rule.action.eq_ignore_ascii_case("allow");
        }
    }
    allowed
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

    /// Resolves the native classifier artifact for a library on the current OS, if any.
    pub fn resolve_native_artifact(
        lib: &VersionLibrary,
        os: HostOs,
        arch: TargetArch,
    ) -> Option<&ArtifactDownload> {
        let raw_classifier = lib.natives.get(os.mojang_os_name())?;
        let arch_bits = match arch {
            TargetArch::Arm64 | TargetArch::X86_64 => "64",
        };
        let classifier = raw_classifier.replace("${arch}", arch_bits);
        lib.downloads
            .as_ref()
            .and_then(|d| d.classifiers.get(&classifier))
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

/// Converts a Maven coordinate (`group:artifact:version[:classifier][@ext]`) to a relative pool path.
pub fn maven_coord_to_rel_path(coord: &str) -> DmcResult<String> {
    let (main, ext) = match coord.split_once('@') {
        Some((m, e)) if !e.is_empty() => (m, e),
        _ => (coord, "jar"),
    };

    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 3 || parts.len() > 4 {
        return Err(DmcError::invalid_params(format!(
            "invalid Maven coordinate: {coord}"
        )));
    }

    let group_path = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let filename = if parts.len() == 4 {
        format!("{artifact}-{version}-{}.{ext}", parts[3])
    } else {
        format!("{artifact}-{version}.{ext}")
    };

    Ok(format!("{group_path}/{artifact}/{version}/{filename}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_mojang_library_and_argument_rules() {
        let json = r#"{
            "id": "26.1",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-epsilon", "majorVersion": 25 },
            "libraries": [
                {
                    "name": "org.lwjgl:lwjgl:3.3.3",
                    "downloads": {
                        "artifact": {
                            "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                            "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "size": 1024,
                            "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar"
                        }
                    }
                },
                {
                    "name": "org.lwjgl:lwjgl:3.3.3:natives-macos-arm64",
                    "rules": [{ "action": "allow", "os": { "name": "osx", "arch": "arm64" } }]
                },
                {
                    "name": "org.lwjgl:lwjgl:3.3.3:natives-windows",
                    "rules": [{ "action": "allow", "os": { "name": "windows" } }]
                }
            ],
            "arguments": {
                "jvm": [
                    { "rules": [{ "action": "allow", "os": { "name": "osx" } }], "value": "-XstartOnFirstThread" },
                    "-cp",
                    "${classpath}"
                ],
                "game": [
                    "--username",
                    "${auth_player_name}",
                    { "rules": [{ "action": "allow", "features": { "has_custom_resolution": true } }], "value": ["--width", "${resolution_width}"] }
                ]
            }
        }"#;

        let version: VersionJson = serde_json::from_str(json).expect("parse version json");
        assert_eq!(version.required_java_major(), 25);
        assert_eq!(version.java_component(), Some("java-runtime-epsilon"));

        let mac_ctx =
            RuleContext::for_platform(HostPlatform::new(HostOs::MacOs, TargetArch::Arm64))
                .with_feature("has_custom_resolution", true);
        let mac_libs = version.active_libraries(&mac_ctx);
        assert_eq!(mac_libs.len(), 2);
        assert!(mac_libs.iter().any(|l| l.name.contains("macos-arm64")));
        assert!(!mac_libs.iter().any(|l| l.name.contains("windows")));

        let mac_jvm = version.resolved_jvm_args(&mac_ctx);
        assert!(mac_jvm.contains(&"-XstartOnFirstThread".to_string()));
        let mac_game = version.resolved_game_args(&mac_ctx);
        assert!(mac_game.contains(&"--width".to_string()));

        let win_ctx =
            RuleContext::for_platform(HostPlatform::new(HostOs::Windows, TargetArch::X86_64));
        let win_libs = version.active_libraries(&win_ctx);
        assert_eq!(win_libs.len(), 2);
        assert!(win_libs.iter().any(|l| l.name.contains("windows")));
        assert!(!version
            .resolved_jvm_args(&win_ctx)
            .contains(&"-XstartOnFirstThread".to_string()));
    }

    #[test]
    fn parses_legacy_minecraft_arguments_and_maven_coords() {
        let json = r#"{
            "id": "1.12.2",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --version ${version_name}"
        }"#;
        let version: VersionJson = serde_json::from_str(json).expect("parse legacy json");
        assert_eq!(version.required_java_major(), 8);
        let ctx = RuleContext::for_platform(HostPlatform::new(HostOs::Linux, TargetArch::X86_64));
        assert_eq!(
            version.resolved_game_args(&ctx),
            vec![
                "--username",
                "${auth_player_name}",
                "--version",
                "${version_name}"
            ]
        );

        let rel = maven_coord_to_rel_path("net.fabricmc:fabric-loader:0.16.10").expect("coord");
        assert_eq!(
            rel,
            "net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"
        );
        let classified =
            maven_coord_to_rel_path("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64").expect("coord");
        assert_eq!(
            classified,
            "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar"
        );
    }
}
