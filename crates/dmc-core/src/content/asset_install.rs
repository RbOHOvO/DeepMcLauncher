//! 非 Mod 玩家资源（资源包 / 光影包 / 数据包）校验下载后的事务安装助手。
//!
//! 与 `mods.rs` 共用同一 `Mutation::commit_bound` 五步事务基础设施（自动快照、回收区保护、
//! `pending_op.json` 防半残与 `mutation_rev + 1`），严守 INV-06 沙盒与完整性红线。

use std::collections::BTreeMap;
use std::path::Path;

use crate::error::{DmcError, DmcResult};
use crate::storage::dir_handle::BoundDir;
use crate::storage::{sha256_file_sync, AppDb, SnapshotManager, TrashStore};

use super::mods::ModMutationResult;
use super::{Change, Mutation, Replacement};

/// 支持事务安装的资源目录类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerAssetKind {
    /// 资源包（`resourcepacks/*.zip`）。
    ResourcePack,
    /// 光影包（`shaderpacks/*.zip`）。
    ShaderPack,
    /// 实例级数据包（`datapacks/*.zip`）。
    DataPack,
}

impl PlayerAssetKind {
    /// 返回目标实例内的白名单子目录名。
    pub fn subdir(self) -> &'static str {
        match self {
            Self::ResourcePack => "resourcepacks",
            Self::ShaderPack => "shaderpacks",
            Self::DataPack => "datapacks",
        }
    }

    /// 返回写入快照的审计操作名。
    pub fn op_kind(self) -> &'static str {
        match self {
            Self::ResourcePack => "install_resourcepack",
            Self::ShaderPack => "install_shaderpack",
            Self::DataPack => "install_datapack",
        }
    }
}

/// 校验单个资源包/光影包/数据包文件名并返回实例内相对路径（拒绝路径分隔符与非法后缀）。
pub fn asset_rel(kind: PlayerAssetKind, name: &str) -> DmcResult<String> {
    let lower = name.to_ascii_lowercase();
    if name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || !lower.ends_with(".zip")
        || lower == ".zip"
    {
        return Err(DmcError::invalid_params(
            "Expected a single ZIP archive file name",
        ));
    }
    Ok(format!("{}/{name}", kind.subdir()))
}

/// 在调用方持实例锁并完成目录绑定后，原子安装经 SHA-256 核验的资源包/光影包/数据包。
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_verified_asset_file_bound(
    bound: &BoundDir,
    id: &str,
    expected_instance_fingerprint: Option<&str>,
    kind: PlayerAssetKind,
    target_file_name: &str,
    source_temp_file: &Path,
    expected_sha256: &str,
    snapshots: &SnapshotManager,
    trash: &TrashStore,
    db: &AppDb,
) -> DmcResult<ModMutationResult> {
    let rel = asset_rel(kind, target_file_name)?;
    bound.verify()?;
    if !sha256_file_sync(source_temp_file)?.eq_ignore_ascii_case(expected_sha256) {
        return Err(DmcError::hash_mismatch("Staged asset SHA-256 mismatch"));
    }
    let old = match bound.target(Path::new(&rel), false) {
        Ok(target) => target.sha()?,
        Err(err) if err.code == crate::ErrorCode::NotFound => None,
        Err(err) => return Err(err),
    };
    let sha = expected_sha256.to_ascii_lowercase();
    Mutation {
        root: bound.path(),
        id,
        snapshots,
        trash,
        db,
    }
    .commit_bound(
        bound,
        expected_instance_fingerprint,
        kind.op_kind(),
        vec![Change {
            rel,
            old,
            new: Some(Replacement::File(source_temp_file.to_owned(), sha)),
            remote: None,
        }],
        BTreeMap::new(),
    )
}
