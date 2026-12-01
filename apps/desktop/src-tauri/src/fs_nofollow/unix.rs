//! Bind Unix directory traversal to verified file descriptors using openat.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{validate_direct_root, validate_single_segment, BoundOpenErr};

#[cfg(target_os = "macos")]
const UNIX_NOFOLLOW_NONBLOCK: i32 = 0x0100 | 0x0004;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
const UNIX_NOFOLLOW_NONBLOCK: i32 = 0x8000 | 0x800;
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))
))]
const UNIX_NOFOLLOW_NONBLOCK: i32 = 0x20000 | 0x800;

#[cfg(target_os = "macos")]
const NOFOLLOW_CLOEXEC: i32 = 0x0100_0000 | UNIX_NOFOLLOW_NONBLOCK;
#[cfg(target_os = "linux")]
const NOFOLLOW_CLOEXEC: i32 = 0x80000 | UNIX_NOFOLLOW_NONBLOCK;

#[derive(Debug)]
pub(crate) struct BoundDirChain {
    pub(crate) dir_file: File,
    pub(crate) resolved_path: PathBuf,
}

pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub(super) fn open_nofollow(path: &Path, mut options: OpenOptions) -> io::Result<File> {
    options.custom_flags(UNIX_NOFOLLOW_NONBLOCK).open(path)
}

pub(crate) fn open_bound_dir_under_root(
    trusted_root: &Path,
    rel_segments: &[&str],
) -> Result<BoundDirChain, BoundOpenErr> {
    if rel_segments.is_empty() {
        validate_direct_root(trusted_root, "截图目录包含符号链接或不是普通目录。")?;
    }
    let (mut cur_dir, mut resolved_path) = open_trusted_root(trusted_root)?;
    for seg in rel_segments {
        let seg = validate_single_segment(seg).map_err(BoundOpenErr::Invalid)?;
        let c_seg = CString::new(seg).map_err(|_| BoundOpenErr::Invalid("目录路径段无效。"))?;
        let next_dir = open_child_at(&cur_dir, &c_seg).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                BoundOpenErr::NotFound
            } else {
                BoundOpenErr::Invalid("拒绝穿越符号链接或无法打开实例截图目录。")
            }
        })?;
        let next_meta = next_dir
            .metadata()
            .map_err(|_| BoundOpenErr::Invalid("无法核验实例子目录。"))?;
        if !next_meta.is_dir() || is_symlink_or_reparse(&next_meta) {
            return Err(BoundOpenErr::Invalid("实例截图路径包含非目录或符号链接。"));
        }
        resolved_path.push(seg);
        cur_dir = next_dir;
    }
    Ok(BoundDirChain {
        dir_file: cur_dir,
        resolved_path,
    })
}

pub(crate) fn open_bound_file_under_root(
    trusted_root: &Path,
    rel_segments: &[&str],
    name: &str,
) -> Result<(File, u64), String> {
    let chain =
        open_bound_dir_under_root(trusted_root, rel_segments).map_err(BoundOpenErr::into_string)?;
    let c_name = CString::new(name).map_err(|_| "截图文件名无效。".to_owned())?;
    let file = open_child_at(&chain.dir_file, &c_name).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            "截图文件不存在。"
        } else {
            "拒绝读取符号链接或无法打开截图文件。"
        }
    })?;
    let meta = file.metadata().map_err(|_| "无法读取截图文件属性。")?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) {
        return Err("拒绝读取符号链接或非普通文件。".into());
    }
    Ok((file, meta.len()))
}

fn open_trusted_root(trusted_root: &Path) -> Result<(File, PathBuf), BoundOpenErr> {
    let canon_root = fs::canonicalize(trusted_root).map_err(|_| BoundOpenErr::NotFound)?;
    let canon_meta = fs::symlink_metadata(&canon_root).map_err(|_| BoundOpenErr::NotFound)?;
    let cur_dir = OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW_CLOEXEC)
        .open(trusted_root)
        .map_err(|_| BoundOpenErr::Invalid("无法安全打开数据根目录。"))?;
    let cur_meta = cur_dir
        .metadata()
        .map_err(|_| BoundOpenErr::Invalid("无法核验数据根目录。"))?;
    if !cur_meta.is_dir()
        || is_symlink_or_reparse(&cur_meta)
        || (cur_meta.dev(), cur_meta.ino()) != (canon_meta.dev(), canon_meta.ino())
    {
        return Err(BoundOpenErr::Invalid("数据根目录身份校验失败。"));
    }
    Ok((cur_dir, canon_root))
}

fn open_child_at(parent: &File, name: &std::ffi::CStr) -> io::Result<File> {
    open_at(parent, name, NOFOLLOW_CLOEXEC)
}

fn open_at(parent: &File, name: &std::ffi::CStr, flags: i32) -> io::Result<File> {
    use std::ffi::{c_char, c_int};
    use std::os::fd::{AsRawFd, FromRawFd};

    unsafe extern "C" {
        fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    }
    // SAFETY: 调用方传入已绑定的父目录和 NUL 结尾的单段名称；禁止跟随链接。
    let fd = unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o600 as c_int) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功的 openat 返回新的独占描述符。
    Ok(unsafe { File::from_raw_fd(fd) })
}

impl BoundDirChain {
    pub(crate) fn verify_path(&self) -> io::Result<()> {
        let live = fs::symlink_metadata(&self.resolved_path)?;
        let held = self.dir_file.metadata()?;
        if !live.is_dir() || (live.dev(), live.ino()) != (held.dev(), held.ino()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    pub(crate) fn open_log(&self, name: &str) -> io::Result<File> {
        #[cfg(target_os = "macos")]
        const APPEND_CREATE: i32 = 1 | 0x0008 | 0x0200;
        #[cfg(target_os = "linux")]
        const APPEND_CREATE: i32 = 1 | 0x400 | 0x40;
        let file = open_at(
            &self.dir_file,
            &CString::new(name)?,
            NOFOLLOW_CLOEXEC | APPEND_CREATE,
        )?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }

    pub(crate) fn entry_metadata(&self, name: &str) -> io::Result<fs::Metadata> {
        // Metadata-only access avoids opening FIFOs and devices for I/O while enumerating.
        #[cfg(target_os = "macos")]
        const METADATA: i32 = 0x8000; // O_EVTONLY
        #[cfg(target_os = "linux")]
        const METADATA: i32 = 0x20_0000; // O_PATH
        open_at(
            &self.dir_file,
            &CString::new(name)?,
            METADATA | NOFOLLOW_CLOEXEC,
        )?
        .metadata()
    }

    pub(crate) fn unlink_file(&self, name: &str) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn unlinkat(fd: i32, name: *const std::ffi::c_char, flags: i32) -> i32;
        }
        let name = CString::new(name)?;
        // SAFETY: the name comes from this directory's enumerator and contains no separator.
        if unsafe { unlinkat(self.dir_file.as_raw_fd(), name.as_ptr(), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn visit_names(&self, visit: impl FnMut(&str)) -> io::Result<()> {
        // Independent directory offsets allow multiple enumerators on the same bound handle.
        let stream = open_child_at(&self.dir_file, c".")?;
        super::unix_stream::visit_names(stream, visit)
    }
}
