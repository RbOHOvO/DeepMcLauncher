//! `.part` 临时文件路径、流式/共享阻塞池哈希核验、HTTP 206 `Content-Range` 校验与原子 `rename` 落盘。
//! `.part` staging path, shared `storage::hash` verification, RFC 9110 `Content-Range` guard, and commit.

use std::path::{Path, PathBuf};

use reqwest::header::{HeaderMap, CONTENT_RANGE};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::fs;

use crate::error::DmcResult;
use crate::net::downloader::MultiSourceDownloader;
use crate::storage::{sha1_file_sync, sha256_file_sync};
use crate::types::{DownloadItem, HashSpec};

pub(crate) enum StreamingHasher {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl StreamingHasher {
    pub(crate) fn from_spec(spec: &HashSpec) -> Self {
        match spec {
            HashSpec::Sha1(_) => Self::Sha1(Sha1::new()),
            HashSpec::Sha256(_) => Self::Sha256(Sha256::new()),
        }
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(bytes),
            Self::Sha256(h) => h.update(bytes),
        }
    }

    pub(crate) fn finalize_hex(self) -> String {
        match self {
            Self::Sha1(h) => hex::encode(h.finalize()),
            Self::Sha256(h) => hex::encode(h.finalize()),
        }
    }
}

/// Validates RFC 9110 `Content-Range: bytes <start>-<end>/<total>` on HTTP 206 responses so
/// mismatched offsets or sizes never corrupt an existing `.part` file via append.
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

/// Computes the `.part` staging path for a destination file (`<dest_path>.part`) without
/// clobbering existing file extensions.
pub fn part_path_for(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

pub(crate) fn compute_file_sha1_sync(path: &Path) -> DmcResult<String> {
    sha1_file_sync(path)
}

pub(crate) fn compute_file_sha256_sync(path: &Path) -> DmcResult<String> {
    sha256_file_sync(path)
}

/// Verifies a file on disk against an expected [`HashSpec`] (`SHA-1` or `SHA-256`), delegating to
/// [`crate::storage::verify_file_hash`] on Tokio's blocking pool (C3).
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    crate::storage::verify_file_hash(path, expected).await
}

impl MultiSourceDownloader {
    pub(crate) async fn verify_part_and_commit(
        &self,
        item: &DownloadItem,
        part_path: &Path,
        actual_len: u64,
        precomputed_hex: Option<&str>,
    ) -> DmcResult<bool> {
        if let Some(exp_size) = item.expected_size {
            if actual_len != exp_size {
                return Ok(false);
            }
        }
        if let Some(ref spec) = item.hash {
            let expected_hex = match spec {
                HashSpec::Sha1(h) | HashSpec::Sha256(h) => h.trim(),
            };
            let matches = match precomputed_hex {
                Some(actual) => actual.eq_ignore_ascii_case(expected_hex),
                None => verify_file_hash(part_path, spec).await?,
            };
            if !matches {
                return Ok(false);
            }
        }
        fs::rename(part_path, &item.dest_path).await?;
        Ok(true)
    }
}
