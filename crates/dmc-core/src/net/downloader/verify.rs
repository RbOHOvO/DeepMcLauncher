//! `.part` 临时路径拼装、RFC 9110 `Content-Range` 边界校验与 `SHA-1`/`SHA-256` 完整性核验后原子转正。
//!
//! 全部下载落盘均先独占暂存，再校验长度与期望哈希，最后原子发布，保证游戏公共池与实例目录
//! 永远不会残留下到一半的残损 JAR 或 JSON 清单。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use reqwest::header::{HeaderMap, CONTENT_RANGE};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use tokio::fs;

use super::DownloadPlan;
use crate::error::DmcResult;
use crate::net::downloader::staging::blocking;
use crate::storage::dir_handle::BoundTarget;
use crate::storage::{sha1_file_sync, sha256_file_sync};
use crate::types::HashSpec;

/// 可逐块更新的下载内容哈希状态。
pub(crate) enum StreamingHasher {
    /// SHA-1 哈希状态。
    Sha1(Sha1),
    /// SHA-256 哈希状态。
    Sha256(Sha256),
}

impl StreamingHasher {
    /// 按期望摘要类型初始化哈希器。
    pub(crate) fn from_spec(spec: &HashSpec) -> Self {
        match spec {
            HashSpec::Sha1(_) => Self::Sha1(Sha1::new()),
            HashSpec::Sha256(_) => Self::Sha256(Sha256::new()),
        }
    }

    /// 累加新下载的数据块。
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(bytes),
            Self::Sha256(h) => h.update(bytes),
        }
    }

    /// 返回小写十六进制摘要。
    pub(crate) fn finalize_hex(self) -> String {
        match self {
            Self::Sha1(h) => hex::encode(h.finalize()),
            Self::Sha256(h) => hex::encode(h.finalize()),
        }
    }
}

/// 严格校验 HTTP `206` 响应头中的 `Content-Range: bytes <start>-<end>/<total>`：
/// 必须满足 `start == expected_start` 且 `end + 1` 等于完整资源长度，防止错误分片追加污染 `.part`。
pub(crate) fn validate_206_content_range(
    headers: &HeaderMap,
    expected_start: u64,
    expected_total: Option<u64>,
) -> Result<Option<u64>, &'static str> {
    let raw = headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .ok_or("missing Content-Range header")?;

    let rest = if raw.len() > 6 && raw[..6].eq_ignore_ascii_case("bytes ") {
        raw[6..].trim()
    } else {
        return Err("unsupported Content-Range unit");
    };

    let (range_part, total_part) = rest
        .split_once('/')
        .ok_or("malformed Content-Range slash")?;
    let (start_str, end_str) = range_part
        .split_once('-')
        .ok_or("malformed Content-Range dash")?;

    let start: u64 = start_str
        .trim()
        .parse()
        .map_err(|_| "invalid Content-Range start")?;
    let end: u64 = end_str
        .trim()
        .parse()
        .map_err(|_| "invalid Content-Range end")?;

    if start != expected_start {
        return Err("Content-Range start does not match requested resume offset");
    }
    if end < start {
        return Err("Content-Range end precedes start");
    }

    let total_trimmed = total_part.trim();
    if total_trimmed == "*" {
        if let Some(exp) = expected_total {
            if end.saturating_add(1) != exp {
                return Err("Content-Range end does not match expected total size");
            }
        }
        Ok(None)
    } else {
        let total: u64 = total_trimmed
            .parse()
            .map_err(|_| "invalid Content-Range total")?;
        if end.saturating_add(1) != total {
            return Err("Content-Range does not extend to full resource length");
        }
        if let Some(exp) = expected_total {
            if total != exp {
                return Err("Content-Range total does not match expected file size");
            }
        }
        Ok(Some(total))
    }
}

/// 下载器保留的独立暂存目录名。
pub(super) const STAGING_DIR: &str = ".dmc-dl-stage";

/// 以目标文件名的 SHA-256 生成单段续传检查点名称。
pub(super) fn checkpoint_name(filename: &str) -> String {
    format!("{}.part", hex::encode(Sha256::digest(filename.as_bytes())))
}

/// 归并相同目标的大小写变体。
pub(super) fn destination_name_key(filename: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        filename.to_lowercase()
    } else {
        filename.to_owned()
    }
}

