//! 为下载目标绑定安全父目录，合并同路径下载并管理独占临时文件。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, Weak};

use tokio::fs::File;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use super::verify::{checkpoint_name, destination_name_key, STAGING_DIR};

use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::{DmcError, DmcResult, ErrorCode};

type TargetLocks = HashMap<((u64, u64), String), Weak<Mutex<()>>>;
static TARGET_LOCKS: LazyLock<StdMutex<TargetLocks>> = LazyLock::new(StdMutex::default);

/// 打开或创建目标文件的父目录，逐段拒绝链接与重解析点。
pub(crate) async fn bind_destination(path: &Path) -> DmcResult<Arc<BoundTarget>> {
    let path = std::path::absolute(path)?;
    blocking(move || {
        // macOS 自带这两个根别名，替换后仍从根目录逐段验证，不解析用户路径上的链接。
        #[cfg(target_os = "macos")]
        let path = ["/var", "/tmp"]
            .into_iter()
            .find_map(|alias| {
                path.strip_prefix(alias)
                    .ok()
                    .map(|rest| Path::new("/private").join(&alias[1..]).join(rest))
            })
            .unwrap_or(path);
        if path.components().any(|part| {
            let part = part.as_os_str().to_string_lossy();
            let part = if cfg!(windows) {
                part.trim_end_matches([' ', '.'])
            } else {
                &part
            };
            part.eq_ignore_ascii_case(STAGING_DIR)
        }) {
            return Err(DmcError::invalid_params(
                "Download destination uses the reserved staging directory.",
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| DmcError::invalid_params("Download destination must be a file."))?;
        let file = path
            .file_name()
            .ok_or_else(|| DmcError::invalid_params("Download destination must be a file."))?;
        Ok(Arc::new(
            BoundDir::open_or_create(parent)?.file(Path::new(file))?,
        ))
    })
    .await
}

/// 对同一目标串行化校验、下载和发布，同时允许排队任务取消。
pub(crate) async fn lock_destination(
    target: &BoundTarget,
    cancel: &CancellationToken,
    batch_stop: &CancellationToken,
) -> DmcResult<OwnedMutexGuard<()>> {
    let (parent_identity, filename) = target.directory_identity_and_name();
    let key = (parent_identity, destination_name_key(filename));
    let lock = {
        let mut table = TARGET_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        table.retain(|_, lock| lock.strong_count() != 0);
        match table.get(&key).and_then(Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(Mutex::new(()));
                table.insert(key, Arc::downgrade(&lock));
                lock
            }
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("Download cancelled.")),
        () = batch_stop.cancelled() => Err(DmcError::cancelled("Batch download stopped.")),
        guard = lock.lock_owned() => Ok(guard),
    }
}

/// 在同一个目标目录中独占创建、续写并发布的下载临时文件。
pub(super) struct StagedDownload {
    target: BoundTarget,
    checkpoint: BoundTarget,
    /// 下载期间保持同一个文件句柄，禁止按路径重新打开写入。
    pub(super) file: File,
}

impl StagedDownload {
    /// 新建唯一暂存文件，并从已有的安全续传文件复制尚未完成的内容。
    pub(super) async fn begin(
        dest: Arc<BoundTarget>,
        expected_size: Option<u64>,
    ) -> DmcResult<Self> {
        let (mut staged, existing) = blocking(move || {
            let (_, name) = dest.directory_identity_and_name();
            let stage = dest.staging_dir(STAGING_DIR)?;
            let checkpoint = stage.target(Path::new(&checkpoint_name(name)), false)?;
            let existing = checkpoint
                .open()
                .map_err(|_| DmcError::sandbox_violation("Invalid download checkpoint file."))?;
            let target = stage.target(Path::new(&format!("{}.part", Ulid::new())), false)?;
            let file = File::from_std(target.create_new()?);
            Ok((
                Self {
                    target,
                    checkpoint,
                    file,
                },
                existing,
            ))
        })
        .await?;

        if let Some((file, len)) = existing {
            if expected_size.is_none_or(|size| len <= size) {
                let mut file = File::from_std(file);
                if let Err(err) = tokio::io::copy(&mut file, &mut staged.file).await {
                    let _ = staged.finish(None, false).await;
                    return Err(err.into());
                }
            }
        }
        Ok(staged)
    }

    pub(super) fn invalidate_checkpoint(&self) -> DmcResult<()> {
        remove_if_present(&self.checkpoint)
    }

    /// 持有已校验的句柄直到发布成品、保存续传进度或清理暂存文件。
    pub(super) async fn finish(
        self,
        final_dest: Option<Arc<BoundTarget>>,
        preserve: bool,
    ) -> DmcResult<()> {
        let Self {
            target,
            checkpoint,
            file,
        } = self;
        let file = file.into_std().await;
        blocking(move || {
            if let Some(final_dest) = final_dest {
                target.rename_verified(&final_dest, &file)?;
                remove_if_present(&checkpoint)
            } else if preserve {
                target.rename_verified(&checkpoint, &file)
            } else {
                remove_if_present(&target)
            }
        })
        .await
    }
}

fn remove_if_present(target: &BoundTarget) -> DmcResult<()> {
    match target.unlink() {
        Err(err) if err.code == ErrorCode::NotFound => Ok(()),
        result => result,
    }
}

/// 在线程池中执行绑定句柄的短同步文件操作。
pub(crate) async fn blocking<T: Send + 'static>(
    action: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    tokio::task::spawn_blocking(action)
        .await
        .map_err(|_| DmcError::internal("Download filesystem task failed."))?
}
