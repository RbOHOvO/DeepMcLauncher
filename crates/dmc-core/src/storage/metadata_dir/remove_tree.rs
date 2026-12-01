//! 枚举已绑定目录句柄并删除真实子项，防止恢复清理跟随软链或重解析点。

use std::io;

use super::{is_link, MetadataDir};
use crate::{DmcError, DmcResult, ErrorCode};

/// 读取已打开文件的设备与 inode，或 Windows 卷序列号与文件索引。
pub(in crate::storage) fn file_identity(file: &std::fs::File) -> DmcResult<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
        let mut info = MaybeUninit::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        Ok((
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

/// 绑定目录内单段条目的安全探测结果。
pub(in crate::storage) enum BoundEntry {
    /// 目标不存在。
    Missing,
    /// 目标为软链、重解析点或非常规条目，扫描时应跳过。
    Skipped,
    /// 目标为真实普通文件。
    File,
    /// 目标为真实子目录（附已打开句柄，避免再次按路径打开）。
    Dir(MetadataDir),
}

/// 绑定目录枚举子项时的详细句柄分类（同时返回已打开的普通文件句柄与长度）。
pub(in crate::storage) enum RawBoundChild {
    Missing,
    SkippedLink,
    Special,
    File(std::fs::File, u64),
    Dir(MetadataDir),
}

#[cfg(unix)]
fn is_symlink_open_error(err: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    const ELOOP: i32 = 62;
    #[cfg(target_os = "linux")]
    const ELOOP: i32 = 40;
    err.raw_os_error() == Some(ELOOP)
}

impl MetadataDir {
    /// 通过已绑定目录句柄探测单个子项，不跟随链接；命中真实子目录时直接返回已打开句柄。
    pub(in crate::storage) fn open_entry(&self, name: &str) -> DmcResult<BoundEntry> {
        #[cfg(unix)]
        let file = match super::relative_io::open(&self.file, name, false) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BoundEntry::Missing),
            Err(err) if is_symlink_open_error(&err) => return Ok(BoundEntry::Skipped),
            Err(err) => return Err(err.into()),
        };
        #[cfg(windows)]
        let file = match super::windows_open_file_read(std::fs::OpenOptions::new().read(true))
            .open(self.path.join(name))
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BoundEntry::Missing),
            Err(err) => return Err(err.into()),
        };
        let meta = file.metadata()?;
        if is_link(&meta) {
            return Ok(BoundEntry::Skipped);
        }
        if meta.is_dir() {
            #[cfg(unix)]
            return Ok(BoundEntry::Dir(MetadataDir { file }));
            #[cfg(windows)]
            {
                drop(file);
                return Ok(BoundEntry::Dir(self.child(name)?));
            }
        }
        if meta.is_file() {
            return Ok(BoundEntry::File);
        }
        Ok(BoundEntry::Skipped)
    }

    /// 通过绑定句柄单次打开子项并返回目录句柄或普通文件句柄（Windows 对文件使用 `share_mode(7)`）。
    pub(in crate::storage) fn open_child_raw(&self, name: &str) -> DmcResult<RawBoundChild> {
        #[cfg(unix)]
        let file = match super::relative_io::open(&self.file, name, false) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(RawBoundChild::Missing),
            Err(err) if is_symlink_open_error(&err) => return Ok(RawBoundChild::SkippedLink),
            Err(err) => return Err(err.into()),
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .read(true)
                .share_mode(7)
                .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                .open(self.path.join(name))
            {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Ok(RawBoundChild::Missing)
                }
                Err(err) => return Err(err.into()),
            }
        };
        let meta = file.metadata()?;
        if is_link(&meta) {
            return Ok(RawBoundChild::SkippedLink);
        }
        if meta.is_dir() {
            #[cfg(unix)]
            return Ok(RawBoundChild::Dir(MetadataDir { file }));
            #[cfg(windows)]
            {
                drop(file);
                return Ok(RawBoundChild::Dir(self.child(name)?));
            }
        }
        if meta.is_file() {
            return Ok(RawBoundChild::File(file, meta.len()));
        }
        Ok(RawBoundChild::Special)
    }

    /// 按父目录句柄递归清理子树；缺失视为已经清理，拒绝链接和特殊文件。
    pub(in crate::storage) fn remove_dir_tree_bound(&self, name: &str) -> DmcResult<()> {
        self.remove_child_tree(name, None)
    }

    fn remove_child_tree(&self, name: &str, expected: Option<(u64, u64)>) -> DmcResult<()> {
        let child = match self.child(name) {
            Err(err) if err.code == ErrorCode::NotFound => return Ok(()),
            other => other?,
        };
        let identity = child.identity()?;
        if expected.is_some_and(|expected| expected != identity) {
            return Err(DmcError::conflict(
                "Save restore cleanup directory was replaced",
            ));
        }
        child.remove_contents(None)?;
        drop(child);
        self.remove_checked(name, true, identity)?;
        self.sync()
    }

    pub(in crate::storage) fn remove_marked_child(
        &self,
        name: &str,
        child: Self,
        marker: &str,
    ) -> DmcResult<()> {
        let identity = child.identity()?;
        child.remove_contents(Some(marker))?;
        child.unlink(marker)?;
        drop(child);
        self.remove_checked(name, true, identity)?;
        self.sync()
    }

    fn remove_contents(&self, preserve: Option<&str>) -> DmcResult<()> {
        for name in self.names()? {
            if Some(name.as_str()) == preserve {
                continue;
            }
            #[cfg(unix)]
            let file = super::relative_io::open(&self.file, &name, false)?;
            #[cfg(windows)]
            let file = super::windows_open(std::fs::OpenOptions::new().read(true))
                .open(self.path.join(&name))?;
            let meta = file.metadata()?;
            if is_link(&meta) {
                return Err(DmcError::sandbox_violation(
                    "Link in save restore cleanup tree",
                ));
            }
            let identity = file_identity(&file)?;
            drop(file);
            if meta.is_dir() {
                self.remove_child_tree(&name, Some(identity))?;
            } else if meta.is_file() {
                self.remove_checked(&name, false, identity)?;
            } else {
                return Err(DmcError::sandbox_violation(
                    "Special file in save restore cleanup tree",
                ));
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(in crate::storage) fn remove_checked(
        &self,
        name: &str,
        directory: bool,
        identity: (u64, u64),
    ) -> DmcResult<()> {
        #[cfg(target_os = "macos")]
        const AT_REMOVEDIR: i32 = 0x80;
        #[cfg(target_os = "linux")]
        const AT_REMOVEDIR: i32 = 0x200;
        let current = super::relative_io::open(&self.file, name, false)?;
        if file_identity(&current)? != identity {
            return Err(DmcError::conflict(
                "Save restore cleanup entry was replaced",
            ));
        }
        super::relative_io::unlink_with_flags(
            &self.file,
            name,
            if directory { AT_REMOVEDIR } else { 0 },
        )?;
        Ok(())
    }

    #[cfg(windows)]
    pub(in crate::storage) fn remove_checked(
        &self,
        name: &str,
        directory: bool,
        identity: (u64, u64),
    ) -> DmcResult<()> {
        use std::fs::OpenOptions;
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
        };
        const DELETE: u32 = 0x0001_0000;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let file = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(7)
            .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(self.path.join(name))?;
        let meta = file.metadata()?;
        if is_link(&meta) || meta.is_dir() != directory || file_identity(&file)? != identity {
            return Err(DmcError::conflict(
                "Save restore cleanup entry was replaced",
            ));
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // 直接给已核验的句柄设置删除标志。
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }

    pub(in crate::storage) fn names(&self) -> DmcResult<Vec<String>> {
        self.names_limited(usize::MAX)
    }

    #[cfg(windows)]
    pub(in crate::storage) fn names_limited(&self, limit: usize) -> DmcResult<Vec<String>> {
        std::fs::read_dir(&self.path)?
            .take(limit)
            .map(|entry| {
                entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| DmcError::sandbox_violation("Invalid save restore entry name"))
            })
            .collect()
    }

    #[cfg(unix)]
    pub(in crate::storage) fn names_limited(&self, limit: usize) -> DmcResult<Vec<String>> {
        use std::ffi::{c_char, c_void, CStr};
        use std::os::fd::{AsRawFd, IntoRawFd};
        use std::ptr::NonNull;

        #[repr(C)]
        struct DirEntry {
            ino: u64,
            offset: i64,
            record_length: u16,
            #[cfg(target_os = "macos")]
            name_length: u16,
            kind: u8,
            name: [c_char; 0],
        }

        unsafe extern "C" {
            fn fdopendir(fd: i32) -> *mut c_void;
            fn rewinddir(dir: *mut c_void);
            #[cfg_attr(
                all(target_os = "macos", target_arch = "x86_64"),
                link_name = "readdir$INODE64"
            )]
            #[cfg_attr(
                all(target_os = "linux", target_pointer_width = "32", target_env = "gnu"),
                link_name = "readdir64"
            )]
            fn readdir(dir: *mut c_void) -> *mut DirEntry;
            fn closedir(dir: *mut c_void) -> i32;
            #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
            #[cfg_attr(target_os = "macos", link_name = "__error")]
            fn errno() -> *mut i32;
        }

        struct DirectoryStream(NonNull<c_void>);
        impl Drop for DirectoryStream {
            fn drop(&mut self) {
                // 流拥有 fdopendir 接管的文件描述符。
                unsafe { closedir(self.0.as_ptr()) };
            }
        }

        let file = self.file.try_clone()?;
        let ptr = NonNull::new(unsafe { fdopendir(file.as_raw_fd()) })
            .ok_or_else(io::Error::last_os_error)?;
        let _ = file.into_raw_fd();
        let stream = DirectoryStream(ptr);
        // 复位目录流偏移，保证对同一绑定目录句柄重复枚举时始终从首项开始。
        unsafe { rewinddir(stream.0.as_ptr()) };
        let mut names = Vec::new();
        while names.len() < limit {
            // 只有 readdir 返回空才读取 errno，以区分遍历结束和读取失败。
            let entry = unsafe {
                *errno() = 0;
                readdir(stream.0.as_ptr())
            };
            if entry.is_null() {
                return match unsafe { *errno() } {
                    0 => Ok(names),
                    err => Err(io::Error::from_raw_os_error(err).into()),
                };
            }
            // readdir 保证在名称后带 NUL，且在下一次读取前保持缓冲区有效。
            let name = unsafe { CStr::from_ptr((&raw const (*entry).name).cast()) };
            let name = name
                .to_str()
                .map_err(|_| DmcError::sandbox_violation("Invalid save restore entry name"))?;
            if !matches!(name, "." | "..") {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }
}
