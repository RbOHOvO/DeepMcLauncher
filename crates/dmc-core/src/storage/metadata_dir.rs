//! 防重放与防软链替换的受控元数据目录操作（`MetadataDir`）。
//!
//! - Unix 基于父目录文件描述符执行相对路径 `openat` + `O_NOFOLLOW` + 目录 `fsync`；
//! - Windows 保持祖先目录句柄链开启防重命名，并通过 `MoveFileExW(..., MOVEFILE_WRITE_THROUGH)` 保障写穿持久化。

#[cfg(unix)]
mod relative_io;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use uuid::Uuid;

use super::paths::is_link;
#[cfg(windows)]
use super::paths::sync_dir;
#[cfg(unix)]
use super::paths::NOFOLLOW;
use crate::error::{DmcError, DmcResult, ErrorCode};

/// Unix binds lookups to a descriptor. Windows holds the parent chain open to prevent renames.
pub(super) struct MetadataDir {
    file: File,
    #[cfg(windows)]
    path: PathBuf,
    #[cfg(windows)]
    _parent: Option<std::rc::Rc<MetadataDir>>,
}

impl MetadataDir {
    pub(super) fn open(path: &Path) -> DmcResult<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(NOFOLLOW | relative_io::FLAGS.0);
        }
        #[cfg(windows)]
        windows_open(&mut options);
        let file = options.open(path)?;
        Self::checked(Self {
            file,
            #[cfg(windows)]
            path: path.to_owned(),
            #[cfg(windows)]
            _parent: None,
        })
    }

    pub(super) fn tighten_permissions(&self) -> DmcResult<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.file
                .set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    fn checked(dir: Self) -> DmcResult<Self> {
        let meta = dir.file.metadata()?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(DmcError::sandbox_violation("Invalid metadata directory"));
        }
        Ok(dir)
    }

    #[cfg(unix)]
    pub(super) fn child(&self, name: &str) -> DmcResult<Self> {
        Self::checked(Self {
            file: relative_io::open(&self.file, name, false)?,
        })
    }

    #[cfg(windows)]
    pub(super) fn child(self: &std::rc::Rc<Self>, name: &str) -> DmcResult<Self> {
        let mut child = Self::open(&self.path.join(name))?;
        child._parent = Some(self.clone());
        Ok(child)
    }

    fn create_child(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            relative_io::mkdir(&self.file, name)
        }
        #[cfg(windows)]
        {
            fs::create_dir(self.path.join(name))
        }
    }

    pub(super) fn mkdir(&self, name: &str) -> DmcResult<()> {
        self.create_child(name)?;
        self.sync()
    }

    pub(super) fn ensure_child(
        self: &std::rc::Rc<Self>,
        name: &str,
    ) -> DmcResult<std::rc::Rc<Self>> {
        match self.create_child(name) {
            Ok(()) => self.sync()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        Ok(std::rc::Rc::new(self.child(name)?))
    }

    fn sync(&self) -> DmcResult<()> {
        #[cfg(unix)]
        self.file.sync_all()?;
        Ok(())
    }

    pub(super) fn open_file(&self, name: &str) -> DmcResult<(File, u64)> {
        #[cfg(unix)]
        let f = relative_io::open(&self.file, name, false)?;
        #[cfg(windows)]
        let f = windows_open(OpenOptions::new().read(true)).open(self.path.join(name))?;
        let meta = f.metadata()?;
        if !meta.is_file() || is_link(&meta) {
            return Err(DmcError::sandbox_violation("Invalid metadata file"));
        }
        Ok((f, meta.len()))
    }

    pub(super) fn has_file(&self, name: &str) -> DmcResult<bool> {
        match self.open_file(name) {
            Ok(_) => Ok(true),
            Err(err) if err.code == ErrorCode::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    pub(super) fn read_bounded(&self, name: &str, max_bytes: u64) -> DmcResult<Vec<u8>> {
        let (mut f, len) = self.open_file(name)?;
        if len > max_bytes {
            return Err(DmcError::invalid_params(format!(
                "Metadata file '{name}' exceeds {max_bytes}-byte limit"
            )));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        (&mut f)
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(DmcError::invalid_params(format!(
                "Metadata file '{name}' exceeds {max_bytes}-byte limit"
            )));
        }
        Ok(bytes)
    }

    pub(super) fn replace(&self, name: &str, bytes: &[u8]) -> DmcResult<()> {
        #[cfg(windows)]
        {
            atomic_write(&self.path.join(name), bytes)
        }
        #[cfg(unix)]
        {
            let tmp = format!(".{}.tmp", Uuid::new_v4());
            let mut f = relative_io::open(&self.file, &tmp, true)?;
            let result = (|| -> io::Result<()> {
                f.write_all(bytes)?;
                f.sync_all()?;
                drop(f);
                relative_io::rename(&self.file, &tmp, name)
            })();
            if let Err(e) = result {
                let _ = relative_io::unlink(&self.file, &tmp);
                return Err(e.into());
            }
            self.sync()
        }
    }

    /// 在已绑定目录内单步独占创建普通临时文件（Unix `O_NOFOLLOW | O_EXCL`，Windows `OPEN_REPARSE_POINT`）。
    pub(super) fn create_temp(&self, name: &str) -> DmcResult<File> {
        #[cfg(unix)]
        {
            Ok(relative_io::open(&self.file, name, true)?)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
                return Err(DmcError::sandbox_violation("Invalid temporary filename"));
            }
            let f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
                .open(self.path.join(name))?;
            let meta = f.metadata()?;
            if !meta.is_file() || is_link(&meta) {
                return Err(DmcError::sandbox_violation("Invalid temporary file"));
            }
            Ok(f)
        }
    }

    pub(super) fn unlink(&self, name: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::unlink(&self.file, name)?;
        #[cfg(windows)]
        fs::remove_file(self.path.join(name))?;
        self.sync()
    }

    /// Atomically publish a new name without ever replacing a pre-existing directory.
    pub(super) fn publish(&self, from: &str, to: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::publish(&self.file, from, to)?;
        #[cfg(windows)]
        move_file_write_through(&self.path.join(from), &self.path.join(to), false)?;
        self.sync()
    }

    pub(super) fn rename(&self, from: &str, to: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::rename(&self.file, from, to)?;
        #[cfg(windows)]
        move_file_write_through(&self.path.join(from), &self.path.join(to), true)?;
        self.sync()
    }
}

#[cfg(windows)]
fn windows_open(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(1).custom_flags(0x02200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
}

#[cfg(windows)]
pub(super) fn move_file_write_through(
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

#[cfg(windows)]
fn atomic_write(path: &Path, bytes: &[u8]) -> DmcResult<()> {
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
