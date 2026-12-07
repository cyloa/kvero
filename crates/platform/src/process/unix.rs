//! Processes on Linux and the other Unixes: signal 0 for whether one runs, the numeric user
//! id, `gethostname`, and on Linux the dumpable flag (`prctl`).

pub(super) fn is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; it only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    // EPERM: it exists but belongs to someone else.
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(super) fn user_id() -> Option<u32> {
    // SAFETY: getuid cannot fail.
    Some(unsafe { libc::getuid() })
}

/// The login name of this process's user, from the password database (`getpwuid_r`), as
/// OpenSSH takes it.
pub(super) fn account_name() -> Option<String> {
    // SAFETY: getuid cannot fail; getpwuid_r writes the entry into `pw`, its strings into `buf`
    // (both on this stack, `buf` with the length passed), and `found` to `pw` or null. The name
    // is read only when it found one, and while `buf` lives.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as libc::c_char; 16 * 1024];
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let r = libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut found);
        if r != 0 || found.is_null() || pw.pw_name.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(pw.pw_name).to_str().ok().filter(|n| !n.is_empty()).map(str::to_owned)
    }
}

pub(super) fn host_name() -> Option<String> {
    // POSIX allows 255 bytes; one more keeps a terminating NUL in the buffer.
    let mut buf = [0u8; 257];
    // SAFETY: the length passed leaves the last byte untouched, so the name always ends in a
    // NUL inside the buffer, even when the system cuts it off.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    if r != 0 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..len]).into_owned();
    (!name.is_empty()).then_some(name)
}

/// Marks the process as not dumpable (`PR_SET_DUMPABLE` 0) on Linux; the other Unixes are not
/// asked.
pub(super) fn set_non_dumpable() -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: PR_SET_DUMPABLE takes an integer and changes only this process's flag.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0 }
    }
    #[cfg(not(target_os = "linux"))]
    false
}

/// Whether the process may dump core, on Linux; `None` on the other Unixes.
pub(super) fn is_dumpable() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: PR_GET_DUMPABLE takes no arguments and only reads the flag.
        let r = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
        (r >= 0).then_some(r != 0)
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// A child gets no console window of its own on Unix anyway: nothing to do.
pub(super) fn hide_console(_cmd: &mut std::process::Command) {}

/// The child leads a new process group, whose id is its pid.
pub(super) fn own_group(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

/// Read and execute for everyone, write for the owner, as an installed script has.
pub(super) fn make_executable(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

/// The process group a child leads: its id is the child's pid.
pub(super) struct Group(u32);

impl Group {
    pub(super) fn of(pid: u32) -> Group {
        Group(pid)
    }

    pub(super) fn end(&self) {
        end_group(self.0);
    }
}

/// SIGKILL to the whole group the child leads.
pub(super) fn end_group(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return };
    if pid <= 1 {
        return;
    }
    // SAFETY: a negative pid names the process group; the group is the child's own
    // (`own_group`), so nothing else is hit.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}
