//! Start the Windows MCP child suspended, bind it to a kill-on-close job, then resume it.

use std::{
    ffi::c_void,
    io,
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use tokio::process::{Child, Command};

type Handle = *mut c_void;
#[repr(C)]
struct BasicLimit {
    process_time: i64,
    job_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}
#[repr(C)]
struct ExtendedLimit {
    basic: BasicLimit,
    io_counts: [u64; 6],
    memory_limits: [usize; 4],
}
#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread_id: u32,
    owner: u32,
    base_priority: i32,
    priority_delta: i32,
    flags: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attrs: Handle, name: *const u16) -> Handle;
    fn SetInformationJobObject(
        job: Handle,
        class: i32,
        data: *const ExtendedLimit,
        len: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: Handle, child: Handle) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> Handle;
    fn ResumeThread(thread: Handle) -> u32;
}

pub(super) struct Tree {
    _job: OwnedHandle,
}

impl Tree {
    pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Self)> {
        // All acquired handles are unique and are closed by OwnedHandle on errors.
        unsafe {
            let raw = CreateJobObjectW(ptr::null_mut(), ptr::null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits: ExtendedLimit = zeroed();
            limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if SetInformationJobObject(raw, 9, &limits, size_of::<ExtendedLimit>() as u32) == 0 {
                return Err(io::Error::last_os_error());
            }
            let child = cmd.creation_flags(0x0800_0000 | 0x4).spawn()?; // CREATE_NO_WINDOW | CREATE_SUSPENDED
            let process = child
                .raw_handle()
                .ok_or_else(|| io::Error::other("missing child handle"))?;
            if AssignProcessToJobObject(raw, process) == 0 {
                return Err(io::Error::last_os_error());
            }
            resume(child.id().expect("fresh child"))?;
            Ok((child, Self { _job: job }))
        }
    }
}

// Tokio exposes the process handle but not the primary thread handle. A child created
// suspended has not executed any user code and its initial thread is still alive.
fn resume(pid: u32) -> io::Result<()> {
    unsafe {
        let raw = CreateToolhelp32Snapshot(4, 0); // TH32CS_SNAPTHREAD
        if raw as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry: ThreadEntry = zeroed();
        entry.size = size_of::<ThreadEntry>() as u32;
        let mut present = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while present != 0 {
            if entry.owner == pid {
                let raw = OpenThread(2, 0, entry.thread_id); // THREAD_SUSPEND_RESUME
                if raw.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let thread = OwnedHandle::from_raw_handle(raw);
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            entry.size = size_of::<ThreadEntry>() as u32;
            present = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
        Err(io::Error::other("missing suspended MCP thread"))
    }
}
