//! 按游戏与加载器版本原子保存启动补丁，读取时核对缓存键并重新绑定共享池库路径。

use std::io::{Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::mc::SharedPool;
use crate::storage::{dir_handle::BoundDir, locks::validate_version_segment};
use crate::types::{LoaderKind, LoaderProfilePatch};
use crate::{DmcError, DmcResult, ErrorCode};

const SCHEMA_VERSION: u32 = 1;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Entry {
    schema_version: u32,
    mc_version: String,
    loader: LoaderKind,
    loader_version: String,
    patch: LoaderProfilePatch,
}

fn relative_path(mc_version: &str, loader: LoaderKind, version: &str) -> DmcResult<PathBuf> {
    validate_version_segment(mc_version)?;
    validate_version_segment(version)?;
    Ok(PathBuf::from("loaders")
        .join(loader.to_string())
        .join(mc_version)
        .join(format!("{version}.patch.json")))
}

/// 命中时返回绑定到当前共享池的补丁，损坏或键不匹配视为缓存未命中。
pub async fn read(
    pool: &SharedPool,
    mc_version: &str,
    loader: LoaderKind,
    loader_version: &str,
) -> DmcResult<Option<LoaderProfilePatch>> {
    let rel = relative_path(mc_version, loader, loader_version)?;
    let (mc_version, loader_version) = (mc_version.to_owned(), loader_version.to_owned());
    let pool = pool.clone();
    tokio::task::spawn_blocking(move || {
        let file = BoundDir::open_trusted_root(pool.pool_root())
            .and_then(|root| root.target(&rel, false))
            .and_then(|target| target.open());
        let (file, size) = match file {
            Ok(Some(pair)) => pair,
            Ok(None) => return Ok(None),
            Err(err) if err.code == ErrorCode::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if size > MAX_BYTES {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Ok(None);
        }
        let Ok(mut entry) = serde_json::from_slice::<Entry>(&bytes) else {
            return Ok(None);
        };
        if entry.schema_version != SCHEMA_VERSION
            || entry.mc_version != mc_version
            || entry.loader != loader
            || entry.loader_version != loader_version
            || entry.patch.loader != loader
            || entry.patch.loader_version != loader_version
            || entry.patch.main_class.trim().is_empty()
        {
            return Ok(None);
        }
        for library in &mut entry.patch.libraries {
            let Ok(path) = pool.loader_library_path(&library.path) else {
                return Ok(None);
            };
            library.path = path;
        }
        Ok(Some(entry.patch))
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取加载器补丁缓存失败：{err}")))?
}

/// 刷盘并原子替换已解析补丁。库路径按共享池相对路径保存，以支持数据目录迁移。
pub async fn write(
    pool: &SharedPool,
    mc_version: &str,
    patch: &LoaderProfilePatch,
) -> DmcResult<()> {
    let rel = relative_path(mc_version, patch.loader, &patch.loader_version)?;
    if patch.main_class.trim().is_empty() {
        return Err(DmcError::invalid_params("加载器启动补丁缺少主类。"));
    }
    let mut entry = Entry {
        schema_version: SCHEMA_VERSION,
        mc_version: mc_version.to_owned(),
        loader: patch.loader,
        loader_version: patch.loader_version.clone(),
        patch: patch.clone(),
    };
    let pool = pool.clone();
    tokio::task::spawn_blocking(move || {
        let libraries = pool.libraries_dir();
        for library in &mut entry.patch.libraries {
            let path = pool.loader_library_path(&library.path)?;
            let relative = path
                .strip_prefix(&libraries)
                .map_err(|_| DmcError::sandbox_violation("加载器依赖必须位于共享库目录内。"))?;
            // loader_library_path 已校验所有分段均为 UTF-8。
            library.path = relative
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
                .into();
        }
        let bytes = serde_json::to_vec(&entry)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(DmcError::invalid_params("加载器启动补丁超出大小上限。"));
        }
        let root = BoundDir::open_or_create_trusted_root(pool.pool_root())?;
        root.target(&rel, true)?
            .replace(|out| Ok(out.write_all(&bytes)?))
    })
    .await
    .map_err(|err| DmcError::internal(format!("写入加载器补丁缓存失败：{err}")))?
}

#[cfg(test)]
#[path = "patch_cache_tests.rs"]
mod tests;
