//! 扫描并迁移外部 `.minecraft` 目录（兼容 PCL2、HMCL 与官方启动器版本清单及隔离/共享布局）。
//!
//! 只读扫描逻辑拆至 `external_import_parse.rs`；本模块通过 `BoundDir` 逐段绑定源与目标句柄复制玩家内容，
//! 预检阶段显式传播枚举、元数据与 `> 512 MiB` 超限错误（附相对路径），严禁静默漏迁任何已选普通文件。

#[path = "external_import_parse.rs"]
mod parse;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use self::parse::{inspect_version_dir, is_real_dir, resolve_version_content_root};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::{EventBus, TaskProgressItem};
use crate::storage::dir_handle::BoundDir;
use crate::storage::paths::is_symlink_or_reparse;
use crate::types::LoaderKind;

const MAX_IMPORT_FILES: usize = 50_000;
const MAX_SINGLE_FILE_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_EMIT_INTERVAL_MS: u128 = 120;

/// 外部 `.minecraft` 中扫描到的单个可迁移版本摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalMcVersionEntry {
    /// 外部版本目录名（作为默认导入名称与目标 ID 查找键）。
    pub version_id: String,
    /// 该版本 JSON 所在的版本目录路径。
    pub version_dir: PathBuf,
    /// 识别出的 Minecraft 游戏版本号（如 `1.21.1`）。
    pub mc_version: String,
    /// 识别出的模组加载器类型。
    pub loader: LoaderKind,
    /// 识别出的加载器版本号（原版为空字符串）。
    pub loader_version: String,
    /// 是否开启了版本隔离（即 `<ver_dir>/mods` 或 `<ver_dir>/saves` 存在）。
    pub isolated: bool,
    /// 可迁移模组数量（`.jar` / `.jar.disabled`）。
    pub mods_count: usize,
    /// 可迁移世界存档目录数量。
    pub saves_count: usize,
    /// 是否存在 `config`（或 `defaultconfigs`）目录。
    pub has_config: bool,
    /// 是否存在 `resourcepacks` 目录。
    pub has_resourcepacks: bool,
    /// 是否存在 `shaderpacks` 目录。
    pub has_shaderpacks: bool,
}

/// 扫描外部 `.minecraft` 根目录（含 `versions/*/`）或单个独立版本目录（含 `<name>.json`）。
pub fn scan_external_minecraft_dir(mc_root: &Path) -> DmcResult<Vec<ExternalMcVersionEntry>> {
    let canonical_root = validate_mc_root(mc_root)?;
    let versions_dir = canonical_root.join("versions");
    let mut entries = Vec::new();

    if is_real_dir(&versions_dir) {
        for item in fs::read_dir(&versions_dir)? {
            let item = item?;
            let path = item.path();
            if !is_real_dir(&path) {
                continue;
            }
            let Some(ver_id) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(parsed) = inspect_version_dir(&canonical_root, &path, &ver_id, false) {
                entries.push(parsed);
            }
        }
    }

    if entries.is_empty() {
        if let Some(dir_name) = canonical_root.file_name().and_then(|n| n.to_str()) {
            if let Some(parsed) =
                inspect_version_dir(&canonical_root, &canonical_root, dir_name, true)
            {
                entries.push(parsed);
            }
        }
    }

    entries.sort_by(|a, b| a.version_id.cmp(&b.version_id));
    Ok(entries)
}

fn validate_mc_root(mc_root: &Path) -> DmcResult<PathBuf> {
    let root_meta = fs::symlink_metadata(mc_root)
        .map_err(|_| DmcError::not_found("指定的 .minecraft 目录不存在。"))?;
    if is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(DmcError::invalid_params(
            "mc_dir 必须是一个真实存在的目录。",
        ));
    }
    Ok(mc_root.canonicalize()?)
}

/// 将外部 `.minecraft` 指定版本的玩家内容安全复制到新建实例根目录，返回复制文件总数。
pub fn copy_external_version_contents(
    mc_root: &Path,
    version_id: &str,
    target_instance_root: &Path,
    include_saves: bool,
    events: Option<&EventBus>,
    cancel: &CancellationToken,
) -> DmcResult<usize> {
    copy_external_version_contents_with_call_id(
        mc_root,
        version_id,
        target_instance_root,
        include_saves,
        None,
        events,
        cancel,
    )
}

