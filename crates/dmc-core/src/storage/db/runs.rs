//! 离线调用方按运行表和操作系统身份停止已脱管的游戏进程。

use std::time::Duration;
#[cfg(all(unix, not(target_os = "macos")))]
use std::time::Instant;

use rusqlite::params;

use super::{AppDb, DmcError, DmcResult, RunState};
use crate::mc::launcher::process_identity::{observe_process, ProcessIdentity};

#[cfg(target_os = "macos")]
#[path = "runs_macos.rs"]
mod macos;

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64"
    )
))]
#[path = "runs_linux.rs"]
mod linux;

impl AppDb {
    /// 确认是原进程才发送停止信号，并在核实退出后更新对应的运行记录。
    pub(crate) fn stop_detached_run(&self, run_id: &str, grace: Duration) -> DmcResult<()> {
        let not_running = || DmcError::process_not_found("No live process for this run");
        let run = self
            .get_run(run_id)?
            .filter(|run| run.state != RunState::Exited)
            .ok_or_else(not_running)?;
        let (Some(pid), Some(start)) = (run.pid, run.proc_start_time_ns) else {
            return Err(DmcError::conflict(
                "Run process identity has not been verified",
            ));
        };
        if pid <= 1
            || (cfg!(unix) && pid > i32::MAX as u32)
            || pid == std::process::id()
            || start <= 0
        {
            return Err(DmcError::conflict("Invalid detached process identity"));
        }
        let signaled = stop_process(pid, start, grace)?;
        self.conn()?.execute(
            "UPDATE active_runs SET state = 'EXITED', stopped_by_user = ?4, updated_at = unixepoch()
             WHERE run_id = ?1 AND pid = ?2 AND proc_start_time_ns = ?3 AND state != 'EXITED'",
            params![run_id, pid, start, signaled],
        )?;
        signaled.then_some(()).ok_or_else(not_running)
    }
}

fn is_current(pid: u32, start: i64) -> DmcResult<bool> {
    match observe_process(pid) {
        ProcessIdentity::Started(current) => start_time_matches(start, current),
        ProcessIdentity::Gone => Ok(false),
        ProcessIdentity::Unknown => Err(DmcError::conflict(
            "Cannot verify detached process identity",
        )),
    }
}

fn start_time_matches(recorded: i64, current: i64) -> DmcResult<bool> {
    if ProcessIdentity::ambiguous_start(current, recorded) {
        return Err(DmcError::conflict(
            "Legacy process identity has only second precision",
        ));
    }
    Ok(ProcessIdentity::matches_start(current, recorded))
}

#[cfg(target_os = "macos")]
use macos::stop_process;

#[cfg(all(unix, not(target_os = "macos")))]
fn stop_process(pid: u32, start: i64, grace: Duration) -> DmcResult<bool> {
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ))]
    if let Some(signaled) = linux::stop_with_pidfd(pid, start, grace)? {
        return Ok(signaled);
    }
    let signaled = signal_if_current(pid, start, false)?;
    if signaled && !wait_for_exit(pid, start, grace)? {
        signal_if_current(pid, start, true)?;
        if !wait_for_exit(pid, start, Duration::from_secs(3))? {
            return Err(DmcError::internal(
                "Timed out waiting for detached process to exit",
            ));
        }
    }
    Ok(signaled)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn wait_for_exit(pid: u32, start: i64, delay: Duration) -> DmcResult<bool> {
    let begin = Instant::now();
    while is_current(pid, start)? {
        let remaining = delay.saturating_sub(begin.elapsed());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
    Ok(true)
}

#[cfg(unix)]
fn signal_if_current(pid: u32, start: i64, force: bool) -> DmcResult<bool> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let signal = if force { 9 } else { 15 };
    // 若没有 pidfd，在发送信号前再次核对当前 PID。
    if !is_current(pid, start)? {
        return Ok(false);
    }
    if unsafe { kill(pid as i32, signal) } == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(3) {
        return Ok(false);
    }
    Err(err.into())
}

#[cfg(windows)]
fn stop_process(pid: u32, start: i64, grace: Duration) -> DmcResult<bool> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // 在同一个打开的进程对象上核验创建时间、终止和等待。
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) || !is_current(pid, start)? {
            return Ok(false);
        }
        return Err(err.into());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let raw = handle.as_raw_handle();
    let current = crate::mc::launcher::process_identity::handle_start_time(raw)?;
    if !start_time_matches(start, current)? {
        return Ok(false);
    }
    if unsafe { WaitForSingleObject(raw, 0) } == WAIT_OBJECT_0 {
        return Ok(false);
    }
    if unsafe { TerminateProcess(raw, 1) } == 0 {
        let err = std::io::Error::last_os_error();
        return if unsafe { WaitForSingleObject(raw, 0) } == WAIT_OBJECT_0 {
            Ok(false)
        } else {
            Err(err.into())
        };
    }
    let millis = grace
        .as_millis()
        .saturating_add(3000)
        .min(u128::from(u32::MAX - 1));
    match unsafe { WaitForSingleObject(raw, millis as u32) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Err(DmcError::internal(
            "Timed out waiting for detached process to exit",
        )),
        _ => Err(std::io::Error::last_os_error().into()),
    }
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
