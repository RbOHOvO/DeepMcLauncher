//! `.part` 临时文件路径生成、流式 SHA-1/SHA-256 指纹校验与原子 `rename` 落盘。
//! `.part` staging path builder, streaming SHA-1/SHA-256 integrity checks, and atomic commit.

use std::path::{Path, PathBuf};

use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncReadExt;

use crate::error::DmcResult;
use crate::net::downloader::MultiSourceDownloader;
use crate::types::{DownloadItem, HashSpec};

/// Computes the `.part` staging path for a destination file (`<dest_path>.part`) without
/// clobbering existing file extensions.
pub fn part_path_for(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

/// Verifies a file on disk against an expected [`HashSpec`] (`SHA-1` or `SHA-256`).
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let mut file = fs::File::open(path).await?;
    let mut buf = vec![0_u8; 64 * 1024];

    let actual_hex = match expected {
        HashSpec::Sha1(_) => {
            let mut hasher = Sha1::new();
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hex::encode(hasher.finalize())
        }
        HashSpec::Sha256(_) => {
            let mut hasher = Sha256::new();
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hex::encode(hasher.finalize())
        }
    };

    let expected_hex = match expected {
        HashSpec::Sha1(h) | HashSpec::Sha256(h) => h.trim(),
    };
    Ok(actual_hex.eq_ignore_ascii_case(expected_hex))
}

impl MultiSourceDownloader {
    pub(crate) async fn verify_part_and_commit(
        &self,
        item: &DownloadItem,
        part_path: &Path,
        actual_len: u64,
    ) -> DmcResult<bool> {
        if let Some(exp_size) = item.expected_size {
            if actual_len != exp_size {
                return Ok(false);
            }
        }
        if let Some(ref spec) = item.hash {
            if !verify_file_hash(part_path, spec).await? {
                return Ok(false);
            }
        }
        fs::rename(part_path, &item.dest_path).await?;
        Ok(true)
    }
}
