//! Mojang 运行时的联网前清单校验、分阶段写盘与同卷原子发布。

use futures_util::stream::{self, StreamExt};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

use super::{download_single_mojang_file, HostOs, MojangFileJob, MojangRuntimeFileManifest};
use crate::java::archive::{
    apply_unix_executable_permissions, commit_staging_dir, create_staging_dir, locate_java_in_dir,
    safe_join_relative, validate_symlink_target_in_root,
};
use crate::{DmcError, DmcResult};

const MOJANG_MANIFEST_CONCURRENCY: usize = 8;

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(job).await.map_err(|err| {
        DmcError::internal(format!("Mojang runtime filesystem task failed: {err}"))
    })?
}

fn check_cancel(cancel: &CancellationToken) -> DmcResult<()> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("Mojang Java runtime install cancelled"));
    }
    Ok(())
}

/// 按 Mojang 逐文件运行时清单将 Java 落盘到 `.staging-<ulid>` 并原子切换至 `dest_dir`。
///
/// 全程分三阶段：先验所有相对路径与软链目标防越权写，再以 8 并发流式下载并逐个核对 SHA-1，
/// 全部无误后才落盘软链、恢复执行位并原子提交；任意失败均清理临时目录。
pub async fn install_mojang_runtime_manifest(
    client: &reqwest::Client,
    manifest: &MojangRuntimeFileManifest,
    dest_dir: &Path,
    os: HostOs,
    cancel: CancellationToken,
) -> DmcResult<PathBuf> {
    check_cancel(&cancel)?;
    let dest = dest_dir.to_owned();
    let staging_dir = blocking(move || create_staging_dir(&dest)).await?;
    let result = populate_mojang_staging(client, manifest, &staging_dir, os, &cancel).await;
    let dest = dest_dir.to_owned();

    blocking(move || {
        let committed = result.and_then(|relative| {
            check_cancel(&cancel)?;
            commit_staging_dir(&staging_dir, &dest)?;
            Ok(dest.join(relative))
        });
        if committed.is_err() {
            let _ = std::fs::remove_dir_all(&staging_dir);
        }
        committed
    })
    .await
}

async fn populate_mojang_staging(
    client: &reqwest::Client,
    manifest: &MojangRuntimeFileManifest,
    staging_dir: &Path,
    os: HostOs,
    cancel: &CancellationToken,
) -> DmcResult<PathBuf> {
    let mut directories = BTreeSet::new();
    let mut file_jobs: Vec<MojangFileJob> = Vec::new();
    let mut link_jobs: Vec<(PathBuf, String)> = Vec::new();

    // 阶段 1：联网前先全量校验每条相对路径与软链目标，防止恶意清单中途写穿 staging 目录。
    for (rel_path, entry) in &manifest.files {
        check_cancel(cancel)?;
        let target_path = safe_join_relative(staging_dir, Path::new(rel_path))?;
        match entry.entry_type.as_str() {
            "directory" => {
                directories.insert(target_path);
            }
            "file" => {
                let raw = entry.downloads.as_ref().ok_or_else(|| {
                    DmcError::invalid_params(format!("missing downloads for {rel_path}"))
                })?;
                if let Some(parent) = target_path.parent() {
                    directories.insert(parent.to_owned());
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

    let prep_cancel = cancel.clone();
    blocking(move || {
        for directory in directories {
            check_cancel(&prep_cancel)?;
            std::fs::create_dir_all(directory)?;
        }
        Ok(())
    })
    .await?;

    // 阶段 2：8 并发下载普通文件并校验 SHA-1，任一失败立刻取消子令牌中止其余在途请求。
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

    // 阶段 3：文件全部就绪后再落盘相对软链并恢复可执行权限（含 `lib/jspawnhelper`）。
    let staging_owned = staging_dir.to_path_buf();
    let cancel = cancel.clone();
    blocking(move || {
        check_cancel(&cancel)?;
        #[cfg(unix)]
        for (target_path, link_target) in link_jobs {
            check_cancel(&cancel)?;
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let _ = std::fs::remove_file(&target_path);
            std::os::unix::fs::symlink(&link_target, &target_path)?;
        }
        #[cfg(not(unix))]
        let _ = link_jobs;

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
}
