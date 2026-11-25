//! 使用 macOS 内核退出事件确认已发送信号的脱管进程确实退出。

use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::time::{Duration, Instant};

use crate::{DmcError, DmcResult};

const EVFILT_PROC: i16 = -5;
const EV_ADD: u16 = 0x1;
const EV_ONESHOT: u16 = 0x10;
const NOTE_EXIT: u32 = 0x8000_0000;
const ESRCH: i32 = 3;

#[repr(C)]
struct Event {
    ident: u64,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: i64,
    udata: u64,
    ext: [u64; 2],
}

#[repr(C)]
struct TimeSpec {
    seconds: i64,
    nanoseconds: i64,
}

unsafe extern "C" {
    fn kqueue() -> i32;
    fn kevent64(
        queue: i32,
        changes: *const Event,
        change_count: i32,
        events: *mut Event,
        event_count: i32,
        flags: u32,
        timeout: *const TimeSpec,
    ) -> i32;
}

/// 给核实过的进程发送终止信号，随后等待同一内核进程的退出事件。
pub(super) fn stop_process(pid: u32, start: i64, grace: Duration) -> DmcResult<bool> {
    use super::{is_current, signal_if_current};
    if !is_current(pid, start)? {
        return Ok(false);
    }
    let Some(watch) = ExitWatcher::new(pid)? else {
        return Ok(false);
    };
    if watch.wait(Duration::ZERO)? {
        return Ok(false);
    }
    if !signal_if_current(pid, start, false)? {
        return Ok(false);
    }
    if watch.wait(grace)? {
        return Ok(true);
    }
    if let Err(error) = signal_if_current(pid, start, true) {
        return if watch.wait(Duration::ZERO)? {
            Ok(true)
        } else {
            Err(error)
        };
    }
    if !watch.wait(Duration::from_secs(3))? {
        return Err(DmcError::internal(
            "Timed out waiting for detached process to exit",
        ));
    }
    Ok(true)
}

struct ExitWatcher(OwnedFd);

impl ExitWatcher {
    fn new(pid: u32) -> io::Result<Option<Self>> {
        // kqueue 传回新的独占文件描述符。
        let fd = unsafe { kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let event = Event {
            ident: u64::from(pid),
            filter: EVFILT_PROC,
            flags: EV_ADD | EV_ONESHOT,
            fflags: NOTE_EXIT,
            data: 0,
            udata: 0,
            ext: [0; 2],
        };
        // 只登记一个事件，此处没有输出缓冲区。
        if unsafe {
            kevent64(
                fd.as_raw_fd(),
                &event,
                1,
                ptr::null_mut(),
                0,
                0,
                ptr::null(),
            )
        } < 0
        {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(ESRCH) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        Ok(Some(Self(fd)))
    }

    fn wait(&self, duration: Duration) -> io::Result<bool> {
        let begin = Instant::now();
        loop {
            let remaining = duration.saturating_sub(begin.elapsed());
            let timeout = TimeSpec {
                seconds: remaining.as_secs().min(i64::MAX as u64) as i64,
                nanoseconds: i64::from(remaining.subsec_nanos()),
            };
            let mut event = MaybeUninit::<Event>::uninit();
            // 事件队列只登记了一个 NOTE_EXIT 事件，返回 1 即已退出。
            let received = unsafe {
                kevent64(
                    self.0.as_raw_fd(),
                    ptr::null(),
                    0,
                    event.as_mut_ptr(),
                    1,
                    0,
                    &timeout,
                )
            };
            if received == 0 {
                return Ok(false);
            }
            if received == 1 {
                let event = unsafe { event.assume_init() };
                return Ok(event.fflags & NOTE_EXIT != 0);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
}
