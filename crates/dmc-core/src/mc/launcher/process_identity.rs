//! 启动、重对账与跨进程停止共用的内核进程身份核验。

use std::io;

/// 系统当前可核实的 PID 状态。
pub(crate) enum ProcessIdentity {
    /// 存活进程的 Unix 启动时间，保留内核提供的亚秒精度。
    Started(i64),
    /// 进程不存在或已成为僵尸。
    Gone,
    /// 当前权限或内核信息不足以核实。
    Unknown,
}

impl ProcessIdentity {
    /// 旧记录只有整秒时，不能区分同一秒内复用的 PID。
    pub(crate) fn ambiguous_start(current_ns: i64, recorded_ns: i64) -> bool {
        recorded_ns > 0
            && recorded_ns % 1_000_000_000 == 0
            && current_ns / 1_000_000_000 == recorded_ns / 1_000_000_000
    }

    /// 完整比较内核启动时间，不容许时间误差。
    pub(crate) fn matches_start(current_ns: i64, recorded_ns: i64) -> bool {
        recorded_ns > 0 && current_ns == recorded_ns
    }
}

/// 查询系统进程身份，区分进程消失和不可验证。
pub(crate) fn observe_process(pid: u32) -> ProcessIdentity {
    if pid == 0 || (cfg!(unix) && pid > i32::MAX as u32) {
        return ProcessIdentity::Unknown;
    }
    match platform::start_time(pid) {
        Ok(Some(start)) => ProcessIdentity::Started(start),
        Ok(None) => ProcessIdentity::Gone,
        Err(err) if err.kind() == io::ErrorKind::NotFound => ProcessIdentity::Gone,
        Err(_) => ProcessIdentity::Unknown,
    }
}

/// 轻量查询内核进程的创建时间（Unix 纳秒），供运行表关联 PID 与启动身份。
pub fn query_proc_start_time_ns(pid: u32) -> Option<i64> {
    match observe_process(pid) {
        ProcessIdentity::Started(ns) => Some(ns),
        ProcessIdentity::Gone | ProcessIdentity::Unknown => None,
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;
    use std::io;
    use std::mem::MaybeUninit;

    const PROC_PIDTBSDINFO: i32 = 3;
    const SZOMB: u32 = 5;

    #[repr(C)]
    struct ProcBsdInfo {
        flags: u32,
        status: u32,
        pid_fields: [u32; 10],
        comm: [u8; 16],
        name: [u8; 32],
        file_and_group_fields: [u32; 6],
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    unsafe extern "C" {
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, out: *mut c_void, size: i32) -> i32;
    }

    /// 从 Darwin BSD 进程信息读取微秒级创建时间。
    pub(super) fn start_time(pid: u32) -> io::Result<Option<i64>> {
        let mut info = MaybeUninit::<ProcBsdInfo>::uninit();
        let size = size_of::<ProcBsdInfo>() as i32;
        // 内核写入完整 BSD 进程信息后才读取输出结构。
        let read = unsafe {
            proc_pidinfo(
                pid as i32,
                PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if read != size {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(3) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        let info = unsafe { info.assume_init() };
        if info.status == SZOMB {
            return Ok(None);
        }
        let ns = info.pbi_start_tvsec * 1_000_000_000 + info.pbi_start_tvusec * 1_000;
        Ok(Some(ns as i64))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::io;
    use std::os::raw::c_long;

    unsafe extern "C" {
        fn sysconf(name: i32) -> c_long;
    }

    /// 从 procfs 起始时钟刻度计算创建时间，保留系统时钟刻度精度。
    pub(super) fn start_time(pid: u32) -> io::Result<Option<i64>> {
        let stat = fs::read(format!("/proc/{pid}/stat"))?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid Linux process stat");
        // 进程名称可能包含空白、右括号或非 UTF-8 字节，只解析最后一个括号后的字段。
        let end = stat
            .iter()
            .rposition(|&byte| byte == b')')
            .ok_or_else(invalid)?;
        let fields = std::str::from_utf8(&stat[end + 1..]).map_err(|_| invalid())?;
        let mut fields = fields.split_whitespace();
        if matches!(fields.next(), Some("Z" | "X" | "x")) {
            return Ok(None);
        }
        let ticks: i128 = fields
            .nth(18)
            .and_then(|n| n.parse().ok())
            .ok_or_else(invalid)?;
        // Linux _SC_CLK_TCK。内核返回每秒用户空间时钟刻度数。
        let hz = unsafe { sysconf(2) };
        if hz <= 0 {
            return Err(invalid());
        }
        let boot: i128 = fs::read_to_string("/proc/stat")?
            .lines()
            .find_map(|line| line.strip_prefix("btime ").and_then(|n| n.parse().ok()))
            .ok_or_else(invalid)?;
        let ns = boot * 1_000_000_000 + ticks * 1_000_000_000 / i128::from(hz);
        Ok(Some(i64::try_from(ns).map_err(|_| invalid())?))
    }
}

#[cfg(windows)]
/// 读取已绑定的 Windows 进程对象的创建时间。
pub(crate) use platform::handle_start_time;

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// 读取已打开 Windows 进程对象的创建时间，保留 100 纳秒刻度。
    pub(crate) fn handle_start_time(handle: HANDLE) -> io::Result<i64> {
        let mut times = [FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }; 4];
        let [creation, exit, kernel, user] = &mut times;
        // 所有输出均为独立、可写的 FILETIME。
        if unsafe { GetProcessTimes(handle, creation, exit, kernel, user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let ticks = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        Ok(((ticks - 116_444_736_000_000_000) * 100) as i64)
    }

    /// 打开只读进程对象并读取其创建时间。
    pub(super) fn start_time(pid: u32) -> io::Result<Option<i64>> {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(None),
            WAIT_TIMEOUT => handle_start_time(handle.as_raw_handle()).map(Some),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[cfg(test)]
#[path = "process_identity_tests.rs"]
mod tests;
