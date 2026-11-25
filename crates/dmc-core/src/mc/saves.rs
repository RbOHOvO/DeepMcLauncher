//! 实例快捷目录定位与存档扫描、ZIP 备份、暂存还原和 L3 删除。

use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use crate::error::{DmcError, DmcResult};
use crate::net::downloader::verify::compute_file_sha256_sync;
use crate::security::{evaluate_risk, resolve_in_sandbox, RiskTarget};
use crate::types::{RiskLevel, SandboxAccessMode::CoreInternal};
const MAX_ZIP_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 65_536;
const RESTORE_PREFIX: &str = ".restore-";

/// 存档列表中的单个真实目录及其基本状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveSummary {
    pub name: String,
    pub rel_path: PathBuf,
    pub size_bytes: u64,
    pub modified_at: Option<i64>,
    pub has_level_dat: bool,
    pub has_session_lock: bool,
}

/// 已完成的存档备份及其完整性信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveBackupRecord {
    pub save_name: String,
    pub backup_path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub created_at: i64,
}

/// 已完成的存档还原及覆盖前的保护备份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveRestoreOutcome {
    pub save_name: String,
    pub save_path: PathBuf,
    pub previous_backup: Option<SaveBackupRecord>,
}

/// 桌面快捷入口支持的实例子目录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
pub enum InstanceSubdirKind {
    Root, Mods, Config,
    Saves, Logs, CrashReports,
    Screenshots, ResourcePacks, ShaderPacks,
}

/// 定位实例根目录或快捷子目录，拦截越界链接；不存在的子目录仅返回路径。
pub fn resolve_instance_subdir(
    instance_root: &Path,
    kind: InstanceSubdirKind,
) -> DmcResult<PathBuf> {
    let subdir = match kind {
        InstanceSubdirKind::Root => "",
        InstanceSubdirKind::Mods => "mods",
        InstanceSubdirKind::Config => "config",
        InstanceSubdirKind::Saves => "saves",
        InstanceSubdirKind::Logs => "logs",
        InstanceSubdirKind::CrashReports => "crash-reports",
        InstanceSubdirKind::Screenshots => "screenshots",
        InstanceSubdirKind::ResourcePacks => "resourcepacks",
        InstanceSubdirKind::ShaderPacks => "shaderpacks",
    };
    let path = if subdir.is_empty() {
        instance_root.canonicalize()?
    } else {
        resolve_in_sandbox(instance_root, subdir, CoreInternal)?
    };
    is_directory(&path)?;
    Ok(path)
}

fn metadata(path: &Path) -> DmcResult<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(metadata) & 0x400 != 0 {
        return true;
    }
    metadata.is_symlink()
}

