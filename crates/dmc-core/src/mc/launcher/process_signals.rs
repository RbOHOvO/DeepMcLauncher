//! 对当前启动器持有的子进程组发送停机信号。

#[cfg(not(unix))]
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[cfg(unix)]
fn send_unix_process_group_signal(pid: u32, sig: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // 严格拦截 `pid <= 1` 与超范围值，防止 `-pid` 变成 `0`/`-1` 误向当前进程组或系统广播信号。
    if pid <= 1 || pid > i32::MAX as u32 {
        return;
    }
    let pid_i32 = pid as i32;
    // SAFETY: `kill` 为 async-signal-safe 的 POSIX 系统调用；子进程以 `process_group(0)` 启动，
    // 因此 `-pid_i32` 精确命中其独立进程组，避免残留孙进程；若整组发送失败再回退单 PID。
    unsafe {
        if kill(-pid_i32, sig) != 0 {
            let _ = kill(pid_i32, sig);
        }
    }
}

/// 向受托管的子进程组发送温和终止信号。
pub(super) fn send_graceful_terminate(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        const SIGTERM: i32 = 15;
        send_unix_process_group_signal(pid, SIGTERM);
    }
    #[cfg(not(unix))]
    {
        use sysinfo::Signal;
        let mut sys = System::new();
        let sys_pid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::new(),
        );
        if let Some(proc_ref) = sys.process(sys_pid) {
            if proc_ref.kill_with(Signal::Term).is_none() {
                let _ = proc_ref.kill();
            }
        }
    }
}

/// 强制结束受托管的子进程组。
pub(super) fn send_force_kill(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        const SIGKILL: i32 = 9;
        send_unix_process_group_signal(pid, SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let mut sys = System::new();
        let sys_pid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::new(),
        );
        if let Some(proc_ref) = sys.process(sys_pid) {
            let _ = proc_ref.kill();
        }
    }
}
