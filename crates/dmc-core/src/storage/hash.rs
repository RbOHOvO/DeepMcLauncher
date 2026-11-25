//! 64 KiB 流式文件哈希与完整性校验辅助（SHA-1 / SHA-256 同步与阻塞池异步封装）。
//!
//! 统一封装定长缓冲流式摘要计算，消除下载器、Java 归档校验与共享资源池中的重复哈希循环，
//! 避免把上百 MiB 的客户端或运行时大文件一次性读入内存。

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::error::{DmcError, DmcResult};
use crate::types::HashSpec;

/// 流式计算文件哈希使用的固定分块缓冲大小（64 KiB）。
pub const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// 按 `spec` 指定的算法（SHA-1 或 SHA-256）同步流式计算 `path` 的小写十六进制摘要。
pub fn hash_file_sync(path: &Path, spec: &HashSpec) -> DmcResult<String> {
    match spec {
        HashSpec::Sha1(_) => sha1_file_sync(path),
        HashSpec::Sha256(_) => sha256_file_sync(path),
    }
}

/// 在 Tokio 阻塞池中异步流式计算 `path` 的小写十六进制摘要。
pub async fn hash_file(path: &Path, spec: &HashSpec) -> DmcResult<String> {
    let path = path.to_path_buf();
    let spec = spec.clone();
    tokio::task::spawn_blocking(move || hash_file_sync(&path, &spec))
        .await
        .map_err(|err| DmcError::internal(format!("File hash blocking task failed: {err}")))?
}

/// 同步校验磁盘文件 `path` 的实际哈希是否与 `expected` 匹配（忽略十六进制大小写）。
pub fn verify_file_hash_sync(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let actual = hash_file_sync(path, expected)?;
    let expected_hex = match expected {
        HashSpec::Sha1(hex) | HashSpec::Sha256(hex) => hex.trim(),
    };
    Ok(actual.eq_ignore_ascii_case(expected_hex))
}

/// 在 Tokio 阻塞池中异步校验磁盘文件 `path` 的哈希是否与 `expected` 匹配。
pub async fn verify_file_hash(path: &Path, expected: &HashSpec) -> DmcResult<bool> {
    let path = path.to_path_buf();
    let expected = expected.clone();
    tokio::task::spawn_blocking(move || verify_file_hash_sync(&path, &expected))
        .await
        .map_err(|err| DmcError::internal(format!("File hash verification task failed: {err}")))?
}

/// 使用 64 KiB 缓冲同步计算文件的 `SHA-1` 小写十六进制摘要。
pub fn sha1_file_sync(path: &Path) -> DmcResult<String> {
    digest_file::<Sha1>(path)
}

/// 使用 64 KiB 缓冲同步计算文件的 `SHA-256` 小写十六进制摘要。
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
