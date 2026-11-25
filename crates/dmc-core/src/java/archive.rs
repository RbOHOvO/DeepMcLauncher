//! Java 运行时压缩包安全解压（`.staging-<ulid>` 原子切换、软链防逃逸与 `jspawnhelper` 可执行位修复）。
//! Safe runtime archive extraction with atomic staging, symlink confinement, and Unix `+x` modes.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::Archive;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostOs;
use crate::net::downloader::verify::compute_file_sha256_sync;

/// Archive format supported for Adoptium / custom Java runtime installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
}

/// Verifies SHA-256 of an archive (when provided), extracts into a sibling `.staging-<ulid>`
/// directory, restores Unix executable bits (including `lib/jspawnhelper`), and atomically swaps
/// into `dest_dir`, returning the located `java` executable path.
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

    let staging_dir = create_staging_dir(dest_dir)?;
    let extract_res = (|| -> DmcResult<PathBuf> {
        match format {
            ArchiveFormat::Zip => extract_zip_safe(archive_path, &staging_dir)?,
            ArchiveFormat::TarGz => extract_targz_safe(archive_path, &staging_dir)?,
        }
        apply_unix_executable_permissions(&staging_dir)?;
        let staged_java = locate_java_in_dir(&staging_dir, os).ok_or_else(|| {
            DmcError::not_found(format!(
                "extracted Java runtime contains no `{}` executable",
                os.java_executable_name()
            ))
        })?;
        let rel_java = staged_java
            .strip_prefix(&staging_dir)
            .map(Path::to_path_buf)
            .map_err(|_| DmcError::internal("located Java path outside staging directory"))?;
        Ok(rel_java)
    })();

    match extract_res {
        Ok(rel_java) => {
            if let Err(err) = commit_staging_dir(&staging_dir, dest_dir) {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
            Ok(dest_dir.join(rel_java))
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging_dir);
            Err(err)
        }
    }
}

pub(crate) fn create_staging_dir(dest_dir: &Path) -> DmcResult<PathBuf> {
    let parent = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let base_name = dest_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("runtime");
    let staging = parent.join(format!(".{base_name}.staging-{}", ulid::Ulid::new()));
    std::fs::create_dir_all(&staging)?;
    Ok(staging)
}

pub(crate) fn commit_staging_dir(staging_dir: &Path, dest_dir: &Path) -> DmcResult<()> {
    let parent = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    if dest_dir.exists() {
        let base_name = dest_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("runtime");
        let backup = parent.join(format!(".{base_name}.old-{}", ulid::Ulid::new()));
        std::fs::rename(dest_dir, &backup)?;
        if let Err(err) = std::fs::rename(staging_dir, dest_dir) {
            let _ = std::fs::rename(&backup, dest_dir);
            return Err(DmcError::from(err));
        }
        let _ = std::fs::remove_dir_all(&backup);
    } else {
        std::fs::rename(staging_dir, dest_dir)?;
    }
    Ok(())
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

/// Validates that a relative symlink target created at `link_path` never escapes `root_dir`.
pub(crate) fn validate_symlink_target_in_root(
    root_dir: &Path,
    link_path: &Path,
    raw_target: &str,
) -> DmcResult<()> {
    if raw_target.trim().is_empty() {
        return Err(DmcError::sandbox_violation("empty symlink target rejected"));
    }
    let rel_link = link_path.strip_prefix(root_dir).map_err(|_| {
        DmcError::sandbox_violation(format!(
            "symlink location outside runtime root: {}",
            link_path.display()
        ))
    })?;

    let mut stack: Vec<OsString> = rel_link
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_os_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    for comp in Path::new(raw_target).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg.to_os_string()),
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(DmcError::sandbox_violation(format!(
                        "symlink target `{raw_target}` escapes runtime directory"
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(DmcError::sandbox_violation(format!(
                    "absolute symlink target `{raw_target}` rejected"
                )));
            }
        }
    }
    Ok(())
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
        let unix_mode = entry.unix_mode();
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
            drop(out);
            if unix_mode.is_some_and(|m| m & 0o111 != 0) {
                set_unix_executable(&target)?;
            }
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
        let entry_type = entry.header().entry_type();
        let mode = entry.header().mode().ok();

        if entry_type.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry_type.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            std::io::copy(&mut entry, &mut out)?;
            drop(out);
            if mode.is_some_and(|m| m & 0o111 != 0) {
                set_unix_executable(&target)?;
            }
        } else if entry_type.is_symlink() {
            #[cfg(unix)]
            if let Some(link_dest) = entry.link_name()? {
                let raw_link = link_dest.to_string_lossy();
                validate_symlink_target_in_root(dest_dir, &target, &raw_link)?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let _ = std::fs::remove_file(&target);
                std::os::unix::fs::symlink(link_dest.as_ref(), &target)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn compute_file_sha256(path: &Path) -> DmcResult<String> {
    compute_file_sha256_sync(path)
}

pub(crate) fn locate_java_in_dir(root: &Path, os: HostOs) -> Option<PathBuf> {
    collect_java_binaries_under(root, os.java_executable_name(), 5, true)
        .into_iter()
        .next()
}

/// Shared bounded-depth Java binary finder used by both `archive` and `probe`.
pub(crate) fn collect_java_binaries_under(
    dir: &Path,
    exe_name: &str,
    max_depth: usize,
    stop_after_first: bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_java_recursive(dir, exe_name, 0, max_depth, stop_after_first, &mut out);
    out
}

fn collect_java_recursive(
    dir: &Path,
    exe_name: &str,
    depth: usize,
    max_depth: usize,
    stop_after_first: bool,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth || !dir.is_dir() || (stop_after_first && !out.is_empty()) {
        return;
    }

    let direct = dir.join("bin").join(exe_name);
    if direct.is_file() {
        out.push(direct);
        return;
    }
    let mac = dir.join("Contents").join("Home").join("bin").join(exe_name);
    if mac.is_file() {
        out.push(mac);
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if stop_after_first && !out.is_empty() {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_java_recursive(&path, exe_name, depth + 1, max_depth, stop_after_first, out);
        }
    }
}

pub(crate) fn apply_unix_executable_permissions(root: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    {
        mark_runtime_executables(root, 0, 6)?;
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
    Ok(())
}

#[cfg(unix)]
fn mark_runtime_executables(dir: &Path, depth: usize, max_depth: usize) -> DmcResult<()> {
    if depth > max_depth || !dir.is_dir() {
        return Ok(());
    }
    let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if dir_name == "bin" {
        for entry in std::fs::read_dir(dir)?.flatten() {
            let path = entry.path();
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                set_unix_executable(&path)?;
            }
        }
    } else if dir_name == "lib" {
        for helper in ["jspawnhelper", "jexec"] {
            let helper_path = dir.join(helper);
            if helper_path
                .symlink_metadata()
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                set_unix_executable(&helper_path)?;
            }
        }
    }

    for entry in std::fs::read_dir(dir)?.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            mark_runtime_executables(&entry.path(), depth + 1, max_depth)?;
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
