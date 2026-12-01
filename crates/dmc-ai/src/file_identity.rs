//! Identify an open file across renames and same-length replacements.

use std::fs::File;

use dmc_core::DmcResult;

/// 获取打开句柄在卷上的唯一身份。
#[cfg(unix)]
pub(crate) fn identity(file: &File) -> DmcResult<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// 获取 Windows 卷序列号与文件索引，识别同名等长替换。
#[cfg(windows)]
pub(crate) fn identity(file: &File) -> DmcResult<(u64, u64)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct HandleInfo {
        attributes: u32,
        times: [[u32; 2]; 3],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut HandleInfo) -> i32;
    }
    let mut info = HandleInfo::default();
    // SAFETY: 句柄在调用期间存活，输出缓冲区的 C 布局对应 BY_HANDLE_FILE_INFORMATION。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((
        info.volume.into(),
        (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    ))
}