/// 将外部 `.minecraft` 指定版本内容通过 `BoundDir` 安全复制到新建实例根目录，并附带可选命令 `call_id`。
pub fn copy_external_version_contents_with_call_id(
    mc_root: &Path,
    version_id: &str,
    target_instance_root: &Path,
    include_saves: bool,
    call_id: Option<&str>,
    events: Option<&EventBus>,
    cancel: &CancellationToken,
) -> DmcResult<usize> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("外部版本迁移已取消。"));
    }
    let canonical_root = validate_mc_root(mc_root)?;
    let source_root =
        resolve_version_content_root(&canonical_root, version_id).ok_or_else(|| {
            DmcError::not_found(format!("在 .minecraft 中未找到版本「{version_id}」。"))
        })?;
    let bound_source = BoundDir::open_trusted_root(&source_root)?;
    let bound_target = BoundDir::open_trusted_root(target_instance_root)?;
    if bound_target.path().starts_with(bound_source.path()) {
        return Err(DmcError::invalid_params("目标实例目录不能位于源目录内部。"));
    }

    let files = collect_copy_files_bound(&bound_source, include_saves)?;
    let total_files = files.len();
    let total_bytes: u64 = files.iter().map(|(_, sz)| *sz).sum();
    let task_id = format!("ext_import_{}", Ulid::new());
    let call_id_owned = call_id.map(str::to_owned);
    let started = Instant::now();
    let mut last_emit = Instant::now();

    let item =
        |completed_bytes: u64, speed: u64, completed_files: usize, status: &str| TaskProgressItem {
            task_id: task_id.clone(),
            label: "instance.import_external_mc".to_owned(),
            instance_id: None,
            call_id: call_id_owned.clone(),
            completed_bytes,
            total_bytes,
            speed_bytes_per_sec: speed,
            completed_files,
            total_files,
            status: status.to_owned(),
        };
    let task = events.map(|bus| bus.track_task(item(0, 0, 0, "running")));
    let emit = |completed_bytes, speed, completed_files, status: &str| {
        if let Some(task) = &task {
            task.publish(item(completed_bytes, speed, completed_files, status));
        }
    };
    emit(0, 0, 0, "running");
    let mut copied_files = 0usize;
    let mut copied_bytes = 0u64;
    let mut buf = vec![0u8; 64 * 1024];

    for (rel, _) in &files {
        if cancel.is_cancelled() {
            emit(copied_bytes, 0, copied_files, "cancelled");
            return Err(DmcError::cancelled("外部版本迁移已取消。"));
        }
        let copy_res = copy_single_file_bound(
            &bound_source,
            &bound_target,
            rel,
            &mut buf,
            &mut copied_bytes,
            cancel,
        );
        if let Err(err) = copy_res {
            let status = if err.code == ErrorCode::Cancelled {
                "cancelled"
            } else {
                "failed"
            };
            emit(copied_bytes, 0, copied_files, status);
            return Err(err);
        }
        copied_files += 1;
        if last_emit.elapsed().as_millis() >= PROGRESS_EMIT_INTERVAL_MS {
            let secs = started.elapsed().as_secs_f64().max(0.05);
            emit(
                copied_bytes,
                (copied_bytes as f64 / secs) as u64,
                copied_files,
                "running",
            );
            last_emit = Instant::now();
        }
    }

    emit(total_bytes, 0, copied_files, "completed");
    Ok(copied_files)
}

