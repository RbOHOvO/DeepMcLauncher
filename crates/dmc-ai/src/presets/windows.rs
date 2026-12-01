//! Create the staging file with a protected DACL containing only the current token's user SID.

use std::ffi::{c_char, c_void, CStr};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;

type Handle = *mut c_void;

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: Handle,
    inherit_handle: i32,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetTokenInformation(
        token: Handle,
        class: i32,
        data: Handle,
        size: u32,
        used: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidA(sid: Handle, string: *mut *mut c_char) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        version: u32,
        descriptor: *mut Handle,
        size: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        attributes: *const SecurityAttributes,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn LocalFree(data: Handle) -> Handle;
}

struct LocalAllocation(Handle);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: both conversion APIs allocate their output with LocalAlloc.
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(super) fn create_private(path: &Path) -> io::Result<File> {
    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid preset staging path",
        ));
    };
    let path = parent.canonicalize()?.join(leaf);
    let descriptor = current_user_descriptor()?;
    // SAFETY: descriptor, attributes and the terminated path outlive CreateFileW.
    // The caller receives sole ownership of a successful handle through File.
    unsafe {
        let attributes = SecurityAttributes {
            length: size_of::<SecurityAttributes>() as u32,
            descriptor: descriptor.0,
            inherit_handle: 0,
        };
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // GENERIC_WRITE, no sharing, CREATE_NEW, FILE_FLAG_OPEN_REPARSE_POINT.
        let handle = CreateFileW(
            name.as_ptr(),
            0x4000_0000,
            0,
            &attributes,
            1,
            0x0020_0000,
            null_mut(),
        );
        if handle == -1isize as Handle {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

fn current_user_descriptor() -> io::Result<LocalAllocation> {
    let token = -4isize as Handle; // GetCurrentProcessToken pseudo-handle.
    let mut size = 0;
    // SAFETY: first query obtains a size for TOKEN_USER, then the same call fills
    // a word-aligned buffer. Its first member is SID_AND_ATTRIBUTES.Sid.
    let user = unsafe {
        GetTokenInformation(token, 1, null_mut(), 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut user = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(token, 1, user.as_mut_ptr().cast(), size, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        user
    };
    // SAFETY: user owns the TOKEN_USER data through SID conversion. The returned descriptor
    // has its own LocalAlloc allocation and outlives both the SID and SDDL buffers.
    unsafe {
        let mut sid = null_mut();
        if ConvertSidToStringSidA(user[0] as Handle, &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid = LocalAllocation(sid.cast());
        let sid = CStr::from_ptr(sid).to_str().map_err(io::Error::other)?;
        let sddl: Vec<u16> = format!("O:{sid}D:P(A;;FA;;;{sid})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(LocalAllocation(descriptor))
    }
}

/// NTFS change time also advances when an editor restores the last-write timestamp.
pub(super) fn change_time(file: &File) -> Option<i64> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        creation: i64,
        access: i64,
        write: i64,
        change: i64,
        attributes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(file: Handle, class: i32, data: Handle, size: u32) -> i32;
    }
    let mut info = BasicInfo::default();
    // SAFETY: FileBasicInfo (class 0) writes a FILE_BASIC_INFO into the live buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            0,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
        )
    };
    (ok != 0 && info.change != 0).then_some(info.change)
}
