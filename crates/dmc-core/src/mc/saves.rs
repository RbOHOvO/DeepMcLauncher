//! 实例快捷目录定位与存档扫描、ZIP 备份、暂存还原和 L3 删除。

use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::Utc;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::error::{DmcError, DmcResult};
use crate::security::{evaluate_risk, resolve_in_sandbox, RiskTarget};
use crate::storage::dir_handle::BoundDir;
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::storage::paths::is_symlink_or_reparse;
use crate::types::{RiskLevel, SandboxAccessMode::CoreInternal};
#[path = "saves_archive.rs"]
mod archive;
#[path = "saves_nbt.rs"]
mod nbt;
#[path = "saves_recovery.rs"]
mod recovery;
#[path = "saves_scan.rs"]
mod scan;

use archive::{extract_backup, open_backup_zip, write_backup};
/// 恢复中断的存档覆盖事务。
pub(crate) use recovery::{recover_pending_save_restore, recover_save_restore_if_idle};
/// 只读扫描真实存档，供已检查恢复状态的应用入口调用。
pub(crate) use scan::scan_saves;
/// 在实例元数据目录内登记存档恢复事务的文件名。
pub(crate) const SAVE_RESTORE_JOURNAL: &str = "pending_save_restore.json";
const RESTORE_PREFIX: &str = ".restore-";

/// 存档列表中的单个真实目录及其基本状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveSummary {
    /// 存档目录名。
    pub name: String,
    /// 实例内的存档相对路径。
    pub rel_path: PathBuf,
    /// 文件总大小（字节）。
    pub size_bytes: u64,
    /// 目录最后修改的 Unix 时间。
    pub modified_at: Option<i64>,
    /// 是否存在主世界数据文件。
    pub has_level_dat: bool,
    /// 是否存在游戏会话锁文件。
    pub has_session_lock: bool,
    /// `level.dat` 中的世界展示名称。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_name: Option<String>,
    /// 游戏模式（0 生存 / 1 创造 / 2 冒险 / 3 旁观）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_type: Option<u8>,
    /// 是否为极限模式世界。
    #[serde(default)]
    pub hardcore: bool,
    /// 是否允许作弊指令。
    #[serde(default)]
    pub allow_commands: bool,
    /// 世界种子十进制字符串（优先 `WorldGenSettings.seed`，回退 `RandomSeed`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// 存档记录的游戏版本名（`Version.Name`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_name: Option<String>,
    /// 存档缩略图 `icon.png` 的 PNG Data URL。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_data_url: Option<String>,
}

/// 已完成的存档备份及其完整性信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveBackupRecord {
    /// 存档目录名。
    pub save_name: String,
    /// 备份 ZIP 的绝对路径。
    pub backup_path: PathBuf,
    /// 备份 ZIP 的文件名。
    pub file_name: String,
    /// 文件总大小（字节）。
    pub size_bytes: u64,
    /// 备份 ZIP 的 SHA-256。
    pub sha256: String,
    /// 备份创建的 Unix 时间。
    pub created_at: i64,
}

/// 已完成的存档还原及覆盖前的保护备份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveRestoreOutcome {
    /// 存档目录名。
    pub save_name: String,
    /// 还原后的存档路径。
    pub save_path: PathBuf,
    /// 覆盖前保存的旧存档备份。
    pub previous_backup: Option<SaveBackupRecord>,
}

/// 桌面快捷入口支持的实例子目录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstanceSubdirKind {
    /// 实例根目录。
    Root,
    /// 模组目录。
    Mods,
    /// 配置目录。
    Config,
    /// 存档目录。
    Saves,
    /// 游戏日志目录。
    Logs,
    /// 崩溃报告目录。
    CrashReports,
    /// 截图目录。
    Screenshots,
    /// 资源包目录。
    ResourcePacks,
    /// 光影包目录。
    ShaderPacks,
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

