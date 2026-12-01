//! 正式版本一键导出标准整合包（支持 Modrinth `.mrpack` 与 MCBBS/PCL 通用 `.zip`）。
//!
//! 严守隐私与安全边界：全程通过 `BoundDir` 逐级绑定打开源实例文件与目标归档（消除软链 TOCTOU），
//! 默认跳过世界存档、跳过所有 `.dmc/` 内部元数据/会话/日志与软链，并实时广播带 `call_id` 的进度帧。

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::{EventBus, TaskProgressItem};
use crate::storage::dir_handle::{BoundChildKind, BoundDir};
use crate::types::{InstanceConfig, LoaderKind};

const MAX_EXPORT_FILES: usize = 20_000;
const PROGRESS_EMIT_INTERVAL_MS: u128 = 120;

/// 导出整合包归档格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModpackExportFormat {
    /// Modrinth 标准 `.mrpack`（含 `modrinth.index.json` + `overrides/`）。
    Mrpack,
    /// MCBBS / PCL / HMCL 通用 `.zip`（含 `mcbbs.packmeta` + `overrides/`）。
    Zip,
}

impl ModpackExportFormat {
    /// 对应归档扩展名（不含点）。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mrpack => "mrpack",
            Self::Zip => "zip",
        }
    }
}

/// 导出整合包的可选内容范围与元数据。
#[derive(Clone, Debug)]
pub struct ModpackExportOptions {
    pub format: ModpackExportFormat,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub author: String,
    pub include_resourcepacks: bool,
    pub include_shaderpacks: bool,
    pub include_options: bool,
    pub include_saves: bool,
}

/// 导出完成后返回的结构化摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModpackExportReport {
    pub instance_id: String,
    pub output_path: PathBuf,
    pub format: ModpackExportFormat,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// 将正式实例内容打包为标准 `.mrpack` 或 MCBBS/PCL `.zip` 整合包并原子落盘。
pub fn export_instance_modpack(
    instance: &InstanceConfig,
    instance_root: &Path,
    output_path: &Path,
    opts: &ModpackExportOptions,
    events: Option<&EventBus>,
    cancel: &CancellationToken,
) -> DmcResult<ModpackExportReport> {
    export_instance_modpack_with_call_id(
        instance,
        instance_root,
        output_path,
        opts,
        None,
        events,
        cancel,
    )
}

/// 将正式实例内容打包为整合包并附带可选命令 `call_id` 供任务中心精确单行取消。
pub fn export_instance_modpack_with_call_id(
    instance: &InstanceConfig,
    instance_root: &Path,
    output_path: &Path,
    opts: &ModpackExportOptions,
    call_id: Option<&str>,
    events: Option<&EventBus>,
    cancel: &CancellationToken,
) -> DmcResult<ModpackExportReport> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("整合包导出已取消。"));
    }
    let (parent, out_name) = output_path
        .parent()
        .zip(output_path.file_name())
        .ok_or_else(|| DmcError::invalid_params("导出路径缺少父目录或文件名。"))?;
    let bound_out_parent = BoundDir::open_trusted_root(parent).map_err(|err| {
        if err.code == ErrorCode::NotFound {
            DmcError::not_found("导出目标父目录不存在。")
        } else {
            err
        }
    })?;
    let bound_root = BoundDir::open_trusted_root(instance_root)?;

    let entries = collect_export_entries_bound(&bound_root, opts)?;
    let total_files = entries.len() + 1;
    let total_bytes: u64 = entries.iter().map(|(_, sz)| *sz).sum();
    let task_id = format!("export_{}", Ulid::new());
    let call_id_owned = call_id.map(str::to_owned);
    let started = Instant::now();
    let mut last_emit = Instant::now();

    let item =
        |completed_bytes: u64, speed: u64, completed_files: usize, status: &str| TaskProgressItem {
            task_id: task_id.clone(),
            label: "instance.export".to_owned(),
            instance_id: Some(instance.id.clone()),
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

    let tmp_name = format!(".dmc-export-{}.tmp", Ulid::new());
    let tmp_target = bound_out_parent.try_clone()?.file(Path::new(&tmp_name))?;
    let final_target = bound_out_parent.file(Path::new(out_name))?;

    let write_res = (|| -> DmcResult<(File, u64)> {
        let file = tmp_target.create_new()?;
        let mut zip = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let (manifest_name, manifest_bytes) = build_manifest(instance, opts)?;
        zip.start_file(manifest_name, deflated)
            .map_err(|err| DmcError::internal(format!("写入整合包清单失败：{err}")))?;
        zip.write_all(&manifest_bytes)?;

        let mut done_bytes = 0u64;
        let mut done_files = 1usize;
        let mut buf = vec![0u8; 64 * 1024];

        for (rel_path, _) in &entries {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled("整合包导出已取消。"));
            }
            // 从已绑定实例根逐段打开文件句柄，绝不按未核验路径重开，彻底阻断软链替换竞态。
            let (mut src, _) = bound_root
                .target(Path::new(rel_path), false)?
                .open()?
                .ok_or_else(|| {
                    DmcError::not_found(format!("导出文件在打包期间消失：{rel_path}"))
                })?;

            let is_precompressed = [".jar", ".zip", ".png", ".webp"]
                .iter()
                .any(|ext| rel_path.ends_with(ext));
            zip.start_file(
                format!("overrides/{rel_path}"),
                if is_precompressed { stored } else { deflated },
            )
            .map_err(|err| DmcError::internal(format!("打包文件失败：{err}")))?;

            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                zip.write_all(&buf[..n])?;
                done_bytes += n as u64;
                if cancel.is_cancelled() {
                    return Err(DmcError::cancelled("整合包导出已取消。"));
                }
            }
            done_files += 1;
            if last_emit.elapsed().as_millis() >= PROGRESS_EMIT_INTERVAL_MS {
                let secs = started.elapsed().as_secs_f64().max(0.05);
                emit(
                    done_bytes,
                    (done_bytes as f64 / secs) as u64,
                    done_files,
                    "running",
                );
                last_emit = Instant::now();
            }
        }

        let finished = zip
            .finish()
            .map_err(|err| DmcError::internal(format!("完成整合包压缩失败：{err}")))?;
        finished.sync_all()?;
        let len = finished.metadata()?.len();
        Ok((finished, len))
    })();

    match write_res {
        Ok((finished, archive_bytes)) => {
            if let Err(err) = tmp_target.rename_verified(&final_target, &finished) {
                let _ = tmp_target.unlink();
                emit(0, 0, 0, "failed");
                return Err(err);
            }
            emit(total_bytes, 0, total_files, "completed");
            Ok(ModpackExportReport {
                instance_id: instance.id.clone(),
                output_path: output_path.to_path_buf(),
                format: opts.format,
                file_count: entries.len(),
                total_bytes: archive_bytes,
            })
        }
        Err(err) => {
            let _ = tmp_target.unlink();
            let st = if err.code == ErrorCode::Cancelled {
                "cancelled"
            } else {
                "failed"
            };
            emit(0, 0, 0, st);
            Err(err)
        }
    }
}

