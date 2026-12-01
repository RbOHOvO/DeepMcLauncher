//! Open and publish single-component descendants using live Unix directory descriptors.

use std::ffi::{c_char, c_int, CString};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[cfg(target_os = "macos")]
const SAFE: i32 = 0x0100_0000 | 0x0100 | 0x0004; // CLOEXEC | NOFOLLOW | NONBLOCK
#[cfg(target_os = "linux")]
const SAFE: i32 = 0x80000
    | 0x800
    | if cfg!(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )) {
        0x8000
    } else {
        0x20000
    };
#[cfg(target_os = "macos")]
const EXCLUSIVE_WRITE: i32 = 1 | 0x0200 | 0x0800; // WRONLY | CREAT | EXCL
#[cfg(target_os = "linux")]
const EXCLUSIVE_WRITE: i32 = 1 | 0x40 | 0x80;

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(SAFE)
        .open(path)?;
    verify(file, true)
}

fn verify(file: File, directory: bool) -> io::Result<File> {
    let meta = file.metadata()?;
    if (directory && meta.is_dir()) || (!directory && meta.is_file()) {
        Ok(file)
    } else {
        Err(io::Error::other("unexpected file type"))
    }
}

pub(super) fn child(parent: &File, name: &str, directory: bool, create: bool) -> io::Result<File> {
    let name = CString::new(name)?;
    unsafe extern "C" {
        fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        #[cfg(target_os = "macos")]
        fn mkdirat(fd: c_int, path: *const c_char, mode: u16) -> c_int;
        #[cfg(target_os = "linux")]
        fn mkdirat(fd: c_int, path: *const c_char, mode: u32) -> c_int;
    }
    let fd = parent.as_raw_fd();
    // SAFETY: name is a live NUL-terminated single component, fd is borrowed for this call.
    if directory && create && unsafe { mkdirat(fd, name.as_ptr(), 0o700) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    let flags = SAFE
        | if create && !directory {
            EXCLUSIVE_WRITE
        } else {
            0
        };
    // SAFETY: openat does not follow links and returns a fresh descriptor on success.
    let child = unsafe { openat(fd, name.as_ptr(), flags, 0o600 as c_int) };
    if child < 0 {
        return Err(io::Error::last_os_error());
    }
    verify(unsafe { File::from_raw_fd(child) }, directory)
}

/// Publish a complete synced inode without replacing an existing owner or attachment.
pub(super) fn publish_new(parent: &File, temp: &str, name: &str, bytes: &[u8]) -> io::Result<bool> {
    unsafe extern "C" {
        #[cfg(target_os = "macos")]
        fn renameatx_np(
            old_dir: c_int,
            old: *const c_char,
            new_dir: c_int,
            new: *const c_char,
            flags: u32,
        ) -> c_int;
        #[cfg(target_os = "linux")]
        fn renameat2(
            old_dir: c_int,
            old: *const c_char,
            new_dir: c_int,
            new: *const c_char,
            flags: u32,
        ) -> c_int;
        fn unlinkat(dir: c_int, name: *const c_char, flags: c_int) -> c_int;
    }
    let dst = CString::new(name)?;
    let src = CString::new(temp)?;
    let mut staged = child(parent, temp, false, true)?;
    let fd = parent.as_raw_fd();
    let publish = (|| {
        staged.write_all(bytes)?;
        staged.sync_all()?;
        // SAFETY: both names are valid single components under the live parent.
        #[cfg(target_os = "macos")]
        let result = unsafe { renameatx_np(fd, src.as_ptr(), fd, dst.as_ptr(), 4) }; // RENAME_EXCL
        #[cfg(target_os = "linux")]
        let result = unsafe { renameat2(fd, src.as_ptr(), fd, dst.as_ptr(), 1) }; // RENAME_NOREPLACE
        if result == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::AlreadyExists {
            Ok(false)
        } else {
            Err(err)
        }
    })();
    // SAFETY: release only the staging name in the same bound directory.
    if !matches!(publish, Ok(true)) && unsafe { unlinkat(fd, src.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    publish
}
