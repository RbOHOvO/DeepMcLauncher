//! Windows 目录及暂存目标的重解析点防护和原子写穿。

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use uuid::Uuid;

use super::{regular_file_len, MetadataDir};
use crate::storage::paths::sync_dir;
use crate::{DmcError, DmcResult};

impl MetadataDir {
    /// 在写句柄尚打开时读取暂存条目，允许原子发布时继续持有这个核验句柄。
    pub(in crate::storage) fn open_staged_file(&self, name: &str) -> DmcResult<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;

        let mut options = OpenOptions::new();
        let file = windows_open(options.read(true))
            .share_mode(7)
            .open(self.path.join(name))?;
        regular_file_len(&file)?;
        Ok(file)
    }
}

/// 禁止跟随重解析点，按目录防改名规则打开（不含 `FILE_SHARE_DELETE`）。
pub(super) fn windows_open(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(1).custom_flags(0x02200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
}

/// 禁止跟随重解析点，按普通文件只读共享规则打开（`FILE_SHARE_READ | WRITE | DELETE` + `BACKUP_SEMANTICS | OPEN_REPARSE_POINT`）。
pub(super) fn windows_open_file_read(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(7).custom_flags(0x02200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
}

/// 通过 Windows 写穿接口在同卷内原子改名。
pub(in crate::storage) fn move_file_write_through(
    from: &Path,
    to: &Path,
    replace_existing: bool,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }

    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dst) = (wide(from), wide(to));
    // Never set MOVEFILE_COPY_ALLOWED: strictly atomic same-volume rename with metadata write-through.
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace_existing {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 刷盘同目录临时文件，再原子替换目标。
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> DmcResult<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = path
        .parent()
        .ok_or_else(|| DmcError::invalid_params("Missing target directory"))?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .custom_flags(0x0020_0000);
    let mut file = options.open(&tmp)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        move_file_write_through(&tmp, path, true)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(tmp);
        return Err(error.into());
    }
    sync_dir(dir)
}
