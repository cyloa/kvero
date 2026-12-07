//! TCP connections straight to a database server (no SSH): the socket options that let the system
//! notice a network that died under the connection although nothing closed it. A VPN that drops,
//! a laptop that wakes up on another network, or a firewall that forgets an idle connection send
//! no reset, and the drivers would wait for an answer for good. Through SSH the SSH layer's own
//! keepalives do this.
//!
//! Keepalive probes come from the system, not from this program, so they cost no wake-up of its
//! threads.

use std::io;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

/// How long a connection may be quiet before the system asks the other end whether it is still
/// there. A query that runs for an hour is quiet too; its server's system answers for it.
const IDLE: Duration = Duration::from_secs(30);
/// How far apart the questions are.
const INTERVAL: Duration = Duration::from_secs(10);
/// How many may go unanswered before the connection is given up.
const PROBES: u32 = 3;

/// Lets the system give up a TCP connection whose other end no longer answers: after about a
/// minute of keepalive probes going unanswered on a quiet connection, and, where the system can
/// (Linux), after a minute of sent data going unacknowledged, as when a query is sent just after
/// the network died. The connection then fails with an error, as one the server closed would.
pub fn keep_alive<'s, S>(socket: &'s S) -> io::Result<()>
where
    SockRef<'s>: From<&'s S>,
{
    let socket = SockRef::from(socket);
    let probes = TcpKeepalive::new().with_time(IDLE);
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd", target_os = "windows"))]
    let probes = probes.with_interval(INTERVAL).with_retries(PROBES);
    socket.set_tcp_keepalive(&probes)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(IDLE + INTERVAL * PROBES))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    /// A connection given [`keep_alive`] has the system's keepalive on, with its times, and on
    /// Linux the limit for unacknowledged data. Windows sets the times through a call that
    /// cannot read them back, so there only the keepalive itself is seen.
    #[test]
    fn a_connection_gets_the_keepalive_options() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        keep_alive(&stream).unwrap();
        let s = SockRef::from(&stream);
        assert!(s.keepalive().unwrap());
        #[cfg(not(windows))]
        assert_eq!(s.tcp_keepalive_time().unwrap(), IDLE);
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"))]
        {
            assert_eq!(s.tcp_keepalive_interval().unwrap(), INTERVAL);
            assert_eq!(s.tcp_keepalive_retries().unwrap(), PROBES);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert_eq!(s.tcp_user_timeout().unwrap(), Some(Duration::from_secs(60)));
    }
}
