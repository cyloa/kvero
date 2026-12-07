//! The control socket through which `kvero mcp` (the bridge an MCP client starts) reaches the
//! running app (PLAN-MCP section 2): it takes connections from processes of the same user only.
//! Also the socket probes `kvero mcp --check-sandbox` runs, to see which local sockets a
//! sandboxed command can reach.
//!
//! What a system's sockets need lives in one module per system: `unix.rs`, a Unix socket in the
//! private runtime folder; `windows.rs`, a named pipe for the user alone, named after the path;
//! and `unsupported.rs` for other systems, which fails every call.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(not(any(unix, windows)))]
use unsupported as sys;

/// One connection on the control socket.
#[derive(Debug)]
pub struct ControlStream(sys::Stream);

impl ControlStream {
    /// A second handle on the same connection, for a reader and a writer on two threads.
    pub fn try_clone(&self) -> io::Result<ControlStream> {
        self.0.try_clone().map(ControlStream)
    }

    /// Ends the connection both ways, also for the other handles on it.
    pub fn shutdown(&self) {
        self.0.shutdown();
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(t)
    }
}

impl Read for ControlStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for ControlStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The listening socket. Dropping it removes the socket file (Unix) or the pipe (Windows).
#[derive(Debug)]
pub struct ControlListener {
    inner: sys::Listener,
    path: PathBuf,
}

