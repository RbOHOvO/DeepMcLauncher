//! Mojang 官方运行时清单并发落盘与 Adoptium 压缩包流式下载安装器（`.staging` 原子切换）。
//!
//! Adoptium 通道采用边下载边算 SHA-256 的流式写盘，避免百兆压缩包驻留内存；Mojang 通道
//! 按「先验路径与软链 -> 8 并发下载校验 SHA-1 -> 落软链并原子替换」三阶段防半残与越权写。

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::java::archive::set_unix_executable;
use crate::java::platform::HostOs;
use crate::net::{
    redact_url_for_diagnostics, sanitize_reqwest_error, DEFAULT_CHUNK_IDLE_TIMEOUT,
    DEFAULT_REQUEST_TIMEOUT,
};

/// Java 压缩包的格式与安全解压接口。
pub use super::archive::{extract_verified_runtime_archive, ArchiveFormat};
/// 受管 Java 目录、Mojang 清单及 Adoptium 元数据。
pub use super::catalog::{
    adoptium_assets_api_url, adoptium_binary_url, mojang_platform_key, plan_target_dir,
    runtime_install_dir, AdoptiumAssetEntry, AdoptiumBinaryInfo, AdoptiumPackageInfo,
    MojangRuntimeCatalog, MojangRuntimeEntry, MojangRuntimeFileDownloads, MojangRuntimeFileEntry,
    MojangRuntimeFileManifest, MojangRuntimeManifestRef, MojangRuntimeVersionInfo,
    MOJANG_JAVA_RUNTIMES_URL,
};

#[path = "mojang_staging.rs"]
mod mojang;
/// 安装经过路径验证和摘要核验的 Mojang 运行时清单。
pub use mojang::install_mojang_runtime_manifest;

struct MojangFileJob {
    rel_path: String,
    target_path: PathBuf,
    url: String,
    expected_sha1: String,
    executable: bool,
}

/// 流式下载 Java 运行时压缩包并边写盘边校验 SHA-256，完成后通过 `spawn_blocking` 安全解压并原子切换。
///
/// 全程不把百兆压缩包整块读入内存；支持随时响应 `cancel` 取消并清理临时下载文件。
pub async fn install_java_archive_from_url(
    client: &reqwest::Client,
    url: &str,
    expected_sha256: Option<&str>,
    format: ArchiveFormat,
    dest_dir: &Path,
    os: HostOs,
    cancel: CancellationToken,
) -> DmcResult<PathBuf> {
    let tmp_dir = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(dest_dir)
        .join(".tmp_java_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let ext = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::TarGz => "tar.gz",
    };
    let archive_path = tmp_dir.join(format!("runtime_{}.{ext}", ulid::Ulid::new()));

    let stream_res =
        stream_url_to_file_sha256(client, url, &archive_path, expected_sha256, &cancel).await;
    if let Err(err) = stream_res {
        let _ = tokio::fs::remove_file(&archive_path).await;
        return Err(err);
    }

    let archive_owned = archive_path.clone();
    let dest_owned = dest_dir.to_path_buf();
    let extract_res = tokio::task::spawn_blocking(move || {
        // 上游流式下载已完成 SHA-256 校验，此处传 `None` 避免重复读取 150 MiB 压缩包。
        extract_verified_runtime_archive(&archive_owned, None, format, &dest_owned, os)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Java archive extraction panicked: {err}")))?;

    let _ = tokio::fs::remove_file(&archive_path).await;
    extract_res
}

async fn stream_url_to_file_sha256(
    client: &reqwest::Client,
    url: &str,
    dest_file: &Path,
    expected_sha256: Option<&str>,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    receive_archive(
        client.get(url).send(),
        url,
        dest_file,
        expected_sha256,
        cancel,
        DEFAULT_REQUEST_TIMEOUT,
    )
    .await
}

async fn receive_archive(
    request: impl std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    url: &str,
    dest_file: &Path,
    expected_sha256: Option<&str>,
    cancel: &CancellationToken,
    header_timeout: std::time::Duration,
) -> DmcResult<()> {
    let resp = receive_headers(request, cancel, header_timeout).await?;

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "Java runtime server ({}) returned HTTP {}",
            redact_url_for_diagnostics(url),
            resp.status().as_u16()
        )));
    }

    let file = File::create(dest_file).await?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut hasher = expected_sha256.map(|_| Sha256::new());
    let mut stream = resp.bytes_stream();

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DmcError::cancelled("Java runtime download cancelled")),
            res = tokio::time::timeout(DEFAULT_CHUNK_IDLE_TIMEOUT, stream.next()) => res,
        };
        match next_chunk {
            Ok(Some(Ok(chunk))) => {
                if !chunk.is_empty() {
                    writer.write_all(&chunk).await?;
                    if let Some(ref mut h) = hasher {
                        h.update(&chunk);
                    }
                }
            }
            Ok(Some(Err(err))) => {
                return Err(sanitize_reqwest_error(
                    "Failed reading Java runtime stream",
                    &err,
                ));
            }
            Ok(None) => break,
            Err(_) => {
                return Err(DmcError::network(format!(
                    "Java runtime stream idle timeout ({})",
                    redact_url_for_diagnostics(url)
                )));
            }
        }
    }
    writer.flush().await?;
    drop(writer);

    if let (Some(expected), Some(h)) = (expected_sha256, hasher) {
        let actual = hex::encode(h.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(DmcError::hash_mismatch(format!(
                "Java runtime archive SHA-256 mismatch: expected {expected}, got {actual}"
            )));
        }
    }
    Ok(())
}

