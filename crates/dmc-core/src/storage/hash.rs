//! 流式文件哈希与完整性校验辅助（64 KiB streaming SHA-1 / SHA-256 file hashing）。
//!
//! 统一封装同步与 `spawn_blocking` 异步文件指纹计算及比对，供存储、多源下载、Java 运行时与共享池复用。

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::error::{DmcError, DmcResult};
use crate::types::HashSpec;

/// Streaming read buffer size (64 KiB) used across file integrity checks.
pub const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// Synchronously computes the lowercase hex digest of `path` using the algorithm specified by `spec`.
pub fn hash_file_sync(path: &Path, spec: &HashSpec) -> DmcResult<String> {
    match spec {
        HashSpec::Sha1(_) => sha1_file_sync(path),
        HashSpec::Sha256(_) => sha256_file_sync(path),
    }
}

/// Asynchronously computes the lowercase hex digest of `path` on Tokio's blocking pool.
pub async fn hash_file(path: &Path, spec: &HashSpec) -> DmcResult<String> {
    let path = path.to_path_buf();
    let spec = spec.clone();
    tokio::task::spawn_blocking(move || hash_file_sync(&path, &spec))
        .await
        .map_err(|err| DmcError::internal(format!("File hash blocking task failed: {err}")))?
}

/// Synchronously verifies `path` against `expected` (`SHA-1` or `SHA-256`, case-insensitive hex).
pub fn verify_file_hash_sync(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let actual = hash_file_sync(path, expected)?;
    let expected_hex = match expected {
        HashSpec::Sha1(hex) | HashSpec::Sha256(hex) => hex.trim(),
    };
    Ok(actual.eq_ignore_ascii_case(expected_hex))
}

/// Asynchronously verifies `path` against `expected` on Tokio's blocking pool.
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let path = path.to_path_buf();
    let expected = expected.clone();
    tokio::task::spawn_blocking(move || verify_file_hash_sync(&path, &expected))
        .await
        .map_err(|err| DmcError::internal(format!("File hash verification task failed: {err}")))?
}

/// Synchronously computes the lowercase hex `SHA-1` digest of `path` using a 64 KiB buffer.
pub fn sha1_file_sync(path: &Path) -> DmcResult<String> {
    digest_file::<Sha1>(path)
}

/// Synchronously computes the lowercase hex `SHA-256` digest of `path` using a 64 KiB buffer.
pub fn sha256_file_sync(path: &Path) -> DmcResult<String> {
    digest_file::<Sha256>(path)
}

fn digest_file<D: Digest>(path: &Path) -> DmcResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = D::new();
    let mut buf = vec![0_u8; HASH_BUFFER_BYTES];
    loop {
        let count = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        hasher.update(&buf[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
#[path = "tests/hash.rs"]
mod tests;
