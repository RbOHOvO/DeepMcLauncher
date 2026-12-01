//! Stop only a child owned by the supervisor and its Unix process group.

use tokio::process::Child;

#[cfg(unix)]
fn signal_child_group(child: &mut Child, signal: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    // This task is the sole reaper. A child observed alive cannot have its PID
    // reused until a subsequent wait; try_wait also detects earlier readiness probes.
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    let Some(pid) = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|&pid| pid > 1)
    else {
        return;
    };
    // The launcher starts the child in a process group whose leader is this child.
    unsafe {
        if kill(-pid, signal) != 0 {
            let _ = kill(pid, signal);
        }
    }
}

pub(super) fn send_graceful_terminate(child: &mut Child) {
    #[cfg(unix)]
    signal_child_group(child, 15);
    #[cfg(windows)]
    let _ = child.start_kill();
}

pub(super) fn send_force_kill(child: &mut Child) {
    #[cfg(unix)]
    signal_child_group(child, 9);
    let _ = child.start_kill();
}
