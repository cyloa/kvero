//! The control socket on Windows: a named pipe, Windows' own local IPC (the OpenSSH agent
//! listens on one too). Winsock's AF_UNIX would be closer to Unix, but std has no API for it
//! and Wine lacks it.
//!
//! The pipe namespace is one for the whole machine, unlike the private folder a Unix socket
//! sits in, so the pipe is kept to the user in four ways:
//!
//! - its DACL grants the current user alone (and makes them its owner), so no other user can
//!   open it or add an instance of their own to it;
//! - `PIPE_REJECT_REMOTE_CLIENTS` turns away connections from other machines;
//! - the first instance is made with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so the app never shares a
//!   name someone else made first: it fails with `AddrInUse` instead;
//! - each side asks the system which process is at the other end and checks that its token's
//!   user is ours: the server for each client, the client (`kvero mcp`) for the server
//!   before it sends anything. The client also checks that the pipe's owner is this user, which
//!   a pipe made by anyone else cannot claim. It opens the pipe at identification level only,
//!   so a server that is not the app cannot act as the user either.
//!
//! Callers name the socket by a path, as on Unix. A path that already is a pipe
//! (`\\.\pipe\…`, as `SSH_AUTH_SOCK` names the OpenSSH agent) is taken as itself; any other
//! maps to `\\.\pipe\kvero-<hash>`, the hash of the user's SID and the path, the same on both
//! sides. No file is made at the path.
//!
//! Pipes in byte mode have no read timeout and no shutdown, so every read and write is
//! overlapped: it waits on an event with the timeout, and `shutdown` cancels what is under way
//! (`CancelIoEx`) and closes the handle once nothing uses it, which the other end sees as the
//! end of the connection.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

/// The pipe's buffers each way: a request or an answer line fits, mostly.
const BUFFER: u32 = 64 * 1024;

/// How long `connect` waits for a free instance while the app is between two clients.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// A handle this module opened and closes.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; the calls made on a shared handle are safe from several threads at once.
unsafe impl Sync for Owned {}

impl Owned {
    /// Takes the result of a call that returns a handle or `INVALID_HANDLE_VALUE`/null.
    fn new(h: HANDLE) -> io::Result<Owned> {
        if h.is_null() || h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(Owned(h)) }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and open, and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Memory the system allocated with `LocalAlloc`, freed when dropped.
struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a call that hands its result over to `LocalFree`.
        unsafe { LocalFree(self.0) };
    }
}

// SAFETY: the memory is ours alone and only read after it was made.
unsafe impl Send for Local {}
// SAFETY: as above.
unsafe impl Sync for Local {}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn last_error() -> u32 {
    // SAFETY: reads the calling thread's last error.
    unsafe { GetLastError() }
}

// ---------------------------------------------------------------------------------------------
// Users

