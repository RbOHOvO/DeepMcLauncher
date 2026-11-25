//! Unix 父目录描述符绑定的底层系统调用封装（`openat` / `mkdirat` / `renameat` / `unlinkat`）。
//!
//! 全部调用均限定单段文件名且携带 `O_NOFOLLOW | O_NONBLOCK`，既阻止通过软链跳出目录树，又防止被命名管道（FIFO）挂起。

use super::NOFOLLOW;
use std::{
    ffi::{c_char, c_int, CString},
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
};

unsafe extern "C" {
    fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn mkdirat(fd: c_int, path: *const c_char, mode: Mode) -> c_int;
    fn linkat(
        fd: c_int,
        from: *const c_char,
        newfd: c_int,
        to: *const c_char,
        flags: c_int,
    ) -> c_int;
    fn unlinkat(fd: c_int, path: *const c_char, flags: c_int) -> c_int;
    fn renameat(fd: c_int, from: *const c_char, newfd: c_int, to: *const c_char) -> c_int;
}

#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(target_os = "linux")]
type Mode = u32;
// O_CLOEXEC | O_NONBLOCK (avoid blocking on a substituted FIFO), and O_CREAT | O_EXCL | O_RDWR.
#[cfg(target_os = "macos")]
/// 该平台的安全打开标志和独占创建标志。
pub(super) const FLAGS: (i32, i32) = (0x01000004, 0xa02);
#[cfg(target_os = "linux")]
/// 该平台的安全打开标志和独占创建标志。
pub(super) const FLAGS: (i32, i32) = if cfg!(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6"
)) {
    (0x80080, 0x502)
} else if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
    (0x404000, 0xa02)
} else {
    (0x80800, 0xc2)
};

fn component(name: &str) -> io::Result<CString> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a single component",
        ));
    }
    Ok(CString::new(name)?)
}

/// 在父描述符内打开或独占创建单段名称。
pub(super) fn open(dir: &File, name: &str, create: bool) -> io::Result<File> {
    let name = component(name)?;
    let flags = FLAGS.0 | NOFOLLOW | if create { FLAGS.1 } else { 0 };
    // Valid live descriptor and nul-terminated single component; mode is promoted for varargs.
    let fd = unsafe { openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o600 as c_int) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // openat transfers ownership of a fresh descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

/// 在父描述符内创建私有目录。
pub(super) fn mkdir(dir: &File, name: &str) -> io::Result<()> {
    let name = component(name)?;
    check(unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) })
}

/// 在父描述符内独占发布名称。
pub(super) fn publish(dir: &File, from: &str, to: &str) -> io::Result<()> {
    let from = component(from)?;
    let to = component(to)?;
    unsafe extern "C" {
        #[cfg_attr(target_os = "linux", link_name = "renameat2")]
        #[cfg_attr(target_os = "macos", link_name = "renameatx_np")]
        fn exclusive_rename(
            fd: c_int,
            src: *const c_char,
            newfd: c_int,
            dst: *const c_char,
            flags: u32,
        ) -> c_int;
    }
    #[cfg(target_os = "macos")]
    let flag = 4; // RENAME_EXCL
    #[cfg(target_os = "linux")]
    let flag = 1; // RENAME_NOREPLACE
    check(unsafe {
        exclusive_rename(
            dir.as_raw_fd(),
            from.as_ptr(),
            dir.as_raw_fd(),
            to.as_ptr(),
            flag,
        )
    })
}

/// 使用已打开的父描述符独占建立硬链接，且不跟随源软链。
pub(super) fn link(dir: &File, from: &str, to: &str) -> io::Result<()> {
    let from = component(from)?;
    let to = component(to)?;
    check(unsafe {
        linkat(
            dir.as_raw_fd(),
            from.as_ptr(),
            dir.as_raw_fd(),
            to.as_ptr(),
            0,
        )
    })
}

/// 在同一父描述符内原子改名。
pub(super) fn rename(dir: &File, from: &str, to: &str) -> io::Result<()> {
    rename_to(dir, from, dir, to)
}

/// 按两个打开的父目录描述符原子改名。
pub(super) fn rename_to(dir: &File, from: &str, dest: &File, to: &str) -> io::Result<()> {
    let from = component(from)?;
    let to = component(to)?;
    check(unsafe {
        renameat(
            dir.as_raw_fd(),
            from.as_ptr(),
            dest.as_raw_fd(),
            to.as_ptr(),
        )
    })
}

/// 移除父描述符下的单段文件名。
pub(super) fn unlink(dir: &File, name: &str) -> io::Result<()> {
    unlink_with_flags(dir, name, 0)
}

/// 在已绑定父目录内删除文件或空子目录。
pub(super) fn unlink_with_flags(dir: &File, name: &str, flags: i32) -> io::Result<()> {
    let name = component(name)?;
    check(unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })
}

fn check(ret: c_int) -> io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
