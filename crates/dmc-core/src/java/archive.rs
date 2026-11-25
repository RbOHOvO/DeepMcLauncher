//! Java 运行时压缩包安全解压（`.staging-<ulid>` 原子切换、两遍防软链逃逸与 `jspawnhelper` 赋权）。
//! Safe runtime archive extraction with atomic staging, two-pass symlink confinement, and Unix `+x`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use tar::Archive;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostOs;
pub(crate) use crate::net::downloader::verify::compute_file_sha256_sync as compute_file_sha256;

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
    let step = extract_into_staging(archive_path, format, &staging_dir, os)
        .and_then(|rel_java| commit_staging_dir(&staging_dir, dest_dir).map(|()| rel_java));
    match step {
        Ok(rel_java) => Ok(dest_dir.join(rel_java)),
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging_dir);
            Err(err)
        }
    }
}

fn extract_into_staging(
    archive_path: &Path,
    format: ArchiveFormat,
    staging_dir: &Path,
    os: HostOs,
) -> DmcResult<PathBuf> {
    match format {
        ArchiveFormat::Zip => extract_zip_safe(archive_path, staging_dir)?,
        ArchiveFormat::TarGz => extract_targz_safe(archive_path, staging_dir)?,
    }
    apply_unix_executable_permissions(staging_dir)?;
    let exe = os.java_executable_name();
    let staged_java = locate_java_in_dir(staging_dir, os).ok_or_else(|| {
        DmcError::not_found(format!(
            "extracted Java runtime contains no `{exe}` executable"
        ))
    })?;
    staged_java
        .strip_prefix(staging_dir)
        .map(Path::to_path_buf)
        .map_err(|_| DmcError::internal("located Java path outside staging directory"))
}

fn sibling_temp_path(dest_dir: &Path, tag: &str) -> DmcResult<PathBuf> {
    let parent = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = dest_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("runtime");
    Ok(parent.join(format!(".{name}.{tag}-{}", ulid::Ulid::new())))
}

pub(crate) fn create_staging_dir(dest_dir: &Path) -> DmcResult<PathBuf> {
    let staging = sibling_temp_path(dest_dir, "staging")?;
    std::fs::create_dir_all(&staging)?;
    Ok(staging)
}

pub(crate) fn commit_staging_dir(staging_dir: &Path, dest_dir: &Path) -> DmcResult<()> {
    let backup = sibling_temp_path(dest_dir, "old")?;
    if dest_dir.exists() {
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
        DmcError::sandbox_violation(format!("symlink outside root: {}", link_path.display()))
    })?;
    let mut stack: Vec<OsString> = rel_link
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();

    for comp in Path::new(raw_target).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg.to_os_string()),
            Component::ParentDir if stack.pop().is_none() => {
                return Err(DmcError::sandbox_violation(format!(
                    "symlink target `{raw_target}` escapes runtime directory"
                )));
            }
            Component::ParentDir => {}
            Component::RootDir | Component::Prefix(_) => {
                return Err(DmcError::sandbox_violation(format!(
                    "absolute symlink target `{raw_target}` rejected"
                )));
            }
        }
    }
    Ok(())
}

fn ensure_no_symlink_ancestors(
    root_dir: &Path,
    dir: &Path,
    symlink_set: &HashSet<PathBuf>,
) -> DmcResult<()> {
    let rel = dir.strip_prefix(root_dir).map_err(|_| {
        DmcError::sandbox_violation(format!("path escapes runtime root: {}", dir.display()))
    })?;
    let mut cur = root_dir.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if symlink_set.contains(&cur)
            || std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(DmcError::sandbox_violation(format!(
                "symlink ancestor traversal rejected at {}",
                cur.display()
            )));
        }
    }
    Ok(())
}

fn write_regular_entry(target: &Path, reader: &mut impl Read, mode: Option<u32>) -> DmcResult<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = File::create(target)?;
    std::io::copy(reader, &mut out)?;
    drop(out);
    if mode.is_some_and(|m| m & 0o111 != 0) {
        set_unix_executable(target)?;
    }
    Ok(())
}

fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> DmcResult<()> {
    let mut archive = ZipArchive::new(File::open(archive_path)?)
        .map_err(|err| DmcError::invalid_params(format!("invalid ZIP runtime archive: {err}")))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|err| DmcError::internal(format!("failed reading ZIP entry: {err}")))?;
        let enclosed = entry.enclosed_name().ok_or_else(|| {
            DmcError::sandbox_violation(format!("unsafe ZIP entry rejected: {}", entry.name()))
        })?;
        let target = safe_join_relative(dest_dir, &enclosed)?;
        let mode = entry.unix_mode();
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            write_regular_entry(&target, &mut entry, mode)?;
        }
    }
    Ok(())
}

