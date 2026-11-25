//! Linux 通过同一个 pidfd 核实并停止进程，等待原内核对象退出。

use std::ffi::{c_int, c_long, c_short, c_ulong, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::{DmcError, DmcResult};

const PIDFD_OPEN: c_long = 434;
const PIDFD_SEND_SIGNAL: c_long = 424;
const ENOSYS: i32 = 38;
const ESRCH: i32 = 3;
const POLLIN: c_short = 0x0001;
const POLLHUP: c_short = 0x0010;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout_ms: c_int) -> c_int;
}

/// 在读取 PID 启动时间前绑定进程；不支持 pidfd 的内核返回空值。
pub(super) fn stop_with_pidfd(pid: u32, start: i64, grace: Duration) -> DmcResult<Option<bool>> {
    // 此调用返回新的进程描述符，标志参数为零。
    let fd = unsafe { syscall(PIDFD_OPEN, pid as c_int, 0_i32) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(ENOSYS) => Ok(None),
            Some(ESRCH) => Ok(Some(false)),
            _ => Err(error.into()),
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as c_int) };
    if !super::is_current(pid, start)? || !signal(&fd, 15)? {
        return Ok(Some(false));
    }
    if !wait(&fd, grace)? {
        signal(&fd, 9)?;
        if !wait(&fd, Duration::from_secs(3))? {
            return Err(DmcError::internal(
                "Timed out waiting for detached process to exit",
            ));
        }
    }
    Ok(Some(true))
}

fn signal(fd: &OwnedFd, signal: c_int) -> io::Result<bool> {
    // 内核通过描述符找到目标，空指针要求生成默认信号信息。
    if unsafe {
        syscall(
            PIDFD_SEND_SIGNAL,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<c_void>(),
            0_i32,
        )
    } == 0
    {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ESRCH) {
        return Ok(false);
    }
    Err(error)
}

fn wait(fd: &OwnedFd, duration: Duration) -> io::Result<bool> {
    let begin = Instant::now();
    let mut entry = PollFd {
        fd: fd.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };
    loop {
        let remaining = duration.saturating_sub(begin.elapsed());
        let millis = remaining
            .as_nanos()
            .div_ceil(1_000_000)
            .min(i32::MAX as u128) as i32;
        // 已退出或已回收的进程会通过这个描述符报告事件。
        match unsafe { poll(&raw mut entry, 1, millis) } {
            0 if millis < i32::MAX => return Ok(false),
            0 => continue,
            1 if entry.revents & (POLLIN | POLLHUP) != 0 => return Ok(true),
            1 => return Err(io::Error::other("Unexpected pidfd poll event")),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}