fn copy_single_file_bound(
    bound_source: &BoundDir,
    bound_target: &BoundDir,
    rel: &Path,
    buf: &mut [u8],
    copied_bytes: &mut u64,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    let (mut src, _) = bound_source.target(rel, false)?.open()?.ok_or_else(|| {
        DmcError::not_found(format!("待迁移文件「{}」在迁移期间消失。", rel.display()))
    })?;
    let dst_target = bound_target.target(rel, true)?;
    dst_target.replace(|dst: &mut File| {
        let mut file_bytes = 0u64;
        loop {
            let n = src.read(buf)?;
            if n == 0 {
                return Ok(());
            }
            file_bytes = file_bytes.saturating_add(n as u64);
            if file_bytes > MAX_SINGLE_FILE_BYTES {
                return Err(DmcError::invalid_params(format!(
                    "待迁移单文件「{}」超过 512 MiB 安全上限。",
                    rel.display()
                )));
            }
            dst.write_all(&buf[..n])?;
            *copied_bytes = copied_bytes.saturating_add(n as u64);
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled("外部版本迁移已取消。"));
            }
        }
    })
}

fn collect_copy_files_bound(
    root: &BoundDir,
    include_saves: bool,
) -> DmcResult<Vec<(PathBuf, u64)>> {
    let mut dirs = vec![
        "mods",
        "config",
        "defaultconfigs",
        "resourcepacks",
        "shaderpacks",
    ];
    if include_saves {
        dirs.push("saves");
    }
    let mut out = Vec::new();
    for dir_name in dirs {
        match root.open_child_entry(dir_name).map_err(|err| {
            DmcError::new(
                err.code,
                format!("读取迁移目录「{dir_name}」失败: {}", err.message),
            )
        })? {
            crate::storage::dir_handle::BoundChildKind::Dir(sub) => {
                walk_copy_dir_bound(&sub, Path::new(dir_name), &mut out)?;
            }
            _ => continue,
        }
    }

    if let crate::storage::dir_handle::BoundChildKind::File(_, len) =
        root.open_child_entry("options.txt").map_err(|err| {
            DmcError::new(
                err.code,
                format!("读取「options.txt」元数据失败: {}", err.message),
            )
        })?
    {
        if len > MAX_SINGLE_FILE_BYTES {
            return Err(DmcError::invalid_params(
                "待迁移文件「options.txt」超过 512 MiB 安全上限。",
            ));
        }
        out.push((PathBuf::from("options.txt"), len));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk_copy_dir_bound(
    dir: &BoundDir,
    rel_dir: &Path,
    out: &mut Vec<(PathBuf, u64)>,
) -> DmcResult<()> {
    use crate::storage::dir_handle::BoundChildKind;
    let names = dir.sorted_entry_names().map_err(|err| {
        if err.code == crate::error::ErrorCode::SandboxViolation {
            DmcError::invalid_params(format!(
                "待迁移目录「{}」包含非法文件名。",
                rel_dir.display()
            ))
        } else {
            DmcError::new(
                err.code,
                format!("枚举目录「{}」失败: {}", rel_dir.display(), err.message),
            )
        }
    })?;
    for name_str in names {
        if out.len() >= MAX_IMPORT_FILES {
            return Err(DmcError::invalid_params(format!(
                "待迁移文件数超过 {MAX_IMPORT_FILES} 项安全上限。"
            )));
        }
        if matches!(
            name_str.as_str(),
            ".dmc" | "logs" | "crash-reports" | ".DS_Store" | "Thumbs.db" | "desktop.ini"
        ) {
            continue;
        }
        let rel = rel_dir.join(&name_str);
        match dir.open_child_entry(&name_str).map_err(|err| {
            DmcError::new(
                err.code,
                format!("读取「{}」失败: {}", rel.display(), err.message),
            )
        })? {
            BoundChildKind::Missing | BoundChildKind::SkippedLink => continue,
            BoundChildKind::Dir(child) => walk_copy_dir_bound(&child, &rel, out)?,
            BoundChildKind::File(_, len) => {
                if len > MAX_SINGLE_FILE_BYTES {
                    return Err(DmcError::invalid_params(format!(
                        "待迁移文件「{}」体积（{len} B）超过 512 MiB 安全上限。",
                        rel.display()
                    )));
                }
                out.push((rel, len));
            }
            BoundChildKind::Special => {
                return Err(DmcError::invalid_params(format!(
                    "不支持迁移非常规文件「{}」。",
                    rel.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "external_import_tests.rs"]
mod tests;
