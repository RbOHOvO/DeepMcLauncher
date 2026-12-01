//! 共享池清单读取、完整性校验与验证后发布。

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};
use tokio::sync::OwnedMutexGuard;

use super::{fetch_manifest_with_mirrors, mirror_select::repair_missing, Invocation};
use crate::mc::{AssetIndexJson, SharedPool, VersionJson};
use crate::net::downloader::staging::{bind_destination, blocking, lock_destination};
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::{AssetKind, DmcError, DmcResult, DownloadItem, ErrorCode, HashSpec};

/// 读取缓存版本清单并要求其 ID 和各文件路径有效。
async fn read_cached_version(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    mc_version: &str,
) -> DmcResult<Option<VersionJson>> {
    let root = ctx.core().paths()?.data_root.clone();
    let pool = pool.clone();
    let mc_version = mc_version.to_owned();
    blocking(move || {
        let path = pool.version_json_path(&mc_version)?;
        let Some(bytes) = read_cached_file(&root, &path)? else {
            return Ok(None);
        };
        let version = parse_json(&bytes)?;
        validate_version(&pool, &mc_version, &version)?;
        Ok(Some(version))
    })
    .await
}

/// 从共享池或已启用镜像读取清单，要求版本 ID 匹配且所有文件路径安全。
pub(in crate::commands) async fn load_or_download_version_json(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    mc_version: &str,
) -> DmcResult<VersionJson> {
    load_version(ctx, pool, mc_version, false).await
}

/// 优先复用已安装版本；客户端也缺失时，清单必须提供共享池扫描器可用的下载信息。
pub(in crate::commands) async fn load_launch_version(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    mc_version: &str,
) -> DmcResult<VersionJson> {
    let client = pool.client_jar_path(mc_version)?;
    let needs_client = match tokio::fs::metadata(client).await {
        Ok(meta) => meta.len() == 0,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => return Err(err.into()),
    };
    load_version(ctx, pool, mc_version, needs_client).await
}

async fn load_version(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    mc_version: &str,
    needs_client: bool,
) -> DmcResult<VersionJson> {
    let usable = move |version: &VersionJson| {
        !needs_client
            || version
                .downloads
                .as_ref()
                .and_then(|d| d.client.as_ref())
                .is_some_and(|c| c.size > 0 && !c.url.is_empty())
    };
    if let Some(version) = read_cached_version(ctx, pool, mc_version)
        .await?
        .filter(usable)
    {
        return Ok(version);
    }
    let (destination, _guard) = lock_metadata(ctx, &pool.version_json_path(mc_version)?).await?;
    if let Some(version) = read_cached_version(ctx, pool, mc_version)
        .await?
        .filter(usable)
    {
        return Ok(version);
    }

    let component = if needs_client {
        format!("版本清单 {mc_version}.json 及客户端 {mc_version}.jar 的下载信息")
    } else {
        format!("版本清单 {mc_version}.json")
    };
    repair_missing(ctx.core().mirrors(), &component, async {
        let manifest = fetch_manifest_with_mirrors(ctx).await?;
        let entry = manifest.find_version(mc_version).ok_or_else(|| {
            DmcError::not_found(format!("未在版本清单中找到 Minecraft {mc_version}。"))
        })?;
        let (pool, mc_version) = (pool.clone(), mc_version.to_owned());
        download_metadata(
            ctx,
            "version_json",
            destination,
            entry.url.clone(),
            entry.sha1.clone(),
            None,
            move |version| {
                validate_version(&pool, &mc_version, version)?;
                if !usable(version) {
                    return Err(DmcError::not_found(format!(
                        "清单缺少客户端 {mc_version}.jar 的下载信息。"
                    )));
                }
                Ok(())
            },
        )
        .await
    })
    .await
}

fn validate_version(pool: &SharedPool, mc_version: &str, version: &VersionJson) -> DmcResult<()> {
    pool.validate_version(version)?;
    if version.id != mc_version {
        return Err(DmcError::invalid_params("版本清单 ID 与请求不匹配。"));
    }
    Ok(())
}

/// 校验缓存资源索引；缓存缺失或摘要不符时下载并校验新索引。
pub(in crate::commands) async fn load_asset_index(
    ctx: &Invocation<'_>,
    pool: &SharedPool,
    version: &VersionJson,
) -> DmcResult<Option<AssetIndexJson>> {
    let Some(index) = &version.asset_index else {
        return Ok(None);
    };
    let root = &ctx.core().paths()?.data_root;
    let path = pool.asset_index_path(&index.id)?;
    if let Some(cached) = read_cached_asset_index(root, pool, &path, index).await? {
        return Ok(Some(cached));
    }
    let (destination, _guard) = lock_metadata(ctx, &path).await?;
    if let Some(cached) = read_cached_asset_index(root, pool, &path, index).await? {
        return Ok(Some(cached));
    }

    let pool = pool.clone();
    let component = format!("资源索引 assets/indexes/{}.json", index.id);
    repair_missing(
        ctx.core().mirrors(),
        &component,
        download_metadata(
            ctx,
            "asset_index",
            destination,
            index.url.clone(),
            Some(index.sha1.clone()),
            Some(index.size),
            move |asset_index| pool.validate_asset_index(asset_index),
        ),
    )
    .await
    .map(Some)
}

