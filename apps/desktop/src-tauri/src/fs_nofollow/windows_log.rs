//! Append or create a regular log file relative to the held NT directory handle.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr::{null, null_mut};

#[repr(C)]
struct UnicodeString {
    len: u16,
    capacity: u16,
    data: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    size: u32,
    root: RawHandle,
    name: *mut UnicodeString,
    flags: u32,
    security: *mut c_void,
    qos: *mut c_void,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut RawHandle,
        access: u32,
        name: *const ObjectAttributes,
        status: *mut [usize; 2],
        alloc: *const i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_size: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

pub(super) fn open_log(parent: &File, name: &str) -> io::Result<File> {
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    let len = u16::try_from(wide.len() * 2).map_err(io::Error::other)?;
    let mut name = UnicodeString {
        len,
        capacity: len,
        data: wide.as_mut_ptr(),
    };
    let attrs = ObjectAttributes {
        size: size_of::<ObjectAttributes>() as u32,
        root: parent.as_raw_handle(),
        name: &mut name,
        flags: 0x40,
        security: null_mut(),
        qos: null_mut(),
    };
    let mut handle = null_mut();
    let mut status = [0usize; 2];
    // FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE. Open relative to
    // RootDirectory, with FILE_OPEN_IF and FILE_OPEN_REPARSE_POINT, never truncating.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            0x0010_0084,
            &attrs,
            &mut status,
            null(),
            0,
            7,
            3,
            0x0020_0060,
            null(),
            0,
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32,
        ));
    }
    // SAFETY: successful NtCreateFile transfers ownership of the new handle.
    let file = unsafe { File::from_raw_handle(handle) };
    let meta = file.metadata()?;
    if !meta.is_file() || super::is_symlink_or_reparse(&meta) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}
