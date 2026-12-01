//! 单张拖放票据的串行物化与基于偏移定位读取（`read_at` / `seek_read`）的私有暂存副本守卫。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use dmc_core::{DmcError, DmcResult};
use ulid::Ulid;

use super::DROP_TICKET_TTL;
use crate::fs_nofollow::{ensure_private_dir, is_symlink_or_reparse};

/// 单个拖放归档暂存上限（2 GiB）。
const MAX_STAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// 私有暂存文件句柄守卫：最后一个 `Arc` 释放时自动清理独立 `<ticket_id>_<ulid>` 暂存子目录。
#[derive(Debug)]
pub(crate) struct StagedDropFile {
    pub(crate) staged_path: PathBuf,
    pub(crate) size_bytes: u64,
    stage_dir: PathBuf,
}

impl Drop for StagedDropFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.stage_dir);
    }
}

fn read_at_offset(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        file.seek_read(buf, offset)
    }
}

fn copy_positional_exact(src: &File, dst: &mut File, expected_len: u64) -> DmcResult<()> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut offset = 0u64;
    let limit = expected_len.saturating_add(1);
    while offset < limit {
        let to_read = usize::try_from((limit - offset).min(buf.len() as u64)).unwrap_or(buf.len());
        let n = read_at_offset(src, &mut buf[..to_read], offset)?;
        if n == 0 {
            break;
        }
        offset = offset.saturating_add(n as u64);
        if offset > expected_len {
            return Err(DmcError::conflict(
                "拖放源文件在读取期间长度增长，请重新拖入。",
            ));
        }
        dst.write_all(&buf[..n])?;
    }
    if offset != expected_len {
        return Err(DmcError::conflict(
            "拖放源文件在读取期间长度变化，请重新拖入。",
        ));
    }
    Ok(())
}

/// Quota accounting can inspect a completed copy while another ticket is being staged.
#[derive(Default)]
pub(super) struct StagingSlot {
    copy_lock: Mutex<()>,
    pub(super) cached: Mutex<Option<Arc<StagedDropFile>>>,
}

#[derive(Clone)]
pub(crate) struct DropTicket {
    pub(super) id: String,
    pub(super) normalized_path: PathBuf,
    pub(super) file_name: String,
    pub(super) file: Arc<File>,
    pub(super) expected_len: u64,
    pub(super) expected_modified: Option<SystemTime>,
    #[cfg(unix)]
    pub(super) expected_dev_ino: (u64, u64),
    pub(super) issued_at: Instant,
    pub(super) staged_slot: Arc<StagingSlot>,
}

impl DropTicket {
    pub(super) fn is_expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.issued_at) > DROP_TICKET_TTL
    }

    /// 返回用户原始拖放的规范化路径（供 L3 红框弹窗展示与核对，避免暴露内部暂存 ULID 路径）。
    pub(crate) fn display_path(&self) -> &Path {
        &self.normalized_path
    }

    /// 串行化单张票据物化，使用偏移读取（零共享游标污染）与独立子目录（零并发互删）。
    pub(crate) fn materialize(&self, staging_root: &Path) -> DmcResult<Arc<StagedDropFile>> {
        let _copy = self
            .staged_slot
            .copy_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cached = self
            .staged_slot
            .cached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(existing) = cached.filter(|copy| copy.staged_path.is_file()) {
            return Ok(existing);
        }
        self.verify_source()?;
        self.publish_copy(self.stage_copy(staging_root)?)
    }

    fn publish_copy(&self, staged: StagedDropFile) -> DmcResult<Arc<StagedDropFile>> {
        // The guard removes an unpublishable copy, including equal-length edits during I/O.
        self.verify_source()?;
        let staged = Arc::new(staged);
        *self
            .staged_slot
            .cached
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&staged));
        Ok(staged)
    }

    fn verify_source(&self) -> DmcResult<()> {
        let meta = self.file.metadata()?;
        if !meta.is_file() || is_symlink_or_reparse(&meta) {
            return Err(DmcError::sandbox_violation(
                "拖放源文件不是受信任的普通文件。",
            ));
        }
        if meta.len() != self.expected_len || meta.modified().ok() != self.expected_modified {
            return Err(DmcError::conflict(
                "拖放源文件在导入前已发生变更，请重新拖入后再试。",
            ));
        }
        if meta.len() > MAX_STAGE_BYTES {
            return Err(DmcError::invalid_params("拖放文件超过 2 GiB 暂存上限。"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (meta.dev(), meta.ino()) != self.expected_dev_ino {
                return Err(DmcError::conflict("拖放源文件身份不匹配，请重新拖入。"));
            }
        }
        Ok(())
    }

    fn stage_copy(&self, staging_root: &Path) -> DmcResult<StagedDropFile> {
        ensure_private_dir(staging_root)?;
        let stage_dir = staging_root.join(format!("{}_{}", self.id, Ulid::new()));
        ensure_private_dir(&stage_dir)?;
        let staged_path = stage_dir.join(&self.file_name);

        // The directory belongs to this copy. Dropping its guard also cleans up a partial write.
        let staged = StagedDropFile {
            staged_path,
            size_bytes: self.expected_len,
            stage_dir,
        };
        let mut dst = create_staged_file(&staged.staged_path)?;
        copy_positional_exact(&self.file, &mut dst, self.expected_len)?;
        dst.flush()?;
        dst.sync_data()?;
        Ok(staged)
    }
}

fn create_staged_file(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    opts.open(path)
}

#[cfg(test)]
#[path = "drop_stage_tests.rs"]
mod tests;
