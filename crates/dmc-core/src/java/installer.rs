use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use tar::Archive;
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::probe::{parse_java_major_from_version_str, HostOs};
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

/// Archive format supported for Adoptium / custom Java runtime installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

/// Verifies SHA-256 of an archive, extracts it safely into `dest_dir` (blocking zip-slip),
/// applies Unix `+x` permissions to Java binaries, and returns the located `java` executable path.
pub fn extract_verified_runtime_archive(
    archive_path: &Path,
    expected_sha256: Option<&str>,
    format: ArchiveFormat,
    dest_dir: &Path,
    os: HostOs,
) -> DmcResult<PathBuf> {
    if let Some(expected) = expected_sha256 {
        let actual = compute_file_sha256(archive_path)?;
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(DmcError::hash_mismatch(format!(
                "Java runtime archive SHA-256 mismatch: expected {expected}, got {actual}"
            )));
        }
    }

    std::fs::create_dir_all(dest_dir)?;

    match format {
        ArchiveFormat::Zip => extract_zip_safe(archive_path, dest_dir)?,
        ArchiveFormat::TarGz => extract_targz_safe(archive_path, dest_dir)?,
    }

    apply_unix_executable_permissions(dest_dir)?;

    locate_java_in_dir(dest_dir, os).ok_or_else(|| {
        DmcError::not_found(format!(
            "extracted Java runtime at {} contains no `{}` executable",
            dest_dir.display(),
            os.java_executable_name()
        ))
    })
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

fn safe_join_relative(base: &Path, rel: &Path) -> DmcResult<PathBuf> {
    let mut out = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DmcError::sandbox_violation(format!(
                    "unsafe archive entry path rejected: {}",
                    rel.display()
                )));
            }
        }
    }
    Ok(out)
}

fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> DmcResult<()> {
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)
        .map_err(|err| DmcError::invalid_params(format!("invalid ZIP runtime archive: {err}")))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|err| DmcError::internal(format!("failed reading ZIP entry: {err}")))?;
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(DmcError::sandbox_violation(format!(
                "unsafe ZIP entry path rejected: {}",
                entry.name()
            )));
        };
        let target = safe_join_relative(dest_dir, &enclosed)?;
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

fn extract_targz_safe(archive_path: &Path, dest_dir: &Path) -> DmcResult<()> {
    let file = File::open(archive_path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let rel_path = entry.path()?.into_owned();
        let target = safe_join_relative(dest_dir, &rel_path)?;
        if entry.header().entry_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

fn compute_file_sha256(path: &Path) -> DmcResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn locate_java_in_dir(root: &Path, os: HostOs) -> Option<PathBuf> {
    let exe = os.java_executable_name();
    find_first_java(root, exe, 0, 5)
}

fn find_first_java(dir: &Path, exe: &str, depth: usize, max_depth: usize) -> Option<PathBuf> {
    if depth > max_depth || !dir.is_dir() {
        return None;
    }
    let direct = dir.join("bin").join(exe);
    if direct.is_file() {
        return Some(direct);
    }
    let mac = dir.join("Contents").join("Home").join("bin").join(exe);
    if mac.is_file() {
        return Some(mac);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_first_java(&path, exe, depth + 1, max_depth) {
                return Some(found);
            }
        }
    }
    None
}

fn apply_unix_executable_permissions(root: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    {
        mark_bin_executables(root, 0, 5)?;
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
    Ok(())
}

#[cfg(unix)]
fn mark_bin_executables(dir: &Path, depth: usize, max_depth: usize) -> DmcResult<()> {
    if depth > max_depth || !dir.is_dir() {
        return Ok(());
    }
    if dir.file_name().and_then(|n| n.to_str()) == Some("bin") {
        for entry in std::fs::read_dir(dir)?.flatten() {
            let path = entry.path();
            if path.is_file() {
                set_unix_executable(&path)?;
            }
        }
    }
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            mark_bin_executables(&path, depth + 1, max_depth)?;
        }
    }
    Ok(())
}

fn set_unix_executable(path: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        let mode = perms.mode() | 0o755;
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_mojang_catalog_and_builds_adoptium_urls() {
        let json = r#"{
            "mac-os-arm64": {
                "java-runtime-delta": [
                    {
                        "manifest": { "sha1": "abc123", "size": 100, "url": "https://example.test/delta.json" },
                        "version": { "name": "21.0.5", "released": "2024-10-15T00:00:00+00:00" }
                    }
                ],
                "java-runtime-epsilon": [
                    {
                        "manifest": { "sha1": "def456", "size": 200, "url": "https://example.test/epsilon.json" },
                        "version": { "name": "25.0.1", "released": "2025-10-21T00:00:00+00:00" }
                    }
                ]
            }
        }"#;
        let catalog: MojangRuntimeCatalog = serde_json::from_str(json).expect("parse catalog");

        let (comp, entry) = catalog
            .resolve_entry(HostOs::MacOs, TargetArch::Arm64, None, 25)
            .expect("resolve java 25 by version");
        assert_eq!(comp, "java-runtime-epsilon");
        assert_eq!(entry.manifest.url, "https://example.test/epsilon.json");

        let url = adoptium_binary_url(25, HostOs::MacOs, TargetArch::Arm64);
        assert!(url.contains("/25/ga/mac/aarch64/jre/hotspot/normal/eclipse"));
    }

    #[test]
    fn extracts_verified_zip_runtime_and_sets_permissions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let zip_path = tmp.path().join("jre25.zip");
        {
            let file = File::create(&zip_path).expect("create zip");
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("jdk-25/bin/java", options)
                .expect("start entry");
            writer
                .write_all(b"#!/bin/sh\necho java 25\n")
                .expect("write");
            writer.finish().expect("finish zip");
        }

        let sha256 = compute_file_sha256(&zip_path).expect("hash zip");
        let dest = runtime_install_dir(tmp.path(), "java-runtime-epsilon", TargetArch::Arm64);

        let java_bin = extract_verified_runtime_archive(
            &zip_path,
            Some(&sha256),
            ArchiveFormat::Zip,
            &dest,
            HostOs::MacOs,
        )
        .expect("extract verified zip");
        assert!(java_bin.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&java_bin)
                .expect("meta")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "java binary must be executable on Unix");
        }

        // Bad SHA-256 must be rejected.
        let bad = extract_verified_runtime_archive(
            &zip_path,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            ArchiveFormat::Zip,
            &dest,
            HostOs::MacOs,
        )
        .expect_err("bad sha256 must fail");
        assert_eq!(bad.code, crate::error::ErrorCode::HashMismatch);
    }
}