async fn receive_headers(
    request: impl std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    cancel: &CancellationToken,
    header_timeout: std::time::Duration,
) -> DmcResult<reqwest::Response> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DmcError::cancelled("Java runtime download cancelled")),
        result = tokio::time::timeout(header_timeout, request) => result
            .map_err(|_| DmcError::network("Java runtime server response headers timed out"))?
            .map_err(|err| sanitize_reqwest_error("Java runtime download failed", &err)),
    }
}

async fn download_single_mojang_file(
    client: &reqwest::Client,
    job: MojangFileJob,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    let resp =
        receive_headers(client.get(&job.url).send(), cancel, DEFAULT_REQUEST_TIMEOUT).await?;

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "runtime file {} ({}) returned HTTP {}",
            job.rel_path,
            redact_url_for_diagnostics(&job.url),
            resp.status().as_u16()
        )));
    }

    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&job.target_path)
        .await?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut hasher = Sha1::new();
    let mut stream = resp.bytes_stream();

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DmcError::cancelled("Mojang Java runtime install cancelled")),
            res = tokio::time::timeout(DEFAULT_CHUNK_IDLE_TIMEOUT, stream.next()) => res,
        };
        match next_chunk {
            Ok(Some(Ok(chunk))) => {
                if !chunk.is_empty() {
                    writer.write_all(&chunk).await?;
                    hasher.update(&chunk);
                }
            }
            Ok(Some(Err(err))) => {
                return Err(sanitize_reqwest_error(
                    &format!("Failed reading runtime file {}", job.rel_path),
                    &err,
                ));
            }
            Ok(None) => break,
            Err(_) => {
                return Err(DmcError::network(format!(
                    "runtime file {} timed out",
                    job.rel_path
                )));
            }
        }
    }
    writer.flush().await?;
    drop(writer);

    let actual_sha1 = hex::encode(hasher.finalize());
    if !actual_sha1.eq_ignore_ascii_case(job.expected_sha1.trim()) {
        return Err(DmcError::hash_mismatch(format!(
            "SHA-1 mismatch for {}: expected {}, got {actual_sha1}",
            job.rel_path, job.expected_sha1
        )));
    }
    if job.executable {
        tokio::task::spawn_blocking(move || set_unix_executable(&job.target_path))
            .await
            .map_err(|err| DmcError::internal(format!("Mojang runtime chmod failed: {err}")))??;
    }
    Ok(())
}

#[cfg(test)]
#[path = "installer_tests.rs"]
mod tests;