fn is_directory(path: &Path) -> DmcResult<bool> {
    match metadata(path)? {
        Some(meta) if is_link(&meta) || !meta.is_dir() => {
            Err(DmcError::sandbox_violation("Expected a real directory"))
        }
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

fn managed_dir(root: &Path, relative: &Path) -> DmcResult<PathBuf> {
    let root = root.canonicalize()?;
    let path = resolve_in_sandbox(&root, relative, CoreInternal)?;
    let mut lexical = root;
    for part in relative {
        lexical.push(part);
        is_directory(&lexical)?;
    }
    Ok(path)
}

fn save_relative(name: &str) -> DmcResult<PathBuf> {
    if !portable_component(name) || name.to_ascii_lowercase().starts_with(RESTORE_PREFIX) {
        return Err(DmcError::invalid_params("Invalid save directory name"));
    }
    Ok(Path::new("saves").join(name))
}

fn portable_component(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
}

fn walk(root: &Path, mut visit: impl FnMut(&Path, &Metadata) -> DmcResult<()>) -> DmcResult<()> {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            visit(&path, &meta)?;
            if meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}

/// 列出实例的真实存档目录，递归统计普通文件且跳过链接。
pub fn list_saves(instance_root: &Path) -> DmcResult<Vec<SaveSummary>> {
    let saves = managed_dir(instance_root, Path::new("saves"))?;
    if !is_directory(&saves)? {
        return Ok(Vec::new());
    }
    let mut summaries = Vec::new();
    for entry in fs::read_dir(saves)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_dir() || is_link(&meta) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(rel_path) = save_relative(&name) else {
            continue;
        };
        let mut size_bytes = 0_u64;
        walk(&entry.path(), |_, meta| {
            if meta.is_file() {
                size_bytes = size_bytes.saturating_add(meta.len());
            }
            Ok(())
        })?;
        let has_file = |name| {
            metadata(&entry.path().join(name))
                .map(|meta| meta.is_some_and(|meta| !is_link(&meta) && meta.is_file()))
        };
        let modified = meta.modified().ok().map(DateTime::<Utc>::from);
        summaries.push(SaveSummary {
            name,
            rel_path,
            size_bytes,
            modified_at: modified.map(|time| time.timestamp()),
            has_level_dat: has_file("level.dat")?,
            has_session_lock: has_file("session.lock")?,
        });
    }
    summaries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(summaries)
}

/// 备份存档中的普通文件与目录到原子发布的 ZIP，正式存档由调用方持实例锁。
pub fn backup_save(
    instance_root: &Path,
    save_name: &str,
    backup_dir_override: Option<&Path>,
) -> DmcResult<SaveBackupRecord> {
    let source = managed_dir(instance_root, &save_relative(save_name)?)?;
    fs::metadata(&source)?;
    let dir = match backup_dir_override {
        Some(path) => std::path::absolute(path)?,
        None => managed_dir(instance_root, Path::new(".dmc/save_backups"))?,
    };
    // 先检查离目标最近的真实祖先，避免在源存档中创建备份目录或打包临时文件。
    let ancestor = dir.ancestors().find_map(|path| path.canonicalize().ok());
    if ancestor.is_some_and(|path| path.starts_with(&source)) {
        return Err(DmcError::invalid_params("Backup path overlaps save"));
    }
    fs::create_dir_all(&dir)?;
    let (dir, created_at) = (dir.canonicalize()?, Utc::now().timestamp());
    let file_name = format!("{save_name}_{created_at}_{}.zip", Ulid::new());
    let backup_path = dir.join(&file_name);
    let temp = backup_path.with_extension("zip.tmp");
    let file = File::create_new(&temp)?;
    (|| {
        let file = write_backup(file, &source)?;
        file.sync_all()?;
        let size_bytes = file.metadata()?.len();
        drop(file);
        let sha256 = compute_file_sha256_sync(&temp)?;
        fs::rename(&temp, &backup_path)?;
        Ok(SaveBackupRecord {
            save_name: save_name.to_owned(),
            backup_path,
            file_name,
            size_bytes,
            sha256,
            created_at,
        })
    })()
    .inspect_err(|_| {
        let _ = fs::remove_file(temp);
    })
}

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

fn write_backup(file: File, source: &Path) -> DmcResult<File> {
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

/// 验证并暂存 ZIP 后还原存档，覆盖前保留备份；正式存档由调用方在桌面审批和实例锁内调用。
pub fn restore_save(
    instance_root: &Path,
    backup_zip_path: &Path,
    target_save_name: &str,
) -> DmcResult<SaveRestoreOutcome> {
    let target = managed_dir(instance_root, &save_relative(target_save_name)?)?;
    let saves = target.parent().expect("save has a parent");
    let mut archive = open_backup_zip(File::open(backup_zip_path)?)?;
    fs::create_dir_all(saves)?;
    let id = Ulid::new();
    let staging = saves.join(format!("{RESTORE_PREFIX}staging-{id}"));
    fs::create_dir(&staging)?;
    (|| {
        extract_backup(&mut archive, &staging)?;
        let previous_backup = is_directory(&target)?
            .then(|| backup_save(instance_root, target_save_name, None))
            .transpose()?;
        let previous = saves.join(format!("{RESTORE_PREFIX}previous-{id}"));
        replace_save(&target, &staging, &previous, previous_backup.is_some())?;
        Ok(SaveRestoreOutcome {
            save_name: target_save_name.to_owned(),
            save_path: target.clone(),
            previous_backup,
        })
    })()
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(staging);
    })
}

fn open_backup_zip(file: File) -> DmcResult<ZipArchive<File>> {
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

fn extract_backup(archive: &mut ZipArchive<File>, staging: &Path) -> DmcResult<()> {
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
            copy_bounded(entry, &mut File::create_new(path)?, &mut remaining)?;
        }
    }
    Ok(())
}

fn replace_save(target: &Path, staging: &Path, previous: &Path, had_save: bool) -> DmcResult<()> {
    if !had_save {
        return fs::rename(staging, target).map_err(Into::into);
    }
    fs::rename(target, previous)?;
    let publish = fs::rename(staging, target);
    if publish.is_ok() {
        let _ = fs::remove_dir_all(previous);
    } else if fs::rename(previous, target).is_err() {
        return Err(DmcError::internal("Old save and backup retained"));
    }
    publish.map_err(Into::into)
}

/// 在 L3 桌面审批后删除真实存档目录；调用方持有正式实例写锁。
pub fn delete_save(instance_root: &Path, save_name: &str, l3_approved: bool) -> DmcResult<()> {
    let relative = save_relative(save_name)?;
    let risk_target = RiskTarget::Instance {
        root: instance_root,
        relative: Some(&relative),
        is_clone: false,
    };
    if evaluate_risk("saves.delete", risk_target)? != RiskLevel::Critical || !l3_approved {
        return Err(DmcError::gui_not_connected(
            "Deleting a formal save requires L3 desktop approval",
        ));
    }
    fs::remove_dir_all(managed_dir(instance_root, &relative)?).map_err(Into::into)
}

#[cfg(test)]
#[path = "saves_tests.rs"]
mod tests;
