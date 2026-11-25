//! Windows 免弹窗当前用户 DPAPI 主密钥封装与受保护唯一当前用户 DACL 强校验。
//!
//! - 在 `CREATE_NEW` 创建文件瞬间即注入 `O:<SID>D:P(A;;FA;;;<SID>)` 受保护安全描述符（阻断父目录继承，写入第 1 字节前即私密）；
//! - 每次读取均在同一文件句柄上核验 Owner、Protected DACL 与唯一 ACE；主密钥经 `CryptProtectData`（`CRYPTPROTECT_UI_FORBIDDEN`，不设 `LOCAL_MACHINE`）绑定当前登录用户。
use std::ffi::{c_void, CStr};
use std::fs::{self, File};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::{addr_of, null, null_mut};

use windows_sys::Win32::Foundation::{LocalFree, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::Security::{
    EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation, TokenUser,
    ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSID,
    SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_USER,
};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{DmcError, DmcResult};

// These kernel32 bindings normally require Win32_Storage_FileSystem. Everything else uses the
// workspace's windows-sys security bindings. GetCurrentProcessToken is a WinSDK pseudo handle.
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
const PROCESS_TOKEN: HANDLE = -4isize as HANDLE;
const GENERIC_READ_WRITE: u32 = 0xc000_0000;
const SHARE_READ_WRITE_DELETE: u32 = 7;
const CREATE_NEW: u32 = 1;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: each allocation is returned by a Win32 function that requires LocalFree.
        unsafe {
            LocalFree(self.0);
        }
    }
}

struct CurrentUser(Vec<usize>);

impl CurrentUser {
    fn query() -> io::Result<Self> {
        let mut len = 0;
        // SAFETY: the first call queries length; the second uses word-aligned storage with at
        // least len bytes and keeps it alive for the lifetime of the TOKEN_USER and its SID.
        unsafe {
            GetTokenInformation(PROCESS_TOKEN, TokenUser, null_mut(), 0, &mut len);
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
            if GetTokenInformation(
                PROCESS_TOKEN,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(buffer))
        }
    }

    fn sid(&self) -> PSID {
        // SAFETY: query populated the aligned buffer and the SID points inside this allocation.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn descriptor(&self) -> io::Result<LocalAllocation> {
        let mut sid = null_mut();
        // SAFETY: API results are checked before accessing their allocations. Win32 returns a
        // null-terminated ASCII SID and an independently allocated self-relative descriptor.
        unsafe {
            if ConvertSidToStringSidA(self.sid(), &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _sid_storage = LocalAllocation(sid.cast());
            let sid = CStr::from_ptr(sid.cast())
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
                return Err(io::Error::last_os_error());
            }
            Ok(LocalAllocation(descriptor))
        }
    }
}

pub(super) fn prepare_app_dir(path: &Path) -> DmcResult<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return Err(DmcError::credentials_insecure(
            "Invalid credential directory",
        ));
    }
    Ok(())
}

pub(super) fn create_private(path: &Path) -> io::Result<File> {
    let user = CurrentUser::query()?;
    let descriptor = user.descriptor()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: buffers and descriptor remain valid throughout CreateFileW. Ownership of a
    // successful file handle is transferred exactly once to File.
    let file = unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_READ_WRITE,
            SHARE_READ_WRITE_DELETE,
            &attributes,
            CREATE_NEW,
            OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(handle)
    };
    validate(&file, &user)?;
    Ok(file)
}

pub(super) fn open_private(path: &Path) -> DmcResult<File> {
    let file = File::options()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
        .map_err(super::private_io_error)?;
    validate(&file, &CurrentUser::query()?).map_err(super::private_io_error)?;
    Ok(file)
}

fn validate(file: &File, user: &CurrentUser) -> io::Result<()> {
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Expected a protected current-user-only credential DACL",
        )
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: on success GetSecurityInfo returns one owned allocation. The owner, ACL and ACE
    // pointers are borrowed from that allocation, which is held until validation finishes.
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
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _storage = LocalAllocation(descriptor);
        let mut control = 0;
        let mut revision = 0;
        if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
            || control & SE_DACL_PROTECTED == 0
            || owner.is_null()
            || EqualSid(owner, user.sid()) == 0
            || acl.is_null()
            || (*acl).AceCount != 1
        {
            return Err(denied());
        }
        let mut ace = null_mut();
        if GetAce(acl, 0, &mut ace) == 0 {
            return Err(denied());
        }
        let header = &*ace.cast::<ACE_HEADER>();
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE || header.AceFlags != 0 {
            return Err(denied());
        }
        let sid = addr_of!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart)
            .cast_mut()
            .cast();
        if EqualSid(sid, user.sid()) == 0 {
            return Err(denied());
        }
    }
    Ok(())
}

pub(super) fn protect_key(key: &[u8]) -> DmcResult<Zeroizing<Vec<u8>>> {
    dpapi(key, true)
}
pub(super) fn unprotect_key(blob: &[u8]) -> DmcResult<Zeroizing<Vec<u8>>> {
    dpapi(blob, false)
}

pub(super) fn replace_file_write_through(from: &Path, to: &Path) -> io::Result<()> {
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }

    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dst) = (wide(from), wide(to));
    if unsafe {
        MoveFileExW(
            src.as_ptr(),
            dst.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn dpapi(bytes: &[u8], protect: bool) -> DmcResult<Zeroizing<Vec<u8>>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| super::invalid_payload())?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: the C API borrows the input, allocates the output, and documents LocalFree as
    // its release function. The UI is forbidden and protection is bound to the current user.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(DmcError::auth_failed(
                "Windows could not protect or recover the credential key for this user",
            ));
        }
        let _allocation = LocalAllocation(output.pbData.cast());
        if output.pbData.is_null() || output.cbData == 0 {
            return Err(super::invalid_payload());
        }
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = Zeroizing::new(buffer.to_vec());
        buffer.zeroize();
        Ok(result)
    }
}