/// The user SID of a process's token, as bytes.
fn token_user(process: HANDLE) -> io::Result<Vec<u8>> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is a valid process handle; `token` receives a handle we then own.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    // TOKEN_USER and the SID after it; u64s keep the buffer aligned for the struct.
    let mut buf = vec![0u64; 128];
    let mut len = 0u32;
    let size = (buf.len() * 8) as u32;
    // SAFETY: the buffer is valid and writable for `size` bytes.
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), size, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call filled the buffer with a TOKEN_USER whose SID points into the buffer.
    let sid = unsafe { (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
    // SAFETY: `sid` is the valid SID the call wrote; its length says how many bytes it has.
    let n = unsafe { GetLengthSid(sid) } as usize;
    // SAFETY: those `n` bytes lie inside the buffer, which lives until the copy is made.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), n) }.to_vec())
}

/// This process's user.
fn own_user() -> io::Result<Vec<u8>> {
    // SAFETY: the pseudo handle of the current process needs no closing.
    token_user(unsafe { GetCurrentProcess() })
}

/// The user of process `pid`. Opening another user's process is usually refused, which then
/// counts as not ours.
fn user_of(pid: u32) -> io::Result<Vec<u8>> {
    // SAFETY: a plain call; the handle it returns is closed by `Owned`.
    let p = Owned::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    token_user(p.0)
}

/// A SID in its string form (`S-1-5-21-…`).
fn sid_string(sid: &[u8]) -> io::Result<String> {
    let mut out: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` holds a valid SID (from `token_user`); the call allocates `out`.
    if unsafe { ConvertSidToStringSidW(sid.as_ptr() as *mut _, &mut out) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _free = Local(out.cast());
    // SAFETY: `out` is a NUL-terminated string the call made.
    let len = (0..).take_while(|&i| unsafe { *out.add(i) } != 0).count();
    // SAFETY: the `len` units before the NUL.
    Ok(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(out, len) }))
}

/// Whether process `pid` runs as this process's user.
fn same_user(pid: u32) -> bool {
    matches!((user_of(pid), own_user()), (Ok(a), Ok(b)) if a == b)
}

// ---------------------------------------------------------------------------------------------
// Names and security

/// Whether `path` names a pipe itself.
fn is_pipe_path(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    s.starts_with(r"\\.\pipe\") || s.starts_with(r"\\?\pipe\")
}

/// The pipe a path stands for: the path itself when it is a pipe, else this user's pipe for it.
/// The hash covers the user, so two users who name the same path still get two pipes.
fn pipe_name(path: &Path) -> io::Result<Vec<u16>> {
    if is_pipe_path(path) {
        return Ok(wide(path.as_os_str()));
    }
    let key = format!("{}\n{}", sid_string(&own_user()?)?, path.to_string_lossy().to_lowercase().replace('/', "\\"));
    Ok(wide(OsStr::new(&format!(r"\\.\pipe\kvero-{:016x}", fnv1a(key.as_bytes())))))
}

/// FNV-1a, 64 bits: a hash that stays the same across builds, as both sides must agree.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// A security descriptor, made from its SDDL text.
struct Descriptor(Local);

impl Descriptor {
    /// This user's: owned by them, and for them alone.
    fn own() -> io::Result<Descriptor> {
        let sid = sid_string(&own_user()?)?;
        Descriptor::from_sddl(&format!("O:{sid}D:P(A;;GA;;;{sid})"))
    }

    fn from_sddl(sddl: &str) -> io::Result<Descriptor> {
        let sddl = wide(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; the call allocates `sd`, freed by `Local`.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(Local(sd)))
    }
}

/// An instance of the pipe `name`, waiting for a client. `first` refuses a name that exists.
fn create_instance(name: &[u16], first: bool, sd: &Descriptor) -> io::Result<Owned> {
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0.0, bInheritHandle: 0 };
    let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: `name` is NUL-terminated and `sa` with its descriptor outlives the call.
    let h = unsafe { CreateNamedPipeW(name.as_ptr(), open, mode, PIPE_UNLIMITED_INSTANCES, BUFFER, BUFFER, 0, &sa) };
    Owned::new(h).map_err(|e| {
        let taken = matches!(e.raw_os_error().map(|c| c as u32), Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY));
        if first && taken {
            io::Error::new(io::ErrorKind::AddrInUse, "another Kvero already serves MCP clients, or another process holds the pipe's name")
        } else {
            e
        }
    })
}

/// Opens the pipe `name` as a client, at identification level, so its server can learn who
/// we are but cannot act as us.
fn open(name: &[u16]) -> io::Result<Owned> {
    // SAFETY: `name` is NUL-terminated; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            std::ptr::null_mut(),
        )
    };
    Owned::new(h)
}

// ---------------------------------------------------------------------------------------------
// Overlapped calls

/// A manual-reset event for one overlapped call.
fn event() -> io::Result<Owned> {
    // SAFETY: a plain call; the handle is closed by `Owned`.
    Owned::new(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })
}

/// How an overlapped call ended.
enum Done {
    Bytes(u32),
    /// The connection was shut down here.
    Shut,
    TimedOut,
    Failed(u32),
}

/// Waits for the overlapped call on `h` that `ov` belongs to, at most `timeout`; past that it
/// is cancelled. It returns only once the system is done with `ov`, so `ov` and the call's
/// buffer may live on the caller's stack.
fn finish(h: HANDLE, ov: &OVERLAPPED, timeout: Option<Duration>) -> Done {
    let ms = timeout.map_or(INFINITE, |t| t.as_millis().clamp(1, u128::from(INFINITE - 1)) as u32);
    // SAFETY: `ov.hEvent` is the call's open event.
    let timed_out = unsafe { WaitForSingleObject(ov.hEvent, ms) } == WAIT_TIMEOUT;
    if timed_out {
        // SAFETY: `h` stays open while the call is under way (its caller sees to it).
        unsafe { CancelIoEx(h, ov) };
    }
    let mut n = 0u32;
    // SAFETY: `ov` is the call's own; waiting makes sure the system is done with it.
    if unsafe { GetOverlappedResult(h, ov, &mut n, 1) } != 0 {
        return Done::Bytes(n);
    }
    match last_error() {
        ERROR_OPERATION_ABORTED if timed_out => Done::TimedOut,
        ERROR_OPERATION_ABORTED => Done::Shut,
        e => Done::Failed(e),
    }
}

// ---------------------------------------------------------------------------------------------
// Streams

/// A connection's handle, shared by its clones.
struct Shared {
    state: Mutex<State>,
    timeout: Mutex<Option<Duration>>,
}

struct State {
    /// Closed (`None`) once shut down and no call uses it any more.
    handle: Option<Owned>,
    /// Calls under way on the handle.
    busy: usize,
    shut: bool,
}

#[derive(Clone)]
pub(super) struct Stream(Arc<Shared>);

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stream(named pipe)")
    }
}

impl Stream {
    fn new(h: Owned) -> Stream {
        Stream(Arc::new(Shared { state: Mutex::new(State { handle: Some(h), busy: 0, shut: false }), timeout: Mutex::new(None) }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs one overlapped call on the handle, counted busy while it is under way. It is
    /// started with the state locked, so a `shutdown` comes either before (and it is not
    /// started) or after (and cancels it).
    fn call(&self, timeout: Option<Duration>, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32) -> Done {
        let ev = match event() {
            Ok(e) => e,
            Err(e) => return Done::Failed(e.raw_os_error().unwrap_or(0) as u32),
        };
        let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
        let (h, started) = {
            let mut st = self.state();
            let h = match (&st.handle, st.shut) {
                (Some(h), false) => h.0,
                _ => return Done::Shut,
            };
            st.busy += 1;
            let ok = start(h, &mut ov) != 0;
            let err = last_error();
            (h, if ok || err == ERROR_IO_PENDING { Ok(()) } else { Err(err) })
        };
        let done = match started {
            Ok(()) => finish(h, &ov, timeout),
            Err(e) => Done::Failed(e),
        };
        let mut st = self.state();
        st.busy -= 1;
        if st.shut && st.busy == 0 {
            st.handle = None;
        }
        done
    }

    pub(super) fn try_clone(&self) -> io::Result<Stream> {
        Ok(self.clone())
    }

    /// Cancels what is under way on the handle and closes it once nothing uses it; the other
    /// end then reads the end of the connection.
    pub(super) fn shutdown(&self) {
        let mut st = self.state();
        st.shut = true;
        if let Some(h) = &st.handle {
            // SAFETY: the handle is open; cancelling all its calls is what shutdown is for.
            unsafe { CancelIoEx(h.0, std::ptr::null()) };
        }
        if st.busy == 0 {
            st.handle = None;
        }
    }

    pub(super) fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        if t == Some(Duration::ZERO) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "cannot set a 0 duration timeout"));
        }
        *self.0.timeout.lock().unwrap_or_else(|e| e.into_inner()) = t;
        Ok(())
    }
}

/// Errors that mean the other end has gone.
fn gone(e: u32) -> bool {
    matches!(e, ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let timeout = *self.0.timeout.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ptr = buf.as_mut_ptr();
        // SAFETY: `buf` is valid for `len` bytes and outlives the call, which `call` waits for.
        match self.call(timeout, |h, ov| unsafe { ReadFile(h, ptr, len, std::ptr::null_mut(), ov) }) {
            Done::Bytes(n) => Ok(n as usize),
            Done::Shut => Ok(0),
            Done::TimedOut => Err(io::Error::new(io::ErrorKind::TimedOut, "no data within the read timeout")),
            Done::Failed(e) if gone(e) => Ok(0),
            Done::Failed(e) => Err(io::Error::from_raw_os_error(e as i32)),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ptr = buf.as_ptr();
        // SAFETY: `buf` is valid for `len` bytes and outlives the call, which `call` waits for.
        match self.call(None, |h, ov| unsafe { WriteFile(h, ptr, len, std::ptr::null_mut(), ov) }) {
            Done::Bytes(n) => Ok(n as usize),
            Done::Shut => Err(io::Error::new(io::ErrorKind::BrokenPipe, "the connection was shut down")),
            Done::TimedOut => Err(io::ErrorKind::TimedOut.into()),
            Done::Failed(e) if gone(e) => Err(io::ErrorKind::BrokenPipe.into()),
            Done::Failed(e) => Err(io::Error::from_raw_os_error(e as i32)),
        }
    }

    /// Nothing waits here: `FlushFileBuffers` on a pipe would wait until the other end has
    /// read everything, which a socket's flush does not.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// The listener

pub(super) struct Listener {
    name: Vec<u16>,
    sd: Descriptor,
    /// The instance a client connects to next. There is always one, so the name stays ours.
    pending: Mutex<Owned>,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener").field("name", &String::from_utf16_lossy(&self.name[..self.name.len() - 1])).finish()
    }
}

impl Listener {
    /// Makes the pipe for `path`. Pipes go with the process that made them, so nothing a crash
    /// left needs replacing; a pipe that exists is another app's (or a squatter's), and this
    /// fails with `AddrInUse`. It looks first, as the Unix side does, which gives that answer
    /// also where `FILE_FLAG_FIRST_PIPE_INSTANCE` is not honoured (Wine); the flag closes the
    /// gap between looking and making.
    pub(super) fn bind(path: &Path) -> io::Result<Listener> {
        let name = pipe_name(path)?;
        if exists(&name) {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, "another Kvero already serves MCP clients, or another process holds the pipe's name"));
        }
        let sd = Descriptor::own()?;
        let first = create_instance(&name, true, &sd)?;
        Ok(Listener { name, sd, pending: Mutex::new(first) })
    }

    /// The next connection of a process of the same user; those of other users are closed.
    pub(super) fn accept(&self) -> io::Result<Stream> {
        loop {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let ev = event()?;
            let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            // SAFETY: `pending` is our open instance, `ov` the call's own, waited for below.
            let connected = if unsafe { ConnectNamedPipe(pending.0, &mut ov) } != 0 {
                Ok(true)
            } else {
                match last_error() {
                    ERROR_IO_PENDING => match finish(pending.0, &ov, None) {
                        Done::Bytes(_) => Ok(true),
                        Done::Failed(ERROR_NO_DATA) => Ok(false),
                        Done::Failed(e) => Err(e),
                        Done::Shut | Done::TimedOut => return Err(io::ErrorKind::Interrupted.into()),
                    },
                    // A client that came between making the instance and this call is there
                    // already.
                    ERROR_PIPE_CONNECTED => Ok(true),
                    // It came and went before the call: the instance is spent.
                    ERROR_NO_DATA => Ok(false),
                    e => Err(e),
                }
            };
            // The next instance first, so the next client waits as short as can be. One that
            // failed to connect is replaced too, so the next call does not fail on it again.
            let next = create_instance(&self.name, false, &self.sd)?;
            let conn = std::mem::replace(&mut *pending, next);
            drop(pending);
            if !connected.map_err(|e| io::Error::from_raw_os_error(e as i32))? {
                continue;
            }
            let mut pid = 0u32;
            // SAFETY: `conn` is a connected server instance.
            let ok = unsafe { GetNamedPipeClientProcessId(conn.0, &mut pid) } != 0;
            if ok && same_user(pid) {
                return Ok(Stream::new(conn));
            }
            // SAFETY: as above; the instance is dropped after.
            unsafe { DisconnectNamedPipe(conn.0) };
        }
    }
}

pub(super) fn connect(path: &Path) -> io::Result<Stream> {
    let name = pipe_name(path)?;
    let until = Instant::now() + BUSY_WAIT;
    let h = loop {
        match open(&name) {
            Ok(h) => break h,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < until => {
                // Every instance is taken for a moment: the app is between two clients.
                let ms = until.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
                // SAFETY: `name` is NUL-terminated.
                unsafe { WaitNamedPipeW(name.as_ptr(), ms) };
            }
            Err(e) => return Err(e),
        }
    };
    // The server's process, and the pipe's owner: a pipe someone else made has an owner from
    // their own token, which can never be this user. The process id alone could be stale.
    let mut pid = 0u32;
    // SAFETY: `h` is an open client end of a pipe.
    let server_is_ours = unsafe { GetNamedPipeServerProcessId(h.0, &mut pid) } != 0 && same_user(pid);
    if !server_is_ours || owner(h.0).ok() != own_user().ok() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the pipe's server runs as another user"));
    }
    Ok(Stream::new(h))
}

/// The owner of the object `h` is open on, as SID bytes.
fn owner(h: HANDLE) -> io::Result<Vec<u8>> {
    let (mut sid, mut sd): (PSID, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: `h` is open with READ_CONTROL (part of GENERIC_READ); the out-pointers are valid,
    // and `sd`, which `sid` points into, is freed by `Local` after the copy.
    let r = unsafe {
        GetSecurityInfo(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &mut sid, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd)
    };
    if r != 0 {
        return Err(io::Error::from_raw_os_error(r as i32));
    }
    let _free = Local(sd);
    if sid.is_null() {
        return Err(io::Error::other("the pipe has no owner"));
    }
    // SAFETY: `sid` is a valid SID inside `sd`, of the length it gives.
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize) }.to_vec())
}

/// Whether a pipe of that name exists: it takes a connection, all its instances are busy, or
/// it is not for us.
fn exists(name: &[u16]) -> bool {
    match open(name) {
        Ok(_) => true,
        Err(e) => matches!(e.raw_os_error().map(|c| c as u32), Some(ERROR_PIPE_BUSY | ERROR_ACCESS_DENIED)),
    }
}

/// Whether the pipe takes a connection. One whose instances are all busy has a server too.
/// Its server's user is not asked: the OpenSSH agent runs as a service.
pub(super) fn socket_reachable(path: &Path) -> bool {
    let Ok(name) = pipe_name(path) else { return false };
    match open(&name) {
        Ok(_) => true,
        Err(e) => e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32),
    }
}

/// Windows has no abstract namespace; D-Bus there, where it runs at all, listens on TCP.
pub(super) fn abstract_socket_reachable(_name: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce};

    fn test_path(what: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("kvero-platform-pipe-{what}-{}", std::process::id())).join("control.sock")
    }

    /// The same path gives the same pipe, whatever its case and slashes; another path another
    /// pipe; a pipe path is itself.
    #[test]
    fn paths_map_to_pipes() {
        let a = pipe_name(Path::new(r"C:\Users\Me\run\control.sock")).unwrap();
        assert_eq!(a, pipe_name(Path::new("c:/users/me/run/CONTROL.sock")).unwrap());
        assert_ne!(a, pipe_name(Path::new(r"C:\Users\Me\run2\control.sock")).unwrap());
        assert!(String::from_utf16_lossy(&a).starts_with(r"\\.\pipe\kvero-"));
        let agent = Path::new(r"\\.\pipe\openssh-ssh-agent");
        assert_eq!(pipe_name(agent).unwrap(), wide(agent.as_os_str()));
    }

    /// A name someone made first is not shared: the app's bind fails instead of serving next
    /// to it (`FILE_FLAG_FIRST_PIPE_INSTANCE`).
    #[test]
    fn a_squatted_name_is_not_shared() {
        let path = test_path("squat");
        let squat = create_instance(&pipe_name(&path).unwrap(), false, &Descriptor::own().unwrap()).unwrap();
        assert_eq!(Listener::bind(&path).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        drop(squat);
        Listener::bind(&path).unwrap();
    }

    /// The pipe's owner is this user, and its DACL has one entry, which allows this user.
    #[test]
    fn the_pipe_is_this_users_alone() {
        let path = test_path("dacl");
        let l = Listener::bind(&path).unwrap();
        let me = own_user().unwrap();
        let h = l.pending.lock().unwrap().0;
        let (mut owner, mut dacl, mut sd): (PSID, *mut ACL, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        // SAFETY: `h` is the listener's open instance; the out-pointers are valid, and `sd`,
        // which the others point into, is freed by `Local` after they are read.
        let r = unsafe { GetSecurityInfo(h, SE_KERNEL_OBJECT, what, &mut owner, std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut sd) };
        assert_eq!(r, 0, "GetSecurityInfo");
        let _free = Local(sd);
        // SAFETY: `owner` is a valid SID inside `sd`.
        let owner = unsafe { std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize) };
        assert_eq!(owner, me.as_slice(), "the owner");
        assert!(!dacl.is_null(), "a DACL, not none (which would let everyone in)");
        // SAFETY: `dacl` is a valid ACL inside `sd`.
        assert_eq!(unsafe { (*dacl).AceCount }, 1);
        let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index 0 exists, as the count says.
        assert_ne!(unsafe { GetAce(dacl, 0, &mut ace) }, 0);
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: `ace` points at the ACL's first entry; type 0 is ACCESS_ALLOWED_ACE_TYPE,
        // whose SID starts at `SidStart`.
        unsafe {
            assert_eq!((*ace).Header.AceType, 0, "an allowing entry");
            let sid: PSID = (&raw mut (*ace).SidStart).cast();
            assert_eq!(std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize), me.as_slice());
        }
    }

    /// A pipe whose DACL leaves this user out cannot be opened by it: the DACL is what keeps
    /// other users from the app's pipe. Here it is made for SYSTEM alone, the one other user a
    /// test can name.
    #[test]
    fn a_pipe_for_another_user_refuses_this_one() {
        let path = test_path("other");
        let name = pipe_name(&path).unwrap();
        let _theirs = create_instance(&name, true, &Descriptor::from_sddl("D:P(A;;GA;;;SY)").unwrap()).unwrap();
        assert_eq!(Listener::bind(&path).unwrap_err().kind(), io::ErrorKind::AddrInUse, "the name is taken");
        if kvero_testkit::skip_under_wine("Wine does not check a pipe's DACL when it is opened") {
            return;
        }
        assert_eq!(open(&name).err().map(|e| e.kind()), Some(io::ErrorKind::PermissionDenied));
        assert!(!socket_reachable(&path));
    }
}
