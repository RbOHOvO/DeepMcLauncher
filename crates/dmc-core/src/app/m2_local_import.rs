//! 本地模组/资源包/光影包文件拖放与事务导入（守住 INV-06：实例写锁、自动快照、回收区保护与原子发布）。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::AppCore;
use crate::content::mods::hash_mod_stream;
use crate::content::{existing_sha, is_link, Change, Replacement};
use crate::error::{DmcError, DmcResult};
use crate::mc::InstanceSubdirKind;
use crate::storage::metadata_dir::open_regular_nofollow;

/// 单个本地导入文件的最大体积上限（256 MiB）。
const MAX_LOCAL_IMPORT_BYTES: u64 = 256 * 1024 * 1024;

/// 批量导入本地 `.jar` / `.zip` 内容文件后的结果报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LocalImportReport {
    /// 新导入的文件名列表。
    pub imported: Vec<String>,
    /// 覆盖同名旧文件的文件名列表（旧文件已受快照与回收区保护）。
    pub replaced: Vec<String>,
    /// 因后缀不匹配、同批重复或内容完全一致而跳过的文件名列表。
    pub skipped: Vec<String>,
    /// 事务提交后的最新实例修订号。
    pub mutation_rev: u64,
}

impl AppCore {
    /// 在正式实例写锁内批量导入本地 `.jar` 模组或 `.zip` 资源包/光影包。
    ///
    /// - 仅允许 `Mods` (`.jar`)、`ResourcePacks` (`.zip`)、`ShaderPacks` (`.zip`)；
    /// - 硬拒绝软链、非普通文件、超过 256 MiB 文件与非法文件名；
    /// - 持有单实例写锁并核验 `active_runs` 无活跃进程，通过 `Mutation::commit` 自动拍前置快照、
    ///   将覆盖的旧文件移入 `trash/blobs/`、经临时文件校验原子重命名并递增 `mutation_rev`。
    pub async fn import_local_content_files(
        &self,
        instance_id: &str,
        kind: InstanceSubdirKind,
        sources: &[PathBuf],
    ) -> DmcResult<LocalImportReport> {
        let (subdir, expected_ext, op_kind) = match kind {
            InstanceSubdirKind::Mods => ("mods", ".jar", "import_local_mods"),
            InstanceSubdirKind::ResourcePacks => {
                ("resourcepacks", ".zip", "import_local_resourcepacks")
            }
            InstanceSubdirKind::ShaderPacks => ("shaderpacks", ".zip", "import_local_shaderpacks"),
            _ => {
                return Err(DmcError::invalid_params(
                    "仅支持向 mods、resource_packs 或 shader_packs 导入本地文件。",
                ));
            }
        };
        if sources.is_empty() {
            return Err(DmcError::invalid_params("至少需要提供一个待导入文件。"));
        }

        let sources_owned = sources.to_vec();
        let store = self.persistent()?.instance_store.clone();
        let report = self
            .with_m2_write(instance_id, move |ctx| {
                let mut imported = Vec::new();
                let mut replaced = Vec::new();
                let mut skipped = Vec::new();
                let mut seen = HashSet::new();
                let mut changes = Vec::new();

                for src in &sources_owned {
                    let meta = fs::symlink_metadata(src).map_err(|err| {
                        if err.kind() == io::ErrorKind::NotFound {
                            DmcError::not_found(format!("待导入文件不存在：{}", src.display()))
                        } else {
                            err.into()
                        }
                    })?;
                    if is_link(&meta) {
                        return Err(DmcError::sandbox_violation(
                            "禁止导入软链接或重解析点文件。",
                        ));
                    }
                    if !meta.is_file() {
                        return Err(DmcError::invalid_params("仅支持导入普通文件，不支持目录。"));
                    }
                    if meta.len() > MAX_LOCAL_IMPORT_BYTES {
                        return Err(DmcError::invalid_params(
                            "单个本地导入文件超过 256 MiB 安全上限。",
                        ));
                    }

                    let file_name = validate_safe_file_name(src)?;
                    let lower = file_name.to_ascii_lowercase();
                    if !lower.ends_with(expected_ext) || lower == expected_ext {
                        skipped.push(file_name);
                        continue;
                    }
                    if !seen.insert(lower) {
                        skipped.push(file_name);
                        continue;
                    }

                    let (mut file, opened_len) = open_regular_nofollow(src)?;
                    if opened_len > MAX_LOCAL_IMPORT_BYTES {
                        return Err(DmcError::invalid_params(
                            "单个本地导入文件超过 256 MiB 安全上限。",
                        ));
                    }
                    let (sha256, _) = hash_mod_stream(&mut file, |_| {})?;

                    let rel = format!("{subdir}/{file_name}");
                    let old = existing_sha(ctx.root, &rel)?;
                    if old.as_deref() == Some(sha256.as_str()) {
                        skipped.push(file_name);
                        continue;
                    }
                    if old.is_some() {
                        replaced.push(file_name);
                    } else {
                        imported.push(file_name);
                    }
                    changes.push(Change {
                        rel,
                        old,
                        new: Some(Replacement::File(src.clone(), sha256)),
                        remote: None,
                    });
                }

                let mutation_rev = if changes.is_empty() {
                    store.load_instance(ctx.id)?.mutation_rev
                } else {
                    ctx.commit(op_kind, changes)?.mutation_rev
                };

                Ok(LocalImportReport {
                    imported,
                    replaced,
                    skipped,
                    mutation_rev,
                })
            })
            .await?;

        self.meta_cache().invalidate_inspection(instance_id);
        Ok(report)
    }
}

fn validate_safe_file_name(path: &Path) -> DmcResult<String> {
    let raw = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| DmcError::invalid_params("待导入文件缺少合法 UTF-8 文件名。"))?;
    let stem = raw.split('.').next().unwrap_or_default().trim();
    let is_windows_device = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "NUL" | "AUX" | "PRN"
    ) || (stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && (stem.as_bytes()[..3].eq_ignore_ascii_case(b"COM")
            || stem.as_bytes()[..3].eq_ignore_ascii_case(b"LPT")));
    if matches!(raw, "" | "." | "..")
        || raw.starts_with('.')
        || raw.ends_with('.')
        || raw.ends_with(' ')
        || raw.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || raw.chars().any(char::is_control)
        || is_windows_device
    {
        return Err(DmcError::invalid_params(format!("非法文件名：{raw}")));
    }
    Ok(raw.to_owned())
}