/// Two-pass `.tar.gz` extraction: Pass 1 rejects hardlinks and writes ONLY real directories/files;
/// Pass 2 validates zero symlink ancestors + canonical confinement before materializing symlinks.
fn extract_targz_safe(archive_path: &Path, dest_dir: &Path) -> DmcResult<()> {
    let mut archive = Archive::new(GzDecoder::new(File::open(archive_path)?));
    let mut deferred_symlinks: Vec<(PathBuf, PathBuf)> = Vec::new();

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let rel_path = entry.path()?.into_owned();
        let target = safe_join_relative(dest_dir, &rel_path)?;
        let entry_type = entry.header().entry_type();
        let mode = entry.header().mode().ok();

        if entry_type.is_hard_link() {
            return Err(DmcError::sandbox_violation(format!(
                "hard link entry rejected in runtime archive: {}",
                rel_path.display()
            )));
        } else if entry_type.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry_type.is_file() {
            write_regular_entry(&target, &mut entry, mode)?;
        } else if entry_type.is_symlink() {
            let link_dest = entry
                .link_name()?
                .ok_or_else(|| DmcError::sandbox_violation("empty symlink target rejected"))?;
            validate_symlink_target_in_root(dest_dir, &target, &link_dest.to_string_lossy())?;
            deferred_symlinks.push((target, link_dest.into_owned()));
        }
    }

    if !deferred_symlinks.is_empty() {
        finalize_symlinks(dest_dir, &deferred_symlinks)?;
    }
    Ok(())
}

fn finalize_symlinks(dest_dir: &Path, deferred: &[(PathBuf, PathBuf)]) -> DmcResult<()> {
    let symlink_set: HashSet<PathBuf> = deferred.iter().map(|(t, _)| t.clone()).collect();
    #[cfg(unix)]
    let canon_root = std::fs::canonicalize(dest_dir)?;

    for (target, link_dest) in deferred {
        let parent = target
            .parent()
            .ok_or_else(|| DmcError::sandbox_violation("symlink missing parent directory"))?;
        ensure_no_symlink_ancestors(dest_dir, parent, &symlink_set)?;
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.is_dir()) {
            return Err(DmcError::sandbox_violation(
                "symlink collides with directory",
            ));
        }
        #[cfg(unix)]
        {
            std::fs::create_dir_all(parent)?;
            let canon_parent = std::fs::canonicalize(parent)?;
            if !canon_parent.starts_with(&canon_root) {
                return Err(DmcError::sandbox_violation("symlink parent escaped root"));
            }
            let name = target
                .file_name()
                .ok_or_else(|| DmcError::sandbox_violation("invalid symlink file name"))?;
            validate_symlink_target_in_root(
                &canon_root,
                &canon_parent.join(name),
                &link_dest.to_string_lossy(),
            )?;
            if std::fs::symlink_metadata(target).is_ok() {
                let _ = std::fs::remove_file(target);
            }
            std::os::unix::fs::symlink(link_dest, target)?;
        }
        #[cfg(not(unix))]
        let _ = link_dest;
    }
    #[cfg(unix)]
    for (target, _) in deferred {
        if std::fs::canonicalize(target).is_ok_and(|r| !r.starts_with(&canon_root)) {
            return Err(DmcError::sandbox_violation("chained symlink escaped root"));
        }
    }
    Ok(())
}

pub(crate) fn locate_java_in_dir(root: &Path, os: HostOs) -> Option<PathBuf> {
    collect_java_binaries_under(root, os.java_executable_name(), 5, true)
        .into_iter()
        .next()
}

/// Shared bounded-depth Java binary finder used by both `archive` and `probe`.
pub(crate) fn collect_java_binaries_under(
    root: &Path,
    exe_name: &str,
    max_depth: usize,
    stop_after_first: bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > max_depth || !dir.is_dir() {
            continue;
        }
        if let Some(found) = ["bin", "Contents/Home/bin"]
            .into_iter()
            .map(|rel| dir.join(rel).join(exe_name))
            .find(|p| p.is_file())
        {
            out.push(found);
            if stop_after_first {
                break;
            }
            continue;
        }
        if depth < max_depth {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for p in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                    stack.push((p, depth + 1));
                }
            }
        }
    }
    out
}

pub(crate) fn apply_unix_executable_permissions(root: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    mark_runtime_executables(root, 0, 6)?;
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

#[cfg(unix)]
fn mark_runtime_executables(dir: &Path, depth: usize, max_depth: usize) -> DmcResult<()> {
    if depth > max_depth || !dir.is_dir() {
        return Ok(());
    }
    let name = dir.file_name().and_then(|n| n.to_str());
    if name == Some("lib") {
        for p in ["jspawnhelper", "jexec"].map(|h| dir.join(h)) {
            if p.symlink_metadata().is_ok_and(|m| m.is_file()) {
                set_unix_executable(&p)?;
            }
        }
    }
    for entry in std::fs::read_dir(dir)?.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if name == Some("bin") && ft.is_file() {
            set_unix_executable(&entry.path())?;
        } else if ft.is_dir() {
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
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