/// 返回目标父目录下独立暂存区内的续传检查点路径。
pub fn part_path_for(dest_path: &Path) -> PathBuf {
    let filename = dest_path.file_name().unwrap_or_default().to_string_lossy();
    dest_path
        .with_file_name(STAGING_DIR)
        .join(checkpoint_name(&filename))
}

/// 同步计算本地文件的 SHA-1 摘要。
pub(crate) fn compute_file_sha1_sync(path: &Path) -> DmcResult<String> {
    sha1_file_sync(path)
}

/// 同步计算本地文件的 SHA-256 摘要。
pub(crate) fn compute_file_sha256_sync(path: &Path) -> DmcResult<String> {
    sha256_file_sync(path)
}

/// 在 Tokio 阻塞线程池上核验磁盘文件的 `SHA-1` 或 `SHA-256` 摘要是否匹配预期 `HashSpec`。
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    crate::storage::verify_file_hash(path, expected).await
}

/// 校验在锁内打开的成品，返回已匹配的实际大小。
pub(super) async fn matching_destination_size(
    target: Arc<BoundTarget>,
    plan: &DownloadPlan,
) -> DmcResult<Option<u64>> {
    let expected_size = plan.item.expected_size;
    let hash = plan.item.hash.clone();
    let sha512 = plan.sha512.clone();
    blocking(move || {
        let Some((file, len)) = target.open()? else {
            return Ok(None);
        };
        if expected_size.is_some_and(|size| len != size) {
            return Ok(None);
        }
        let matches = if hash.is_some() || sha512.is_some() {
            verify_open_file(file, hash.as_ref(), sha512.as_deref())?
        } else {
            expected_size.is_some()
        };
        Ok(matches.then_some(len))
    })
    .await
}

/// 复用上一次请求留下的字节时，只有清单摘要能把它们与当前资源绑定。
/// Maven 回退条目可能只有 URL，即使大小恰好一致也可能是旧版内容。
pub(super) async fn checkpoint_matches_digest(
    plan: &DownloadPlan,
    staged: &fs::File,
    checkpoint_len: u64,
) -> bool {
    (plan.item.hash.is_some() || plan.sha512.is_some())
        && verify_staged_file(plan, staged, checkpoint_len, None)
            .await
            .unwrap_or(false)
}

/// 直接校验当前暂存句柄，续传时在阻塞线程池上核对完整文件摘要。
pub(super) async fn verify_staged_file(
    plan: &DownloadPlan,
    staged: &fs::File,
    actual_len: u64,
    precomputed_hex: Option<&str>,
) -> DmcResult<bool> {
    if plan
        .item
        .expected_size
        .is_some_and(|size| actual_len != size)
    {
        return Ok(false);
    }
    let mut hash = plan.item.hash.as_ref();
    // Explicit manifest downloads authenticate the staged file itself, also for SHA-1-only packs.
    let streamed = precomputed_hex.filter(|_| plan.item.allow_mirrors);
    if let (Some(actual), Some(spec)) = (streamed, hash) {
        if !actual.eq_ignore_ascii_case(expected_hex(spec)) {
            return Ok(false);
        }
        hash = None;
    }
    if hash.is_none() && plan.sha512.is_none() {
        return Ok(true);
    }
    let file = staged.try_clone().await?.into_std().await;
    let hash = hash.cloned();
    let sha512 = plan.sha512.clone();
    blocking(move || verify_open_file(file, hash.as_ref(), sha512.as_deref())).await
}

fn verify_open_file(
    mut file: std::fs::File,
    spec: Option<&HashSpec>,
    sha512: Option<&str>,
) -> DmcResult<bool> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = spec.map(StreamingHasher::from_spec);
    let mut strong = sha512.map(|_| Sha512::new());
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if let Some(h) = &mut hasher {
            h.update(&buffer[..read]);
        }
        if let Some(h) = &mut strong {
            h.update(&buffer[..read]);
        }
    }
    Ok(hasher
        .zip(spec)
        .is_none_or(|(h, s)| h.finalize_hex().eq_ignore_ascii_case(expected_hex(s)))
        && strong
            .zip(sha512)
            .is_none_or(|(h, s)| hex::encode(h.finalize()).eq_ignore_ascii_case(s)))
}

fn expected_hex(spec: &HashSpec) -> &str {
    match spec {
        HashSpec::Sha1(hash) | HashSpec::Sha256(hash) => hash.trim(),
    }
}
