//! The control socket on Unix: a socket file, and the kernel's word for which user the process
//! at the other end runs as.

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug)]
pub(super) struct Stream(UnixStream);

impl Stream {
    pub(super) fn try_clone(&self) -> io::Result<Stream> {
        Ok(Stream(self.0.try_clone()?))
    }

    pub(super) fn shutdown(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }

    pub(super) fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(t)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The listening socket and its file, which goes with it.
#[derive(Debug)]
pub(super) struct Listener(UnixListener, PathBuf);

impl Listener {
    /// Binds the socket file at `path`, in a folder made private (0700) first, the socket
    /// itself 0600. A file left by a crashed app is replaced; one that another running app
    /// still answers on is left alone, and this fails with `AddrInUse`.
    pub(super) fn bind(path: &Path) -> io::Result<Listener> {
        if let Some(dir) = path.parent() {
            crate::paths::create_private_dir(dir)?;
        }
        let inner = match UnixListener::bind(path) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if UnixStream::connect(path).is_ok() {
                    return Err(io::Error::new(io::ErrorKind::AddrInUse, "another Kvero already serves MCP clients"));
                }
                std::fs::remove_file(path)?;
                UnixListener::bind(path)?
            }
            Err(e) => return Err(e),
        };
        let l = Listener(inner, path.to_path_buf());
        crate::paths::make_private(path)?;
        Ok(l)
    }

    /// The next connection of a process of the same user; those of other users are closed.
    pub(super) fn accept(&self) -> io::Result<Stream> {
        loop {
            let (s, _) = self.0.accept()?;
            if same_user(&s) {
                return Ok(Stream(s));
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.1);
    }
}

pub(super) fn connect(path: &Path) -> io::Result<Stream> {
    Ok(Stream(UnixStream::connect(path)?))
}

/// Whether the peer of `s` runs as this process's user, by the kernel's credentials of the
/// connection (`SO_PEERCRED`), which the peer cannot forge.
#[cfg(target_os = "linux")]
fn same_user(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for the size given; the fd is the open socket's.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
    // SAFETY: getuid cannot fail.
    r == 0 && cred.uid == unsafe { libc::getuid() }
}

/// As on Linux, through `getpeereid`, which the BSDs and macOS have in place of `SO_PEERCRED`.
#[cfg(not(target_os = "linux"))]
fn same_user(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut uid: libc::uid_t = u32::MAX;
    let mut gid: libc::gid_t = u32::MAX;
    // SAFETY: both out-pointers are valid; the fd is the open socket's.
    let r = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
    // SAFETY: getuid cannot fail.
    r == 0 && uid == unsafe { libc::getuid() }
}

pub(super) fn socket_reachable(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

#[cfg(target_os = "linux")]
pub(super) fn abstract_socket_reachable(name: &str) -> bool {
    use std::os::linux::net::SocketAddrExt;
    match std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()) {
        Ok(addr) => UnixStream::connect_addr(&addr).is_ok(),
        Err(_) => false,
    }
}

/// Only Linux has the abstract namespace.
#[cfg(not(target_os = "linux"))]
pub(super) fn abstract_socket_reachable(_name: &str) -> bool {
    false
}
