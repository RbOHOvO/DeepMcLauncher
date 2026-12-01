//! Enumerate an owned Unix directory descriptor without another pathname lookup.

use std::ffi::{c_char, c_void, CStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::ptr::NonNull;

#[repr(C)]
struct Dirent {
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
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir$INODE64"
    )]
    #[cfg_attr(
        all(target_os = "linux", target_pointer_width = "32", target_env = "gnu"),
        link_name = "readdir64"
    )]
    fn readdir(dir: *mut c_void) -> *mut Dirent;
    fn closedir(dir: *mut c_void) -> i32;
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    fn errno() -> *mut i32;
}

struct Stream(NonNull<c_void>);

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: fdopendir produced this stream and transferred ownership to us.
        unsafe { closedir(self.0.as_ptr()) };
    }
}

pub(super) fn visit_names(file: File, mut visit: impl FnMut(&str)) -> io::Result<()> {
    // SAFETY: file is live and fdopendir takes ownership only on success.
    let ptr = NonNull::new(unsafe { fdopendir(file.as_raw_fd()) })
        .ok_or_else(io::Error::last_os_error)?;
    let _ = file.into_raw_fd();
    let stream = Stream(ptr);
    loop {
        // SAFETY: stream is live and exclusively owned. At EOF readdir leaves errno at zero.
        let entry = unsafe {
            *errno() = 0;
            readdir(stream.0.as_ptr())
        };
        if entry.is_null() {
            return match unsafe { *errno() } {
                0 => Ok(()),
                err => Err(io::Error::from_raw_os_error(err)),
            };
        }
        // SAFETY: the NUL-terminated name stays valid until the next readdir call.
        let name = unsafe { CStr::from_ptr((&raw const (*entry).name).cast()) };
        if let Ok(name) = name.to_str() {
            if !matches!(name, "." | "..") {
                visit(name);
            }
        }
    }
}
