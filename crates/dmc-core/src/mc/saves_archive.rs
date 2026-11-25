//! 存档 ZIP 的大小约束、目录校验与安全解压。

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use super::{portable_component, resolve_in_sandbox, walk, CoreInternal};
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

/// 打包安全存档树。
pub(super) fn write_backup(file: File, source: &Path) -> DmcResult<File> {
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let (mut remaining, mut count) = (MAX_ZIP_BYTES, 0);
    walk(source, |path, meta| {
        count += 1;
        if count > MAX_ZIP_ENTRIES || (meta.is_file() && meta.len() > remaining) {
            return Err(archive_limit());
        }
        let relative = path.strip_prefix(source).expect("walked save directory");
        let name = relative
            .to_str()
            .ok_or_else(|| DmcError::invalid_params("Invalid save ZIP name"))?;
        if !relative
            .iter()
            .all(|part| part.to_str().is_some_and(portable_component))
        {
            return Err(DmcError::invalid_params("Invalid save ZIP name"));
        }
        resolve_in_sandbox(source, relative, CoreInternal)?;
        let name = name.replace(std::path::MAIN_SEPARATOR, "/");
        if meta.is_dir() {
            zip.add_directory(name, options).map_err(archive_error)?;
        } else {
            zip.start_file(name, options).map_err(archive_error)?;
            copy_bounded(File::open(path)?, &mut zip, &mut remaining)?;
        }
        Ok(())
    })?;
    zip.finish().map_err(archive_error)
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

/// 验证、解压并刷盘每个暂存文件。
pub(super) fn extract_backup(archive: &mut ZipArchive<File>, staging: &Path) -> DmcResult<()> {
    let mut remaining = MAX_ZIP_BYTES;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(archive_error)?;
        let invalid = || DmcError::sandbox_violation("Unsafe save ZIP entry");
        let name = std::str::from_utf8(entry.name_raw()).map_err(|_| invalid())?;
        let path = name.strip_suffix('/').unwrap_or(name);
        if entry.is_symlink() || !path.split('/').all(portable_component) {
            return Err(invalid());
        }
        let path = resolve_in_sandbox(staging, path, CoreInternal)?;
        let (is_dir, size) = (entry.is_dir(), entry.size());
        if size > remaining || (is_dir && size != 0) {
            return Err(archive_limit());
        }
        if is_dir {
            fs::create_dir_all(path)?;
        } else {
            fs::create_dir_all(path.parent().expect("ZIP parent"))?;
            let mut file = File::create_new(path)?;
            copy_bounded(entry, &mut file, &mut remaining)?;
            file.sync_all()?;
        }
    }
    Ok(())
}