fn is_directory(path: &Path) -> DmcResult<bool> {
    match metadata(path)? {
        Some(meta) if is_symlink_or_reparse(&meta) || !meta.is_dir() => {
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
            let entry = entry?;
            let meta = entry.metadata()?;
            if is_symlink_or_reparse(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let path = entry.path();
            visit(&path, &meta)?;
            if meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}

/// 在调用方持有实例锁时恢复中断还原，再列出真实存档目录。
pub fn list_saves(instance_root: &Path) -> DmcResult<Vec<SaveSummary>> {
    recover_pending_save_restore(instance_root)?;
    scan_saves(instance_root)
}

/// 备份存档中的普通文件与目录到原子发布的 ZIP，正式存档由调用方持实例锁。
pub fn backup_save(
    instance_root: &Path,
    save_name: &str,
    backup_dir_override: Option<&Path>,
) -> DmcResult<SaveBackupRecord> {
    let source = managed_dir(instance_root, &save_relative(save_name)?)?;
    let bound_source = BoundDir::open(&source)?;
    let dir = match backup_dir_override {
        Some(path) => std::path::absolute(path)?,
        None => instance_root.canonicalize()?.join(".dmc/save_backups"),
    };
    // 先检查离目标最近的真实祖先，避免在源存档中创建备份目录或打包临时文件。
    let ancestor = dir.ancestors().find_map(|path| path.canonicalize().ok());
    if ancestor.is_some_and(|path| path.starts_with(bound_source.path())) {
        return Err(DmcError::invalid_params("Backup path overlaps save"));
    }
    let bound_dir = BoundDir::open_or_create(&dir)?;
    let created_at = Utc::now().timestamp();
    let file_name = format!("{save_name}_{created_at}_{}.zip", Ulid::new());
    let temp_name = format!(".{file_name}.tmp");
    let temp_target = bound_dir.try_clone()?.file(Path::new(&temp_name))?;
    let final_target = bound_dir.file(Path::new(&file_name))?;
    let backup_path = final_target.path();
    let file = temp_target.create_new()?;
    (|| {
        let file = write_backup(file, &bound_source)?;
        file.sync_all()?;
        let size_bytes = file.metadata()?.len();
        temp_target.rename_verified(&final_target, &file)?;
        drop(file);
        let sha256 = final_target
            .sha()?
            .ok_or_else(|| DmcError::not_found("Published save backup disappeared"))?;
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
        let _ = temp_target.unlink();
    })
}

/// 验证并暂存 ZIP 后还原存档，覆盖前保留备份；正式存档由调用方在桌面审批和实例锁内调用。
pub fn restore_save(
    instance_root: &Path,
    backup_zip_path: &Path,
    target_save_name: &str,
) -> DmcResult<SaveRestoreOutcome> {
    recover_pending_save_restore(instance_root)?;
    let target = managed_dir(instance_root, &save_relative(target_save_name)?)?;
    let saves = target
        .parent()
        .ok_or_else(|| DmcError::sandbox_violation("Save path missing parent directory"))?;
    let (zip_file, _) = open_regular_nofollow(backup_zip_path)?;
    let mut archive = open_backup_zip(zip_file)?;
    let bound_saves = BoundDir::open_or_create(saves)?;
    let id = Ulid::new();
    let restore = recovery::SaveRestoreJournal::new(target_save_name, id);
    let journal = restore.begin(instance_root)?;
    let mut extracting = true;
    (|| {
        let bound_staging = bound_saves.child(&restore.staged_name, true)?;
        extract_backup(&mut archive, &bound_staging)?;
        let previous_backup = is_directory(&target)?
            .then(|| backup_save(instance_root, target_save_name, None))
            .transpose()?;
        recovery::sync_staged(bound_saves.path(), bound_staging.path())?;
        drop(bound_staging);
        restore.publish(
            bound_saves.path(),
            &journal,
            previous_backup.is_some(),
            &mut extracting,
        )?;
        Ok(SaveRestoreOutcome {
            save_name: target_save_name.to_owned(),
            save_path: target.clone(),
            previous_backup,
        })
    })()
    .inspect_err(|_| {
        if extracting {
            let _ = recover_pending_save_restore(instance_root);
        }
    })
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
