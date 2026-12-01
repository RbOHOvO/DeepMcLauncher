//! Offline mod inspection, content installation, preflight checks, and crash diagnosis.

/// 非 Mod 玩家资源事务安装。
pub mod asset_install;
pub mod bisect;
/// 离线崩溃诊断与脱敏导出。
pub mod crash;
/// 模组关系图与套娃体检。
pub mod inspector;
pub(crate) mod mod_icons;
mod mod_meta;
/// 模组文件维护和确定性安装。
pub mod mods;
mod mods_resolver;
mod mutation;
pub mod preflight;
/// 中文词典与 Modrinth 聚合市场。
pub mod search;

pub(crate) use mutation::{bind_mutation_root, Change, Mutation, Replacement};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult};
use crate::security::resolve_in_sandbox;
use crate::storage::sha256_file_sync;
use crate::types::SandboxAccessMode;

const INSTANCE: &str = "instance.toml";

/// 判断软链和 Windows 重解析点。
pub(crate) use crate::storage::paths::is_symlink_or_reparse as is_link;

/// 校验实例路径及全部现有组件，拒绝路径别名。
pub(crate) fn checked_path(root: &Path, rel: &str) -> DmcResult<PathBuf> {
    let mode = if matches!(rel, INSTANCE | ".dmc" | ".dmc/pending_op.json")
        || rel.starts_with(".dmc/game_logs/")
    {
        SandboxAccessMode::CoreInternal
    } else {
        SandboxAccessMode::PlayerContent
    };
    let root = root.canonicalize()?;
    let path = resolve_in_sandbox(&root, rel, mode)?;
    let mut cursor = root;
    for part in rel.split('/') {
        cursor.push(part);
        if fs::symlink_metadata(&cursor).is_ok_and(|m| is_link(&m)) {
            return Err(DmcError::sandbox_violation(
                "Links cannot be mutation or log targets",
            ));
        }
    }
    if path != cursor {
        return Err(DmcError::sandbox_violation("Noncanonical instance path"));
    }
    Ok(path)
}

/// 读取普通实例文件指纹，文件缺失时返回空值。
pub(crate) fn existing_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    let path = checked_path(root, rel)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => sha256_file_sync(&path).map(Some),
        Ok(_) => Err(DmcError::sandbox_violation(
            "Expected a regular instance file",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}