async fn read_cached_asset_index(
    data_root: &Path,
    pool: &SharedPool,
    path: &Path,
    index: &crate::mc::AssetIndexRef,
) -> DmcResult<Option<AssetIndexJson>> {
    let (root, path, pool) = (data_root.to_owned(), path.to_owned(), pool.clone());
    let (size, sha1) = (index.size, index.sha1.clone());
    blocking(move || {
        let Some(bytes) = read_cached_file(&root, &path)? else {
            return Ok(None);
        };
        let matches = bytes.len() as u64 == size && matches_sha1(&bytes, &sha1);
        let parsed = match parse_json(&bytes) {
            Ok(parsed) => parsed,
            Err(_) if !matches => return Ok(None),
            Err(error) => return Err(error),
        };
        pool.validate_asset_index(&parsed)?;
        Ok(matches.then_some(parsed))
    })
    .await
}

fn read_cached_file(data_root: &Path, path: &Path) -> DmcResult<Option<Vec<u8>>> {
    let relative = path
        .strip_prefix(data_root)
        .map_err(|_| DmcError::sandbox_violation("清单路径位于数据目录之外。"))?;
    match BoundDir::open(&data_root.canonicalize()?)?.target(relative, false) {
        Ok(target) => read_target(&target),
        Err(error) if error.code == ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_target(target: &BoundTarget) -> DmcResult<Option<Vec<u8>>> {
    let Some((mut file, _)) = target.open()? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> DmcResult<T> {
    serde_json::from_slice(bytes).map_err(|error| {
        DmcError::invalid_params(format!(
            "共享池清单 JSON 无效（第 {} 行，第 {} 列）。",
            error.line(),
            error.column()
        ))
    })
}

async fn lock_metadata(
    ctx: &Invocation<'_>,
    path: &Path,
) -> DmcResult<(Arc<BoundTarget>, OwnedMutexGuard<()>)> {
    let target = bind_destination(path).await?;
    let guard = lock_destination(&target, &ctx.cancel, &ctx.cancel).await?;
    Ok((target, guard))
}

async fn download_metadata<T: DeserializeOwned + Send + 'static>(
    ctx: &Invocation<'_>,
    label: &str,
    destination: Arc<BoundTarget>,
    url: String,
    sha1: Option<String>,
    expected_size: Option<u64>,
    validate: impl FnOnce(&T) -> DmcResult<()> + Send + 'static,
) -> DmcResult<T> {
    let path = destination.path();
    let mut name = path.file_name().expect("bound filename").to_owned();
    name.push(".incoming");
    let staging = destination.sibling(Path::new(&name))?;
    ctx.core()
        .downloader()
        .download_one_with_call_id(
            label,
            ctx.call_id_owned(),
            DownloadItem {
                url,
                asset_kind: AssetKind::Manifest,
                dest_path: staging.path(),
                hash: sha1.clone().map(HashSpec::Sha1),
                expected_size,
                allow_mirrors: true,
            },
            ctx.cancel.clone(),
        )
        .await?;

    let cancel = ctx.cancel.clone();
    blocking(move || {
        let result = (|| {
            let bytes = read_target(&staging)?
                .ok_or_else(|| DmcError::conflict("下载的暂存清单已被移除。"))?;
            if expected_size.is_some_and(|size| bytes.len() as u64 != size)
                || sha1
                    .as_ref()
                    .is_some_and(|hash| !matches_sha1(&bytes, hash))
            {
                return Err(DmcError::hash_mismatch("暂存清单的大小或摘要不匹配。"));
            }
            let parsed = parse_json(&bytes)?;
            validate(&parsed)?;
            crate::commands::check_cancel(&cancel)?;
            destination.replace(|file| Ok(file.write_all(&bytes)?))?;
            Ok(parsed)
        })();
        let _ = staging.unlink();
        result
    })
    .await
}

fn matches_sha1(bytes: &[u8], expected: &str) -> bool {
    hex::encode(Sha1::digest(bytes)).eq_ignore_ascii_case(expected)
}

#[cfg(test)]
#[path = "pool_metadata_tests.rs"]
mod tests;
