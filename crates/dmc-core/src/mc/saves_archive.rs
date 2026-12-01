//! 存档 ZIP 的大小约束、绑定目录句柄遍历打包与防软链安全解压。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use super::{portable_component, resolve_in_sandbox, CoreInternal};
use crate::storage::dir_handle::{BoundChildKind, BoundDir};
use crate::{DmcError, DmcResult};

/// 存档 ZIP 的最大解压总大小。
pub(super) const MAX_ZIP_BYTES: u64 = 512 * 1024 * 1024;
/// 存档 ZIP 的最大条目数。
pub(super) const MAX_ZIP_ENTRIES: usize = 65_536;

fn archive_error(err: zip::result::ZipError) -> DmcError {
    match err {
        zip::result::ZipError::Io(err) => err.into(),
        _ => DmcError::invalid_params("Invalid or unsupported save ZIP"),
    }
}
fn archive_limit() -> DmcError {
    DmcError::invalid_params("Save ZIP exceeds its entry or uncompressed size limit")
}

fn copy_bounded(input: impl Read, output: &mut impl Write, remaining: &mut u64) -> DmcResult<()> {
    let copied = io::copy(&mut input.take(*remaining + 1), output)?;
    *remaining = remaining.checked_sub(copied).ok_or_else(archive_limit)?;
    Ok(())
}

/// 通过已绑定的 `BoundDir` 直接读取已核验目录与文件句柄写入备份 ZIP（零按路径重开竞态）。
pub(super) fn write_backup(file: File, bound_source: &BoundDir) -> DmcResult<File> {
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let (mut remaining, mut count) = (MAX_ZIP_BYTES, 0usize);
    write_backup_dir_bound(
        bound_source,
        "",
        &mut zip,
        options,
        &mut remaining,
        &mut count,
    )?;
    zip.finish().map_err(archive_error)
}

fn write_backup_dir_bound(
    dir: &BoundDir,
    rel_prefix: &str,
    zip: &mut ZipWriter<File>,
    options: SimpleFileOptions,
    remaining: &mut u64,
    count: &mut usize,
) -> DmcResult<()> {
    for name in dir.sorted_entry_names()? {
        if !portable_component(&name) {
            return Err(DmcError::invalid_params("Invalid save ZIP name"));
        }
        let zip_name = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        match dir.open_child_entry(&name)? {
            BoundChildKind::Dir(child_dir) => {
                *count += 1;
                if *count > MAX_ZIP_ENTRIES {
                    return Err(archive_limit());
                }
                zip.add_directory(&zip_name, options)
                    .map_err(archive_error)?;
                write_backup_dir_bound(&child_dir, &zip_name, zip, options, remaining, count)?;
            }
            BoundChildKind::File(src_file, len) => {
                *count += 1;
                if *count > MAX_ZIP_ENTRIES || len > *remaining {
                    return Err(archive_limit());
                }
                zip.start_file(&zip_name, options).map_err(archive_error)?;
                copy_bounded(src_file, zip, remaining)?;
            }
            _ => continue,
        }
    }
    Ok(())
}

/// 打开并检查 ZIP 中央目录。
pub(super) fn open_backup_zip(file: File) -> DmcResult<ZipArchive<File>> {
    let mut central = file.try_clone()?;
    let archive = ZipArchive::new(file).map_err(archive_error)?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(archive_limit());
    }
    // zip 的索引会折叠同名条目，逐条走过中央目录以拒绝被折叠的条目。
    central.seek(SeekFrom::Start(archive.central_directory_start()))?;
    let mut header = [0; 46];
    for _ in 0..archive.len() {
        central.read_exact(&mut header)?;
        let lengths =
            [28, 30, 32].map(|offset| u16::from_le_bytes([header[offset], header[offset + 1]]));
        central.seek_relative(lengths.into_iter().map(i64::from).sum())?;
    }
    central.read_exact(&mut header[..4])?;
    if header.starts_with(b"PK\x01\x02") {
        return Err(DmcError::invalid_params("Duplicate ZIP entry names"));
    }
    Ok(archive)
}

/// 通过已绑定的暂存目录 `BoundDir` 逐级验证、创建目录并独占写出每个暂存文件（拒绝跟随任何软链或重解析点）。
pub(super) fn extract_backup(
    archive: &mut ZipArchive<File>,
    bound_staging: &BoundDir,
) -> DmcResult<()> {
    let mut remaining = MAX_ZIP_BYTES;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(archive_error)?;
        let invalid = || DmcError::sandbox_violation("Unsafe save ZIP entry");
        let name = std::str::from_utf8(entry.name_raw()).map_err(|_| invalid())?;
        let path = name.strip_suffix('/').unwrap_or(name);
        if entry.is_symlink() || path.is_empty() || !path.split('/').all(portable_component) {
            return Err(invalid());
        }
        resolve_in_sandbox(bound_staging.path(), path, CoreInternal)?;
        let (is_dir, size) = (entry.is_dir(), entry.size());
        if size > remaining || (is_dir && size != 0) {
            return Err(archive_limit());
        }
        if is_dir {
            bound_staging.ensure_subdir(Path::new(path))?;
        } else {
            let target = bound_staging.target(Path::new(path), true)?;
            let mut file = target.create_new()?;
            copy_bounded(entry, &mut file, &mut remaining)?;
            file.sync_all()?;
        }
    }
    Ok(())
}