fn build_manifest(
    instance: &InstanceConfig,
    opts: &ModpackExportOptions,
) -> DmcResult<(&'static str, Vec<u8>)> {
    let mc = &instance.game.mc_version;
    match opts.format {
        ModpackExportFormat::Mrpack => {
            let mut deps = Map::new();
            deps.insert("minecraft".to_owned(), Value::String(mc.clone()));
            let loader_key = match instance.game.loader {
                LoaderKind::Vanilla => None,
                LoaderKind::Fabric => Some("fabric-loader"),
                LoaderKind::NeoForge => Some("neoforge"),
                LoaderKind::Forge => Some("forge"),
                LoaderKind::Quilt => Some("quilt-loader"),
            };
            if let Some(k) = loader_key {
                deps.insert(
                    k.into(),
                    Value::String(instance.game.loader_version.clone()),
                );
            }
            let payload = json!({
                "formatVersion": 1, "game": "minecraft", "versionId": opts.version,
                "name": opts.name, "summary": opts.summary, "files": [], "dependencies": deps,
            });
            Ok(("modrinth.index.json", serde_json::to_vec_pretty(&payload)?))
        }
        ModpackExportFormat::Zip => {
            let mut addons = vec![json!({ "id": "game", "version": mc })];
            let loader_addon = match instance.game.loader {
                LoaderKind::Vanilla => None,
                LoaderKind::Fabric => Some("fabric"),
                LoaderKind::NeoForge => Some("neoforge"),
                LoaderKind::Forge => Some("forge"),
                LoaderKind::Quilt => Some("quilt"),
            };
            if let Some(id) = loader_addon {
                addons.push(json!({ "id": id, "version": instance.game.loader_version }));
            }
            let payload = json!({
                "manifestType": "minecraftModpack", "manifestVersion": 2,
                "name": opts.name, "version": opts.version, "author": opts.author,
                "description": opts.summary, "fileApi": "", "url": "", "forceUpdate": false,
                "origin": [], "addons": addons, "libraries": [], "files": [],
                "settings": { "install_mods": true, "install_resourcepack": true }
            });
            Ok(("mcbbs.packmeta", serde_json::to_vec_pretty(&payload)?))
        }
    }
}

fn collect_export_entries_bound(
    root: &BoundDir,
    opts: &ModpackExportOptions,
) -> DmcResult<Vec<(String, u64)>> {
    let mut dirs: Vec<&str> = vec![
        "mods",
        "config",
        "defaultconfigs",
        "kubejs",
        "scripts",
        "datapacks",
    ];
    if opts.include_resourcepacks {
        dirs.push("resourcepacks");
    }
    if opts.include_shaderpacks {
        dirs.push("shaderpacks");
    }
    if opts.include_saves {
        dirs.push("saves");
    }
    let mut out = Vec::new();
    for dir in dirs {
        if let BoundChildKind::Dir(sub) = root.open_child_entry(dir)? {
            walk_dir_bound(&sub, dir, &mut out)?;
        }
    }
    if opts.include_options {
        if let BoundChildKind::File(_, len) = root.open_child_entry("options.txt")? {
            out.push(("options.txt".to_owned(), len));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk_dir_bound(dir: &BoundDir, rel_prefix: &str, out: &mut Vec<(String, u64)>) -> DmcResult<()> {
    for name in dir.sorted_entry_names()? {
        if out.len() >= MAX_EXPORT_FILES {
            return Err(DmcError::invalid_params(format!(
                "待导出文件数超过 {MAX_EXPORT_FILES} 项安全上限。"
            )));
        }
        if matches!(name.as_str(), ".DS_Store" | "Thumbs.db" | "desktop.ini") {
            continue;
        }
        let rel = format!("{rel_prefix}/{name}");
        match dir.open_child_entry(&name)? {
            BoundChildKind::Dir(child) => walk_dir_bound(&child, &rel, out)?,
            BoundChildKind::File(_, len) if !rel.starts_with(".dmc/") => out.push((rel, len)),
            _ => {}
        }
    }
    Ok(())
}
