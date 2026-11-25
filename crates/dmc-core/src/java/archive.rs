//! Java 运行时压缩包（ZIP / `.tar.gz`）防越界安全解压、SHA-256 校验与 Unix 可执行权限修复。
//! Safe runtime archive extraction (blocking Zip-Slip), SHA-256 verification, and executable bits.

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};
use tar::Archive;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostOs;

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

pub(crate) fn safe_join_relative(base: &Path, rel: &Path) -> DmcResult<PathBuf> {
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

pub(crate) fn compute_file_sha256(path: &Path) -> DmcResult<String> {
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

pub(crate) fn locate_java_in_dir(root: &Path, os: HostOs) -> Option<PathBuf> {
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

pub(crate) fn apply_unix_executable_permissions(root: &Path) -> DmcResult<()> {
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

pub(crate) fn set_unix_executable(path: &Path) -> DmcResult<()> {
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
