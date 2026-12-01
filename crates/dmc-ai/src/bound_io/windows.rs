//! Open and publish children relative to live NT directory handles, rejecting reparse points.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::mem::size_of;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;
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
    fn NtSetInformationFile(
        file: RawHandle,
        status: *mut [usize; 2],
        info: *mut c_void,
        length: u32,
        class: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0220_0000)
        .open(path)?; // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
    verify(file, true)
}

fn verify(file: File, directory: bool) -> io::Result<File> {
    let meta = file.metadata()?;
    if meta.file_attributes() & 0x400 != 0
        || (directory && !meta.is_dir())
        || (!directory && !meta.is_file())
    {
        return Err(io::Error::other("unexpected file type or reparse point"));
    }
    Ok(file)
}

pub(super) fn child(parent: &File, name: &str, directory: bool, create: bool) -> io::Result<File> {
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
    let disposition = match (create, directory) {
        (false, _) => 1,    // FILE_OPEN
        (true, false) => 2, // FILE_CREATE
        (true, true) => 3,  // FILE_OPEN_IF
    };
    let access = if create && !directory {
        0x4011_0080
    } else {
        0x8010_0000
    };
    // FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | DIRECTORY/NON_DIRECTORY
    let options = 0x0020_0020 | if directory { 1 } else { 0x40 };
    // SAFETY: all NT structures and the borrowed root stay live for this synchronous call.
    let share = if directory || create { 1 } else { 7 };
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut status,
            null(),
            0,
            share,
            disposition,
            options,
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
    verify(unsafe { File::from_raw_handle(handle) }, directory)
}

/// Publish the staged file by handle, with a relative destination under the same bound parent.
pub(super) fn publish_new(parent: &File, temp: &str, name: &str, bytes: &[u8]) -> io::Result<bool> {
    #[repr(C)]
    struct Rename {
        replace: u8,
        root: RawHandle,
        length: u32,
        name: [u16; 128],
    }
    let units: Vec<_> = name.encode_utf16().collect();
    let mut info = Rename {
        replace: 0,
        root: parent.as_raw_handle(),
        length: 0,
        name: [0; 128],
    };
    let dst = info
        .name
        .get_mut(..units.len())
        .ok_or_else(|| io::Error::other("attachment name too long"))?;
    dst.copy_from_slice(&units);
    info.length = (units.len() * 2) as u32;
    let mut file = child(parent, temp, false, true)?;
    let mut status = [0usize; 2];
    let publish = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        // SAFETY: FileRenameInformation (10) accepts this live, aligned variable-length record.
        let code = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut status,
                (&raw mut info).cast(),
                size_of::<Rename>() as u32,
                10,
            )
        };
        if code >= 0 {
            return Ok(true);
        }
        let err = io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(code) } as i32);
        if err.kind() == io::ErrorKind::AlreadyExists {
            Ok(false)
        } else {
            Err(err)
        }
    })();
    if !matches!(publish, Ok(true)) {
        let mut delete = 1u8;
        // SAFETY: FileDispositionInformation (13) consumes a single BOOLEAN; file has DELETE access.
        let code = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut status,
                (&raw mut delete).cast(),
                1,
                13,
            )
        };
        if code < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(code) } as i32,
            ));
        }
    }
    publish
}
