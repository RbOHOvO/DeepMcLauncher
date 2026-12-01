//! 防重放与防软链替换的受控元数据目录操作（`MetadataDir`）。
//!
//! - Unix 基于父目录文件描述符执行相对路径 `openat` + `O_NOFOLLOW` + 目录 `fsync`；
//! - Windows 保持祖先目录句柄链开启防重命名，并通过 `MoveFileExW(..., MOVEFILE_WRITE_THROUGH)` 保障写穿持久化。

#[cfg(unix)]
mod relative_io;
mod remove_tree;
pub(super) use remove_tree::{file_identity, BoundEntry, RawBoundChild};
#[cfg(windows)]
mod windows_io;
#[cfg(windows)]
/// 通过绑定目录或同卷路径原子发布文件。
pub(super) use windows_io::move_file_write_through;
#[cfg(windows)]
use windows_io::{atomic_write, windows_open, windows_open_file_read};

use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::Write;
use std::io::{self, Read};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(unix)]
use uuid::Uuid;

use super::paths::is_link;
#[cfg(unix)]
use super::paths::NOFOLLOW;
use crate::error::{DmcError, DmcResult, ErrorCode};

/// Unix 绑定目录描述符，Windows 持有祖先句柄以阻止目录改名。
pub(super) struct MetadataDir {
    #[cfg(unix)]
    file: File,
    #[cfg(windows)]
    file: std::sync::Arc<File>,
    #[cfg(windows)]
    path: PathBuf,
    #[cfg(windows)]
    ancestors: Vec<std::sync::Arc<File>>,
}

impl MetadataDir {
    /// 打开目录句柄并拒绝软链和重解析点。
    pub(super) fn open(path: &Path) -> DmcResult<Self> {
        let file = nofollow_options(true).open(path)?;
        Self::checked(Self {
            #[cfg(unix)]
            file,
            #[cfg(windows)]
            file: file.into(),
            #[cfg(windows)]
            path: path.to_owned(),
            #[cfg(windows)]
            ancestors: Vec::new(),
        })
    }

