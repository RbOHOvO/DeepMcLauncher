//! Windows 本机 API 端点文件的当前登录用户受保护 DACL 创建与读取强校验（INV-03）。

use std::ffi::{c_void, CStr};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::Path;
use std::ptr::{addr_of, null_mut};

use windows_sys::Win32::Foundation::{LocalFree, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation, TokenUser,
    ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSID,
    SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_USER,
};

use super::{insecure_endpoint, DmcResult};

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        attributes: *const SECURITY_ATTRIBUTES,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
}

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: wrapped pointers come from Win32 APIs documented to free via LocalFree.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn query_user() -> io::Result<Vec<usize>> {
    let token = -4isize as HANDLE; // GetCurrentProcessToken pseudo handle.
    let mut len = 0;
    // SAFETY: queries token size first, then fills word-aligned buffer for TOKEN_USER.
    unsafe {
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut info = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(token, TokenUser, info.as_mut_ptr().cast(), len, &mut len) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }
}

fn user_sid(info: &[usize]) -> PSID {
    // SAFETY: query_user populated the aligned TOKEN_USER buffer.
    unsafe { (*info.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

/// 创建仅授予当前登录用户独占访问权限的受保护端点临时文件。
pub(super) fn create(path: &Path) -> DmcResult<File> {
    let user = query_user()?;
    let file = unsafe {
        let mut sid_ptr = null_mut();
        if ConvertSidToStringSidA(user_sid(&user), &mut sid_ptr) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let _sid = LocalAllocation(sid_ptr.cast());
        let sid = CStr::from_ptr(sid_ptr.cast())
            .to_str()
            .map_err(io::Error::other)?;
        let sddl: Vec<_> = format!("O:{sid}D:P(A;;FA;;;{sid})")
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
            return Err(io::Error::last_os_error().into());
        }
        let descriptor = LocalAllocation(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // GENERIC_READ | GENERIC_WRITE (0xc000_0000), CREATE_NEW (1), OPEN_REPARSE_POINT (0x0020_0000).
        let handle = CreateFileW(
            name.as_ptr(),
            0xc000_0000,
            7,
            &attributes,
            1,
            0x0020_0000,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        File::from_raw_handle(handle)
    };
    validate(&file)?;
    Ok(file)
}

/// 在已打开的文件句柄上核验 Owner SID、Protected DACL 及唯一 ACE 均精确归属当前用户。
pub(super) fn validate(file: &File) -> DmcResult<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || crate::storage::paths::is_link(&meta) {
        return Err(insecure_endpoint());
    }
    let user = query_user()?;
    let expected_sid = user_sid(&user);
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // SAFETY: GetSecurityInfo returns one LocalFree-backed descriptor owning owner and acl.
    unsafe {
        let status = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(insecure_endpoint());
        }
        let _storage = LocalAllocation(descriptor);
        let (mut control, mut revision) = (0, 0);
        if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
            || control & SE_DACL_PROTECTED == 0
            || owner.is_null()
            || EqualSid(owner, expected_sid) == 0
            || acl.is_null()
            || (*acl).AceCount != 1
        {
            return Err(insecure_endpoint());
        }
        let mut ace = null_mut();
        if GetAce(acl, 0, &mut ace) == 0 {
            return Err(insecure_endpoint());
        }
        let header = &*ace.cast::<ACE_HEADER>();
        let ace_sid = addr_of!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart)
            .cast_mut()
            .cast();
        if header.AceType != 0 || header.AceFlags != 0 || EqualSid(ace_sid, expected_sid) == 0 {
            return Err(insecure_endpoint());
        }
    }
    Ok(())
}
