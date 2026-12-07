//! Processes on Windows: a process's exit code for whether it runs, the DNS host name, Windows
//! Error Reporting's flags for what a crash report takes, `CREATE_NO_WINDOW`, and a job object
//! for a child and what it starts, which the child is put into before it runs.

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows_sys::Win32::System::ErrorReporting::{WER_FAULT_REPORTING_FLAG_NOHEAP, WerGetFlags, WerSetFlags};
use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE, ResumeThread,
    THREAD_SUSPEND_RESUME,
};

/// Opens the process just to ask for its exit code: a process that has ended but whose
/// object another handle keeps (a parent that has not closed it) opens fine, and only its exit
/// code tells it has ended. One that exited with the code STILL_ACTIVE (259) counts as
/// running, which keeps its files: the safe side.
pub(super) fn is_alive(pid: u32) -> bool {
    // Pid 0 is the System Idle Process, never one of ours.
    if pid == 0 {
        return false;
    }
    // SAFETY: OpenProcess takes plain values and gives a handle (or null), closed below.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        // ERROR_INVALID_PARAMETER: no process has this id. Any other refusal, above all
        // ERROR_ACCESS_DENIED (it belongs to someone else, or is protected), means it exists
        // or cannot be told.
        // SAFETY: reads the error of the call just made.
        return unsafe { GetLastError() } != ERROR_INVALID_PARAMETER;
    }
    let mut code = 0u32;
    // SAFETY: `h` was opened with the right to query, and `code` is a local.
    let ok = unsafe { GetExitCodeProcess(h, &mut code) };
    // SAFETY: `h` is the handle opened above, closed once.
    unsafe { CloseHandle(h) };
    ok == 0 || code == STILL_ACTIVE as u32
}

/// Windows names users by SID, which no caller could use.
pub(super) fn user_id() -> Option<u32> {
    None
}

/// Windows sets `%USERNAME%` for every session, which [`super::user_name`] reads first.
pub(super) fn account_name() -> Option<String> {
    None
}

/// The DNS host name, else the NetBIOS name.
pub(super) fn host_name() -> Option<String> {
    dns_host_name().or_else(|| std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty()))
}

/// `GetComputerNameExW` with `ComputerNameDnsHostname`, from kernel32, which every Windows
/// program links already.
fn dns_host_name() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetComputerNameExW(name_type: i32, buffer: *mut u16, size: *mut u32) -> i32;
    }
    const COMPUTER_NAME_DNS_HOSTNAME: i32 = 1;
    let mut buf = [0u16; 256];
    let mut size = buf.len() as u32;
    // SAFETY: `size` holds the buffer's length in UTF-16 units, and the call writes at most
    // that many; on success `size` is the length of the name, without its NUL.
    let ok = unsafe { GetComputerNameExW(COMPUTER_NAME_DNS_HOSTNAME, buf.as_mut_ptr(), &mut size) };
    if ok == 0 || size == 0 {
        return None;
    }
    let len = (size as usize).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

pub(super) fn set_non_dumpable() -> bool {
    // SAFETY: WerSetFlags takes a plain value and changes only this process's settings.
    unsafe { WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP) >= 0 }
}

pub(super) fn is_dumpable() -> Option<bool> {
    let mut flags = 0;
    // SAFETY: the pseudo handle of this process needs no closing; `flags` is a local.
    let hr = unsafe { WerGetFlags(GetCurrentProcess(), &mut flags) };
    // A process that never set any flag has none to read, which WER reports as an error.
    Some(hr < 0 || flags & WER_FAULT_REPORTING_FLAG_NOHEAP == 0)
}

pub(super) fn hide_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    /// CREATE_NO_WINDOW, from the SDK's `winbase.h`.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// CREATE_SUSPENDED, from the SDK's `winbase.h`.
const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// The child starts suspended, so that [`Group::of`] puts it into a job object before it runs
/// and lets it run then. Its console stays hidden ([`hide_console`]): the creation flags are
/// set as a whole.
pub(super) fn own_group(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    /// CREATE_NO_WINDOW, as in [`hide_console`].
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
}

/// Nothing: the group is a job object only a [`Group`] holds.
pub(super) fn end_group(_pid: u32) {}

/// A job object of its own that holds a child, started suspended ([`own_group`]), and every
/// process it starts; `None` when one could not be made or the child could not be put in it
/// (the system refused), and then only the caller's own end of the child is left. The job does
/// not end its processes when its handle closes: a program that ended may leave one running on
/// purpose.
pub(super) struct Group(Option<HANDLE>);

// SAFETY: the handle is a job object's, which any thread may use and close; it is closed once,
// in `drop`.
unsafe impl Send for Group {}
// SAFETY: as above; `end` only reads the handle.
unsafe impl Sync for Group {}

impl Group {
    /// The child in a job of its own, let run once it is in, or without one when there is
    /// none: it runs either way.
    pub(super) fn of(pid: u32) -> Group {
        let group = Group::assigned(pid);
        resume(pid);
        group
    }

    /// The child put into a job of its own.
    fn assigned(pid: u32) -> Group {
        // SAFETY: both null pointers ask for a job without a name and with default security;
        // the handle it gives is closed in `drop`, or below when it is not used.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Group(None);
        }
        // SAFETY: OpenProcess takes plain values and gives a handle (or null), closed below.
        let child = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        // SAFETY: `job` and `child` are the handles opened above.
        let assigned = !child.is_null() && unsafe { AssignProcessToJobObject(job, child) } != 0;
        if !child.is_null() {
            // SAFETY: `child` was opened above and is closed once.
            unsafe { CloseHandle(child) };
        }
        if !assigned {
            // SAFETY: `job` was made above and is closed once.
            unsafe { CloseHandle(job) };
            return Group(None);
        }
        Group(Some(job))
    }

    pub(super) fn end(&self) {
        if let Some(job) = self.0 {
            // SAFETY: `job` is the job object this group holds, open until `drop`.
            unsafe { TerminateJobObject(job, 1) };
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            // SAFETY: the handle is closed once, here.
            unsafe { CloseHandle(job) };
        }
    }
}

/// Lets the child with id `pid`, started suspended, run: its one thread, found in a snapshot of
/// the system's threads, as std keeps no handle of it.
fn resume(pid: u32) {
    // SAFETY: the snapshot takes plain values and gives a handle (or INVALID_HANDLE_VALUE),
    // closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return;
    }
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
    // SAFETY: `snap` is the snapshot made above, and `entry` a local whose size is given.
    let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes plain values and gives a handle (or null), closed below.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // SAFETY: `thread` was opened above with the right to resume it, and is closed once.
                unsafe {
                    ResumeThread(thread);
                    CloseHandle(thread);
                }
            }
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snap, &mut entry) } != 0;
    }
    // SAFETY: `snap` is closed once, here.
    unsafe { CloseHandle(snap) };
}

/// Nothing: there is no execute bit (see `process::make_executable`).
pub(super) fn make_executable(_path: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}