    /// Keep the directory object allocated across approval while allowing rename and unlink.
    pub(super) fn pin_identity(&self) -> DmcResult<File> {
        #[cfg(unix)]
        return Ok(self.file.try_clone()?);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // The existing directory handle denies rename while we open the pin.
            Ok(windows_open(OpenOptions::new().read(true))
                .share_mode(7)
                .open(&self.path)?)
        }
    }

    /// 在 Unix 将目录收紧到当前用户权限。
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
    /// 通过现有绑定打开一层真实子目录。
    pub(super) fn child(&self, name: &str) -> DmcResult<Self> {
        Self::checked(Self {
            file: relative_io::open(&self.file, name, false)?,
        })
    }

    #[cfg(windows)]
    /// 通过现有绑定打开一层真实子目录。
    pub(super) fn child(&self, name: &str) -> DmcResult<Self> {
        let mut child = Self::open(&self.path.join(name))?;
        child.ancestors.clone_from(&self.ancestors);
        child.ancestors.push(self.file.clone());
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

    /// 创建单层目录并同步父目录。
    pub(super) fn mkdir(&self, name: &str) -> DmcResult<()> {
        self.create_child(name)?;
        self.sync()
    }

    /// 确保受控子目录存在并返回共享句柄。
    pub(super) fn ensure_child(
        self: &std::rc::Rc<Self>,
        name: &str,
    ) -> DmcResult<std::rc::Rc<Self>> {
        Ok(std::rc::Rc::new(self.ensure_directory(name)?))
    }

    /// 创建并打开真实子目录，拒绝跟随链接。
    pub(super) fn ensure_directory(&self, name: &str) -> DmcResult<Self> {
        match self.create_child(name) {
            Ok(()) => self.sync()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        self.child(name)
    }

    /// 同步已打开目录。
    pub(super) fn sync(&self) -> DmcResult<()> {
        #[cfg(unix)]
        self.file.sync_all()?;
        Ok(())
    }

    /// 打开绑定目录中的普通文件及其大小。
    pub(super) fn open_file(&self, name: &str) -> DmcResult<(File, u64)> {
        #[cfg(unix)]
        let f = relative_io::open(&self.file, name, false).map_err(map_open_nofollow_error)?;
        #[cfg(windows)]
        let f = windows_open_file_read(OpenOptions::new().read(true))
            .open(self.path.join(name))
            .map_err(map_open_nofollow_error)?;
        let len = regular_file_len(&f)?;
        Ok((f, len))
    }

    /// 判断绑定目录是否有该普通文件。
    pub(super) fn has_file(&self, name: &str) -> DmcResult<bool> {
        match self.open_file(name) {
            Ok(_) => Ok(true),
            Err(err) if err.code == ErrorCode::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 在硬字节预算内完整读取普通文件。
    pub(super) fn read_bounded(&self, name: &str, max_bytes: u64) -> DmcResult<Vec<u8>> {
        let too_large = || {
            DmcError::invalid_params(format!(
                "Metadata file '{name}' exceeds {max_bytes}-byte limit"
            ))
        };
        let (mut f, len) = self.open_file(name)?;
        if len > max_bytes {
            return Err(too_large());
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        (&mut f)
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        (bytes.len() as u64 <= max_bytes)
            .then_some(bytes)
            .ok_or_else(too_large)
    }

    /// 将字节刷盘后原子替换文件。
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
                .read(true)
                .write(true)
                .create_new(true)
                .share_mode(7) // 核验及改名时允许同一暂存文件的第二个句柄。
                .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
                .open(self.path.join(name))?;
            let meta = f.metadata()?;
            if !meta.is_file() || is_link(&meta) {
                return Err(DmcError::sandbox_violation("Invalid temporary file"));
            }
            Ok(f)
        }
    }

    /// 从绑定目录移除一个文件并同步。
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

    /// 在同一个绑定目录内替换文件。
    pub(super) fn rename(&self, from: &str, to: &str) -> DmcResult<()> {
        self.rename_to(from, self, to)
    }

    /// 在两个绑定目录之间原子改名并同步目录。
    pub(super) fn rename_to(&self, from: &str, dest: &Self, to: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::rename_to(&self.file, from, &dest.file, to)?;
        #[cfg(windows)]
        move_file_write_through(&self.path.join(from), &dest.path.join(to), true)?;
        dest.sync()?;
        self.sync()
    }

    #[cfg(unix)]
    /// 捕获暂存条目的 inode，核实后通过目录描述符原子发布。
    pub(super) fn rename_verified(
        &self,
        from: &str,
        dest: &Self,
        to: &str,
        expected: (u64, u64),
    ) -> DmcResult<()> {
        let matches = |name| -> DmcResult<bool> {
            let (file, _) = self.open_file(name)?;
            Ok(file_identity(&file)? == expected)
        };
        let publish = |name| {
            if !matches(name)? {
                return Err(DmcError::conflict(
                    "Staged file identity changed before publication",
                ));
            }
            self.rename_to(name, dest, to)
        };
        // 核实捕获的 inode，随后发布只使用独占名称。
        let captured = format!(".publish-{}.tmp", Uuid::new_v4());
        match relative_io::link(&self.file, from, &captured) {
            Ok(()) => {}
            // FAT 等文件系统不支持硬链接；直接在同一描述符内打开、复核并紧接着改名。
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                ) =>
            {
                return publish(from);
            }
            Err(error) => return Err(error.into()),
        }
        let result = publish(&captured);
        match relative_io::unlink(&self.file, &captured) {
            Ok(()) => self.sync()?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if result.is_ok() => return Err(err.into()),
            Err(_) => {}
        }
        result?;
        if matches(from).unwrap_or(false) {
            self.unlink(from)?;
        }
        Ok(())
    }

    /// 复制绑定句柄并保留 Windows 祖先保护。
    pub(super) fn duplicate(&self) -> DmcResult<Self> {
        Ok(Self {
            #[cfg(unix)]
            file: self.file.try_clone()?,
            #[cfg(windows)]
            file: self.file.clone(),
            #[cfg(windows)]
            path: self.path.clone(),
            #[cfg(windows)]
            ancestors: self.ancestors.clone(),
        })
    }

    /// 读取用于比对同一目录的卷与文件标识。
    pub(super) fn identity(&self) -> DmcResult<(u64, u64)> {
        file_identity(&self.file)
    }
}

fn regular_file_len(file: &File) -> DmcResult<u64> {
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(DmcError::sandbox_violation("Invalid metadata file"));
    }
    Ok(meta.len())
}

fn nofollow_options(for_dir: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        let _ = for_dir;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(NOFOLLOW | relative_io::FLAGS.0);
    }
    #[cfg(windows)]
    if for_dir {
        windows_open(&mut options);
    } else {
        windows_open_file_read(&mut options);
    }
    options
}

fn map_open_nofollow_error(err: io::Error) -> DmcError {
    #[cfg(unix)]
    let is_link_err = matches!(err.raw_os_error(), Some(62 | 40 | 31));
    #[cfg(windows)]
    let is_link_err = matches!(err.raw_os_error(), Some(1920 | 4390 | 4392 | 4393));
    if is_link_err {
        return DmcError::sandbox_violation("Refusing to open symbolic link");
    }
    err.into()
}

/// 打开普通文件并从实际句柄核验类型，拒绝链接与重解析点（Windows 使用 `share_mode(7)` 兼容在写日志）。
pub fn open_regular_nofollow(path: &Path) -> DmcResult<(File, u64)> {
    let file = nofollow_options(false)
        .open(path)
        .map_err(map_open_nofollow_error)?;
    let len = regular_file_len(&file)?;
    Ok((file, len))
}
