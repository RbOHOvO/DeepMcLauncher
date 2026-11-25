//! 有界并行核验共享池普通文件，按清单原顺序返回待下载项。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::{matches_integrity, SharedPool};
use crate::storage::dir_handle::BoundDir;
use crate::{AssetKind, DmcError, DmcResult, DownloadItem, ErrorCode, HashSpec};

/// 每个制品通过绑定目录句柄校验，较大批次在线程间动态分配。
pub(super) fn collect(
    pool: &SharedPool,
    root: &BoundDir,
    candidates: Vec<DownloadItem>,
    verify_hashes: bool,
) -> DmcResult<Vec<DownloadItem>> {
    let verify = |item: &DownloadItem| -> DmcResult<bool> {
        let sha1 = match &item.hash {
            Some(HashSpec::Sha1(hash)) => Some(hash.as_str()),
            _ => None,
        };
        let relative = item
            .dest_path
            .strip_prefix(pool.pool_root())
            .map_err(|_| DmcError::sandbox_violation("文件不在共享池内。"))?;
        match root
            .target(relative, false)
            .and_then(|target| target.open())
        {
            Ok(Some((file, len))) => Ok(matches_integrity(
                file,
                len,
                item.expected_size,
                sha1,
                verify_hashes,
            )),
            Ok(None) => Ok(false),
            Err(err) if err.code == ErrorCode::NotFound => Ok(false),
            Err(_) => {
                // 资源对象直接从规范哈希拼接；异常路径沿用清单校验的错误类型。
                if let (AssetKind::Asset, Some(hash)) = (item.asset_kind, sha1) {
                    pool.asset_object_path(hash)?;
                }
                Ok(false)
            }
        }
    };
    let threshold = if verify_hashes { 16 } else { 64 };
    if candidates.len() < threshold {
        let mut missing = Vec::new();
        for item in candidates {
            if !verify(&item)? {
                missing.push(item);
            }
        }
        return Ok(missing);
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let cursor = AtomicUsize::new(0);
    let present = (0..candidates.len())
        .map(|_| AtomicBool::new(false))
        .collect::<Vec<_>>();

    std::thread::scope(|scope| -> DmcResult<()> {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| loop {
                let idx = cursor.fetch_add(1, Ordering::Relaxed);
                let item = candidates.get(idx)?;
                match verify(item) {
                    Ok(value) => present[idx].store(value, Ordering::Relaxed),
                    Err(err) => return Some((idx, err)),
                }
            }));
        }
        let mut errors = Vec::new();
        for handle in handles {
            if let Some(error) = handle
                .join()
                .map_err(|_| DmcError::internal("共享池校验线程异常退出。"))?
            {
                errors.push(error);
            }
        }
        // 多个无效条目仍按清单顺序返回首个错误。
        if let Some((_, error)) = errors.into_iter().min_by_key(|(idx, _)| *idx) {
            return Err(error);
        }
        Ok(())
    })?;
    Ok(candidates
        .into_iter()
        .zip(present)
        .filter_map(|(item, ok)| (!ok.into_inner()).then_some(item))
        .collect())
}
