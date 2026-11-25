//! Mojang 官方运行时清单与 Eclipse Adoptium (Temurin) 双源 Java 下载安装器。
//! Mojang official runtime manifest and Adoptium Temurin dual-source Java installer.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::java::archive::{
    apply_unix_executable_permissions, locate_java_in_dir, safe_join_relative, set_unix_executable,
};
use crate::java::platform::HostOs;
use crate::java::probe::parse_java_major_from_version_str;
use crate::types::{JavaInstallPlan, TargetArch};

pub use super::archive::{extract_verified_runtime_archive, ArchiveFormat};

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

/// Downloads and installs a Java runtime from an Adoptium/direct archive URL with SHA-256 check.
pub async fn install_java_archive_from_url(
    client: &reqwest::Client,
    url: &str,
    expected_sha256: Option<&str>,
    format: ArchiveFormat,
    dest_dir: &Path,
    os: HostOs,
    cancel: CancellationToken,
) -> DmcResult<PathBuf> {
    let tmp_dir = dest_dir
        .parent()
        .unwrap_or(dest_dir)
        .join(".tmp_java_downloads");
    std::fs::create_dir_all(&tmp_dir)?;
    let ext = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::TarGz => "tar.gz",
    };
    let archive_path = tmp_dir.join(format!("runtime_{}.{ext}", ulid::Ulid::new()));

    let fetch_fut =
        async {
            let resp =
                client.get(url).send().await.map_err(|err| {
                    DmcError::network(format!("Java runtime download failed: {err}"))
                })?;
            if !resp.status().is_success() {
                return Err(DmcError::network(format!(
                    "Java runtime server returned HTTP {}",
                    resp.status()
                )));
            }
            let bytes = resp.bytes().await.map_err(|err| {
                DmcError::network(format!("failed reading Java archive body: {err}"))
            })?;
            let mut f = File::create(&archive_path)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok::<(), DmcError>(())
        };

    tokio::select! {
        _ = cancel.cancelled() => {
            let _ = std::fs::remove_file(&archive_path);
            return Err(DmcError::cancelled("Java runtime download cancelled"));
        }
        res = fetch_fut => {
            if let Err(err) = res {
                let _ = std::fs::remove_file(&archive_path);
                return Err(err);
            }
        }
    }

    let installed =
        extract_verified_runtime_archive(&archive_path, expected_sha256, format, dest_dir, os);
    let _ = std::fs::remove_file(&archive_path);
    installed
}

/// Materializes a Mojang per-file Java runtime manifest into `dest_dir`, verifying SHA-1 per file.
pub async fn install_mojang_runtime_manifest(
    client: &reqwest::Client,
    manifest: &MojangRuntimeFileManifest,
    dest_dir: &Path,
    os: HostOs,
    cancel: CancellationToken,
) -> DmcResult<PathBuf> {
    std::fs::create_dir_all(dest_dir)?;

    for (rel_path, entry) in &manifest.files {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Mojang Java runtime install cancelled"));
        }
        let target_path = safe_join_relative(dest_dir, Path::new(rel_path))?;

        match entry.entry_type.as_str() {
            "directory" => {
                std::fs::create_dir_all(&target_path)?;
            }
            "file" => {
                let raw = entry.downloads.as_ref().ok_or_else(|| {
                    DmcError::invalid_params(format!("missing downloads for {rel_path}"))
                })?;
                if let Some(parent) = target_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let resp = client.get(&raw.raw.url).send().await.map_err(|err| {
                    DmcError::network(format!("failed fetching runtime file {rel_path}: {err}"))
                })?;
                if !resp.status().is_success() {
                    return Err(DmcError::network(format!(
                        "runtime file {rel_path} returned HTTP {}",
                        resp.status()
                    )));
                }
                let bytes = resp.bytes().await.map_err(|err| {
                    DmcError::network(format!("failed reading runtime file {rel_path}: {err}"))
                })?;
                let actual_sha1 = hex::encode(Sha1::digest(&bytes));
                if !actual_sha1.eq_ignore_ascii_case(&raw.raw.sha1) {
                    return Err(DmcError::hash_mismatch(format!(
                        "SHA-1 mismatch for {rel_path}: expected {}, got {actual_sha1}",
                        raw.raw.sha1
                    )));
                }
                std::fs::write(&target_path, &bytes)?;
                if entry.executable {
                    set_unix_executable(&target_path)?;
                }
            }
            "link" =>
            {
                #[cfg(unix)]
                if let Some(link_target) = &entry.target {
                    if let Some(parent) = target_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let _ = std::fs::remove_file(&target_path);
                    std::os::unix::fs::symlink(link_target, &target_path)?;
                }
            }
            _ => {}
        }
    }

    apply_unix_executable_permissions(dest_dir)?;

    locate_java_in_dir(dest_dir, os).ok_or_else(|| {
        DmcError::not_found(format!(
            "Mojang runtime at {} contains no `{}` executable",
            dest_dir.display(),
            os.java_executable_name()
        ))
    })
}

/// High-level helper: resolves the target install directory for a `JavaInstallPlan`.
pub fn plan_target_dir(data_root: &Path, plan: &JavaInstallPlan) -> PathBuf {
    let component = plan
        .component_name
        .clone()
        .unwrap_or_else(|| format!("java-{}", plan.required_major));
    runtime_install_dir(data_root, &component, plan.target_arch)
}
