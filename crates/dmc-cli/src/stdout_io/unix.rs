//! Poll and write Unix stdout in cancellable chunks without changing inherited fd flags.

use dmc_core::{DmcError, DmcResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{ffi::c_void, io, os::fd::AsRawFd};
use tokio_util::sync::CancellationToken;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[cfg(target_vendor = "apple")]
type Nfds = u32;
#[cfg(not(target_vendor = "apple"))]
type Nfds = std::ffi::c_ulong;
const POLLOUT: i16 = 0x0004;
const POLLERR: i16 = 0x0008;
const POLLHUP: i16 = 0x0010;

unsafe extern "C" {
    fn poll(fds: *mut PollFd, nfds: Nfds, timeout: i32) -> i32;
    fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
}

fn poll_writable(fd: i32) -> io::Result<bool> {
    let mut pfd = PollFd {
        fd,
        events: POLLOUT,
        revents: 0,
    };
    // SAFETY: poll receives one initialized descriptor for the duration of this call.
    let ready = unsafe { poll(&mut pfd, 1, 40) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        };
    }
    if ready == 0 {
        return Ok(false);
    }
    if pfd.revents & (POLLERR | POLLHUP) != 0 && pfd.revents & POLLOUT == 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(true)
}

pub(super) fn write_stdout_cancellable(
    bytes: &[u8],
    cancel: &CancellationToken,
    stdout_tainted: &AtomicBool,
) -> DmcResult<()> {
    let fd = io::stdout().as_raw_fd();
    let mut offset = 0;
    while offset < bytes.len() {
        if cancel.is_cancelled() {
            if offset > 0 {
                stdout_tainted.store(true, Ordering::SeqCst);
            }
            return Err(DmcError::cancelled("已取消命令行等待。"));
        }
        if !poll_writable(fd)? {
            continue;
        }
        let remaining = &bytes[offset..];
        // SAFETY: remaining is valid for its entire length while write reads from it.
        let n = unsafe { write(fd, remaining.as_ptr().cast(), remaining.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(err.into());
        }
        offset += n as usize;
    }
    Ok(())
}