impl ControlListener {
    /// Listens at `path`. On Unix its folder is made private (0700) first and the socket itself
    /// 0600; on Windows the pipe `path` stands for is made for this user alone, and no file is
    /// made. A socket left by a crashed app is replaced; one that another running app still
    /// answers on is left alone, and this fails with `AddrInUse`.
    pub fn bind(path: &Path) -> io::Result<ControlListener> {
        let inner = sys::Listener::bind(path)?;
        Ok(ControlListener { inner, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Waits for the next connection of a process of the same user. Connections of other users
    /// are closed at once and not returned.
    pub fn accept(&self) -> io::Result<ControlStream> {
        self.inner.accept().map(ControlStream)
    }
}

/// Connects to the app's control socket at `path`.
pub fn connect(path: &Path) -> io::Result<ControlStream> {
    sys::connect(path).map(ControlStream)
}

/// Whether a socket at `path` takes a connection from this process: what `--check-sandbox`
/// asks of the bus, the agent and the control socket. On Windows `path` is a pipe
/// (`\\.\pipe\…`), or a path that [`ControlListener::bind`] would map to one.
pub fn socket_reachable(path: &Path) -> bool {
    sys::socket_reachable(path)
}

/// As [`socket_reachable`], for a socket in Linux's abstract namespace (`unix:abstract=…` of a
/// D-Bus address). Never reachable on other systems, which have no such namespace.
pub fn abstract_socket_reachable(name: &str) -> bool {
    sys::abstract_socket_reachable(name)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// A socket file nobody listens on, as a crash leaves it. The socket is bound and closed
    /// without ever listening: a listener that was closed would still answer for as long as a
    /// process another test starts holds a copy of its descriptor, which under load is long
    /// enough to fail the check that follows.
    fn stale_socket(path: &Path) {
        // SAFETY: plain syscalls on a descriptor of our own; `addr` is a zeroed sockaddr_un
        // whose path, shorter than `sun_path`, keeps a terminating NUL.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0);
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            let bytes = path.as_os_str().as_bytes();
            assert!(bytes.len() < addr.sun_path.len());
            for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
                *d = *s as libc::c_char;
            }
            let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
            assert_eq!(libc::bind(fd, (&raw const addr).cast(), len), 0);
            libc::close(fd);
        }
    }

    /// A connection of the same user gets through, both ways; the socket is private, a stale
    /// one is replaced, a live one is not taken over, and the file goes with the listener.
    #[test]
    fn same_user_connects_and_the_socket_is_private() {
        let dir = std::env::temp_dir().join(format!("kvero-platform-control-{}", std::process::id()));
        let path = dir.join("run").join("control.sock");
        // A crash leaves the socket file behind, with nobody listening; the next start takes
        // its place.
        crate::paths::create_private_dir(path.parent().unwrap()).unwrap();
        stale_socket(&path);
        assert!(path.exists() && !socket_reachable(&path));
        let l = ControlListener::bind(&path).unwrap();
        assert_eq!(crate::paths::mode(&path), Some(0o600));
        assert_eq!(crate::paths::mode(path.parent().unwrap()), Some(0o700));
        let p = path.clone();
        let client = std::thread::spawn(move || {
            let mut c = connect(&p).unwrap();
            c.write_all(b"hello\n").unwrap();
            let mut back = [0u8; 3];
            c.read_exact(&mut back).unwrap();
            back
        });
        let mut s = l.accept().unwrap();
        let mut got = [0u8; 6];
        s.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello\n");
        s.write_all(b"ok\n").unwrap();
        assert_eq!(&client.join().unwrap(), b"ok\n");
        assert!(socket_reachable(&path));
        assert_eq!(ControlListener::bind(&path).unwrap_err().kind(), io::ErrorKind::AddrInUse, "another app serves");
        drop(s);
        drop(l);
        assert!(!path.exists());
        assert!(!socket_reachable(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the app relies on of a connection, the same on every system: both ways at once on two
/// threads, a read timeout, a shutdown that wakes a reader on another thread, and one client
/// after another on a listener.
#[cfg(all(test, any(unix, windows)))]
mod behaviour {
    use super::*;
    use std::time::Instant;

    /// A socket path of its own for each test.
    fn path(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!("kvero-control-{test}-{}", std::process::id())).join("control.sock")
    }

    /// A listener with one connection: the app's end and the client's.
    fn pair(test: &str) -> (ControlListener, ControlStream, ControlStream) {
        let p = path(test);
        let l = ControlListener::bind(&p).unwrap();
        let client = std::thread::spawn(move || connect(&p).unwrap());
        let server = l.accept().unwrap();
        (l, server, client.join().unwrap())
    }

    /// One read, whatever it gets: its byte count.
    fn read_once(s: &ControlStream) -> usize {
        s.try_clone().unwrap().read(&mut [0u8; 16]).unwrap()
    }

    /// A connection of the same user gets through, both ways; a live listener is not taken
    /// over; the socket goes with the listener.
    #[test]
    fn same_user_connects_and_a_live_socket_is_kept() {
        let p = path("live");
        let l = ControlListener::bind(&p).unwrap();
        let q = p.clone();
        let client = std::thread::spawn(move || connect(&q).unwrap());
        let mut s = l.accept().unwrap();
        let mut c = client.join().unwrap();
        c.write_all(b"hello\n").unwrap();
        let mut got = [0u8; 6];
        s.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello\n");
        s.write_all(b"ok\n").unwrap();
        let mut back = [0u8; 3];
        c.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ok\n");
        assert!(socket_reachable(&p));
        assert_eq!(ControlListener::bind(&p).unwrap_err().kind(), io::ErrorKind::AddrInUse, "another app serves");
        drop((s, c, l));
        assert!(!socket_reachable(&p));
        assert!(connect(&p).is_err());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// A shutdown on one thread wakes a read blocked on another, through a clone; the other end
    /// reads the end of the connection, though it holds a clone too.
    #[test]
    fn shutdown_wakes_a_blocked_reader() {
        let (_l, s, c) = pair("shutdown");
        let mut reader = s.try_clone().unwrap();
        let blocked = std::thread::spawn(move || reader.read(&mut [0u8; 16]).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        s.shutdown();
        assert_eq!(blocked.join().unwrap(), 0, "the reader sees the end");
        assert!(t.elapsed() < Duration::from_secs(5));
        let _clone = c.try_clone().unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_once(&c), 0, "the client sees the end");
        let mut w = c;
        assert!(w.write_all(b"late\n").and_then(|()| w.write_all(&[0u8; 256 * 1024])).is_err(), "nobody reads any more");
    }

    /// The client's shutdown ends the connection for the app, as the bridge's does when it
    /// starts over.
    #[test]
    fn a_client_shutdown_reaches_the_server() {
        let (_l, s, c) = pair("client-shutdown");
        let _keep = c.try_clone().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.shutdown();
        assert_eq!(read_once(&s), 0);
    }

    /// A read waits at most the timeout, then fails; the connection still works after it. A
    /// signal to the process cuts a wait short on Unix (`EINTR`, seen with the suite on a loaded
    /// machine), which a reader takes as a reason to read again, as `BufRead` does.
    #[test]
    fn reads_time_out() {
        let (_l, mut s, mut c) = pair("timeout");
        s.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let t = Instant::now();
        let e = loop {
            match s.read(&mut [0u8; 4]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => break r.unwrap_err(),
            }
        };
        assert!(matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{e:?}");
        assert!(t.elapsed() >= Duration::from_millis(150) && t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        c.write_all(b"x").unwrap();
        let mut b = [0u8; 1];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"x");
        assert_eq!(s.set_read_timeout(Some(Duration::ZERO)).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    /// Reading on one thread while writing on another, more than the buffers hold: a bridge's
    /// reader and writer.
    #[test]
    fn both_ways_at_once() {
        let (_l, s, c) = pair("both");
        let (mut s_in, mut s_out) = (s.try_clone().unwrap(), s);
        let (mut c_in, mut c_out) = (c.try_clone().unwrap(), c);
        let up = std::thread::spawn(move || c_out.write_all(&[7u8; 1024 * 1024]).unwrap());
        let down = std::thread::spawn(move || s_out.write_all(&[9u8; 300 * 1024]).unwrap());
        let mut got = vec![0u8; 1024 * 1024];
        s_in.read_exact(&mut got).unwrap();
        assert!(got.iter().all(|b| *b == 7));
        let mut back = vec![0u8; 300 * 1024];
        c_in.read_exact(&mut back).unwrap();
        assert!(back.iter().all(|b| *b == 9));
        up.join().unwrap();
        down.join().unwrap();
    }

    /// The listener serves one client after another, as the app's accept loop does, each with
    /// a connection of its own; clients that come at once all get through.
    #[test]
    fn clients_one_after_another() {
        let p = path("many");
        let l = ControlListener::bind(&p).unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..8 {
                let mut s = l.accept().unwrap();
                std::thread::spawn(move || {
                    let mut b = [0u8; 1];
                    s.read_exact(&mut b).unwrap();
                    s.write_all(&b).unwrap();
                });
            }
            l
        });
        let clients: Vec<_> = (0..8u8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || {
                    let mut c = connect(&p).unwrap();
                    c.write_all(&[i]).unwrap();
                    let mut b = [0u8; 1];
                    c.read_exact(&mut b).unwrap();
                    assert_eq!(b[0], i);
                })
            })
            .collect();
        for c in clients {
            c.join().unwrap();
        }
        drop(server.join().unwrap());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
