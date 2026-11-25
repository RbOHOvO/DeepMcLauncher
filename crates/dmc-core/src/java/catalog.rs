//! Mojang 官方 `java-runtime/all.json` 与 Eclipse Adoptium v3 API 元数据模型及目录规划。
//! Mojang official Java runtime catalog & Adoptium Temurin v3 models and install path helpers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::java::platform::HostOs;
use crate::java::probe::parse_java_major_from_version_str;
use crate::types::{JavaInstallPlan, TargetArch};

/// Official Mojang runtime catalog (`java-runtime/all.json`).
pub const MOJANG_JAVA_RUNTIMES_URL: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

/// Returns Mojang's platform key inside `java-runtime/all.json`.
pub const fn mojang_platform_key(os: HostOs, arch: TargetArch) -> &'static str {
    match (os, arch) {
        (HostOs::MacOs, TargetArch::Arm64) => "mac-os-arm64",
        (HostOs::MacOs, TargetArch::X86_64) => "mac-os",
        (HostOs::Windows, TargetArch::X86_64) => "windows-x64",
        (HostOs::Windows, TargetArch::Arm64) => "windows-arm64",
        (HostOs::Linux, TargetArch::X86_64) => "linux",
        (HostOs::Linux, TargetArch::Arm64) => "linux-arm64",
    }
}

/// Builds the Adoptium Temurin v3 binary download URL for any Java major version (8..25+).
pub fn adoptium_binary_url(major: u32, os: HostOs, arch: TargetArch) -> String {
    let arch_str = match arch {
        TargetArch::Arm64 => "aarch64",
        TargetArch::X86_64 => "x64",
    };
    format!(
        "https://api.adoptium.net/v3/binary/latest/{major}/ga/{}/{arch_str}/jre/hotspot/normal/eclipse?project=jdk",
        os.adoptium_os_name()
    )
}

/// Builds the Adoptium Temurin v3 metadata API URL returning archive link + SHA-256 checksum.
pub fn adoptium_assets_api_url(major: u32, os: HostOs, arch: TargetArch) -> String {
    let arch_str = match arch {
        TargetArch::Arm64 => "aarch64",
        TargetArch::X86_64 => "x64",
    };
    format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?os={}&architecture={arch_str}&image_type=jre",
        os.adoptium_os_name()
    )
}

/// Canonical install folder under `<DataRoot>/pool/runtimes/<component>-<arch>/`.
pub fn runtime_install_dir(data_root: &Path, component: &str, arch: TargetArch) -> PathBuf {
    let arch_slug = match arch {
        TargetArch::Arm64 => "arm64",
        TargetArch::X86_64 => "x86_64",
    };
    let clean_component: String = component
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    data_root
        .join("pool")
        .join("runtimes")
        .join(format!("{clean_component}-{arch_slug}"))
}

/// High-level helper: resolves the target install directory for a `JavaInstallPlan`.
pub fn plan_target_dir(data_root: &Path, plan: &JavaInstallPlan) -> PathBuf {
    let component = plan
        .component_name
        .clone()
        .unwrap_or_else(|| format!("java-{}", plan.required_major));
    runtime_install_dir(data_root, &component, plan.target_arch)
}

/// Top-level Mojang `java-runtime/all.json` catalog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MojangRuntimeCatalog(pub BTreeMap<String, BTreeMap<String, Vec<MojangRuntimeEntry>>>);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeEntry {
    pub manifest: MojangRuntimeManifestRef,
    pub version: MojangRuntimeVersionInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeManifestRef {
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeVersionInfo {
    pub name: String,
    #[serde(default)]
    pub released: Option<String>,
}

/// Individual Mojang runtime manifest listing files/directories/links to materialize.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MojangRuntimeFileManifest {
    pub files: BTreeMap<String, MojangRuntimeFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeFileEntry {
    #[serde(rename = "type")]
    pub entry_type: String,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub downloads: Option<MojangRuntimeFileDownloads>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeFileDownloads {
    pub raw: MojangRuntimeManifestRef,
}

/// Subset of Adoptium `/v3/assets/latest/{major}/hotspot` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumAssetEntry {
    pub binary: AdoptiumBinaryInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumBinaryInfo {
    pub package: AdoptiumPackageInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumPackageInfo {
    pub link: String,
    pub name: String,
    pub checksum: String,
    pub size: u64,
}

impl MojangRuntimeCatalog {
    /// Looks up a Mojang runtime manifest reference by `(os, arch)` and component name,
    /// falling back to matching any component whose `version.name` matches `required_major`.
    pub fn resolve_entry(
        &self,
        os: HostOs,
        arch: TargetArch,
        component: Option<&str>,
        required_major: u32,
    ) -> Option<(&str, &MojangRuntimeEntry)> {
        let platform_map = self.0.get(mojang_platform_key(os, arch))?;

        if let Some(comp) = component {
            if let Some((comp_key, entries)) = platform_map.get_key_value(comp) {
                if let Some(entry) = entries.first() {
                    return Some((comp_key.as_str(), entry));
                }
            }
        }

        for (comp_name, entries) in platform_map {
            if let Some(entry) = entries.first() {
                if parse_java_major_from_version_str(&entry.version.name) == Some(required_major) {
                    return Some((comp_name.as_str(), entry));
                }
            }
        }
        None
    }
}
