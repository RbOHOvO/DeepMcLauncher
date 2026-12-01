//! 离线调用方按运行表和操作系统身份停止已脱管的游戏进程。

use std::time::Duration;

use rusqlite::params;

use super::{AppDb, DmcError, DmcResult, RunState};
use crate::mc::launcher::process_identity::{observe_process, ProcessIdentity};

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
        let conn = self.conn()?;
        conn.execute(
            "UPDATE active_runs SET state = 'EXITED', stopped_by_user = ?4, updated_at = unixepoch()
             WHERE run_id = ?1 AND pid = ?2 AND proc_start_time_ns = ?3 AND state != 'EXITED'",
            params![run_id, pid, start, signaled],
        )?;
        self.sync_run_lease(&conn, run_id, false)?;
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

#[cfg(unix)]
fn stop_process(pid: u32, start: i64, _grace: Duration) -> DmcResult<bool> {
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
    if let Some(signaled) = linux::stop_with_pidfd(pid, start, _grace)? {
        return Ok(signaled);
    }
    if !is_current(pid, start)? {
        return Ok(false);
    }
    Err(DmcError::conflict(
        "This system cannot safely signal a detached process after launcher restart. Close the game window directly or verify that it has exited.",
    ))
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
