//! Mojang 官方运行时清单并发落盘与 Adoptium 压缩包流式下载安装器（`.staging` 原子切换）。
//! Streaming Adoptium archive installer and concurrent Mojang runtime manifest materializer.

use std::path::{Path, PathBuf};

use futures_util::stream::{self, StreamExt};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::java::archive::{
    apply_unix_executable_permissions, commit_staging_dir, create_staging_dir, locate_java_in_dir,
    safe_join_relative, set_unix_executable, validate_symlink_target_in_root,
};
use crate::java::platform::HostOs;
use crate::net::{
    redact_url_userinfo, sanitize_reqwest_error, DEFAULT_CHUNK_IDLE_TIMEOUT,
    DEFAULT_REQUEST_TIMEOUT,
};

pub use super::archive::{extract_verified_runtime_archive, ArchiveFormat};
pub use super::catalog::{
    adoptium_assets_api_url, adoptium_binary_url, mojang_platform_key, plan_target_dir,
    runtime_install_dir, AdoptiumAssetEntry, AdoptiumBinaryInfo, AdoptiumPackageInfo,
    MojangRuntimeCatalog, MojangRuntimeEntry, MojangRuntimeFileDownloads, MojangRuntimeFileEntry,
    MojangRuntimeFileManifest, MojangRuntimeManifestRef, MojangRuntimeVersionInfo,
    MOJANG_JAVA_RUNTIMES_URL,
};

const MOJANG_MANIFEST_CONCURRENCY: usize = 8;

/// Streams a Java runtime archive to disk while computing SHA-256 on the fly (never buffering the
/// whole archive in RAM), then extracts into `dest_dir` via `spawn_blocking` + atomic staging.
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
        // SHA-256 was already verified during streaming above; pass `None` to avoid re-reading 150 MiB.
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
    let send_fut = client.get(url).timeout(DEFAULT_REQUEST_TIMEOUT).send();
    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DmcError::cancelled("Java runtime download cancelled")),
        res = send_fut => res.map_err(|err| sanitize_reqwest_error("Java runtime download failed", &err))?,
    };

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "Java runtime server ({}) returned HTTP {}",
            redact_url_userinfo(url),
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
                    redact_url_userinfo(url)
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

struct MojangFileJob {
    rel_path: String,
    target_path: PathBuf,
    url: String,
    expected_sha1: String,
    executable: bool,
}

/// Materializes a Mojang per-file Java runtime manifest into a `.staging-<ulid>` directory using
/// bounded concurrency, symlink escape checks, and SHA-1 verification before atomic swap.
pub async fn install_mojang_runtime_manifest(
    client: &reqwest::Client,
    manifest: &MojangRuntimeFileManifest,
    dest_dir: &Path,
    os: HostOs,
    cancel: CancellationToken,
) -> DmcResult<PathBuf> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("Mojang Java runtime install cancelled"));
    }

    let staging_dir = create_staging_dir(dest_dir)?;
    let result = populate_mojang_staging(client, manifest, &staging_dir, os, &cancel).await;

    match result {
        Ok(rel_java) => {
            if let Err(err) = commit_staging_dir(&staging_dir, dest_dir) {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
            Ok(dest_dir.join(rel_java))
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging_dir);
            Err(err)
        }
    }
}

async fn populate_mojang_staging(
    client: &reqwest::Client,
    manifest: &MojangRuntimeFileManifest,
    staging_dir: &Path,
    os: HostOs,
    cancel: &CancellationToken,
) -> DmcResult<PathBuf> {
    let mut file_jobs: Vec<MojangFileJob> = Vec::new();
    let mut link_jobs: Vec<(PathBuf, String)> = Vec::new();

    // Pass 1: Validate every entry path & symlink target upfront before downloading.
    for (rel_path, entry) in &manifest.files {
        let target_path = safe_join_relative(staging_dir, Path::new(rel_path))?;
        match entry.entry_type.as_str() {
            "directory" => {
                std::fs::create_dir_all(&target_path)?;
            }
            "file" => {
                let raw = entry.downloads.as_ref().ok_or_else(|| {
                    DmcError::invalid_params(format!("missing downloads for {rel_path}"))
                })?;
                if let Some(parent) = target_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                file_jobs.push(MojangFileJob {
                    rel_path: rel_path.clone(),
                    target_path,
                    url: raw.raw.url.clone(),
                    expected_sha1: raw.raw.sha1.clone(),
                    executable: entry.executable,
                });
            }
            "link" => {
                if let Some(link_target) = &entry.target {
                    validate_symlink_target_in_root(staging_dir, &target_path, link_target)?;
                    link_jobs.push((target_path, link_target.clone()));
                }
            }
            _ => {}
        }
    }

    // Pass 2: Download files concurrently (`buffer_unordered(8)`), cancelling siblings on error.
    let worker_cancel = cancel.child_token();
    let mut stream = stream::iter(file_jobs)
        .map(|job| {
            let client = client.clone();
            let tok = worker_cancel.clone();
            async move { download_single_mojang_file(&client, job, &tok).await }
        })
        .buffer_unordered(MOJANG_MANIFEST_CONCURRENCY);

    while let Some(res) = stream.next().await {
        if let Err(err) = res {
            worker_cancel.cancel();
            return Err(err);
        }
    }

    // Pass 3: Materialize validated relative symlinks and executable permissions.
    #[cfg(unix)]
    for (target_path, link_target) in link_jobs {
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&target_path);
        std::os::unix::fs::symlink(&link_target, &target_path)?;
    }
    #[cfg(not(unix))]
    let _ = link_jobs;

    let staging_owned = staging_dir.to_path_buf();
    tokio::task::spawn_blocking(move || -> DmcResult<PathBuf> {
        apply_unix_executable_permissions(&staging_owned)?;
        let staged_java = locate_java_in_dir(&staging_owned, os).ok_or_else(|| {
            DmcError::not_found(format!(
                "Mojang runtime contains no `{}` executable",
                os.java_executable_name()
            ))
        })?;
        staged_java
            .strip_prefix(&staging_owned)
            .map(Path::to_path_buf)
            .map_err(|_| DmcError::internal("located Java path outside staging directory"))
    })
    .await
    .map_err(|err| DmcError::internal(format!("Mojang runtime finalize panicked: {err}")))?
}

async fn download_single_mojang_file(
    client: &reqwest::Client,
    job: MojangFileJob,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    let send_fut = client.get(&job.url).timeout(DEFAULT_REQUEST_TIMEOUT).send();
    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DmcError::cancelled("Mojang Java runtime install cancelled")),
        res = send_fut => res.map_err(|err| sanitize_reqwest_error(&format!("Failed fetching runtime file {}", job.rel_path), &err))?,
    };

    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "runtime file {} ({}) returned HTTP {}",
            job.rel_path,
            redact_url_userinfo(&job.url),
            resp.status().as_u16()
        )));
    }

    let file = File::create(&job.target_path).await?;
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
        set_unix_executable(&job.target_path)?;
    }
    Ok(())
}
