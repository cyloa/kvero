//! The SQL Server Browser: the service on a SQL Server host that says on which TCP port a named
//! instance (`host\INSTANCE`) listens, asked over UDP port 1434 ([MS-SQLR]). A connection to an
//! instance without a port asks it first, as Microsoft's clients do.
//!
//! The Browser answers over UDP, which SSH does not forward: behind SSH the profile gives the
//! instance's port instead. Its answer is not authenticated; it only picks the port on the same
//! host, and the server is still asked to confirm the instance in the prelogin.
//!
//! [MS-SQLR]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-sqlr

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use kvero_core::driver::{DbError, Stage};
use tokio::net::UdpSocket;

/// The Browser's UDP port.
pub(super) const BROWSER_PORT: u16 = 1434;

/// `CLNT_UCAST_INST`: the request for one instance, its name following, ended by a zero.
const CLNT_UCAST_INST: u8 = 0x04;

/// `SVR_RESP`: the first byte of an answer, before its two byte length.
const SVR_RESP: u8 = 0x05;

/// How long each request waits for the answer. A lost datagram is sent again once; the
/// Browser does not answer at all for an instance it does not know.
const WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

/// What the Browser said of the instance.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Port(u16),
    /// The instance exists, but TCP/IP is turned off for it.
    NoTcp,
    /// The answer is about other instances only, or not an answer.
    Unknown,
}

/// The TCP port of `instance` on `host`, asking the Browser at `browser_port` (1434 but in
/// tests). Each address of the name is asked in turn until one answers.
pub(super) async fn instance_port(host: &str, browser_port: u16, instance: &str) -> Result<u16, DbError> {
    let addrs: Vec<SocketAddr> =
        tokio::net::lookup_host((host, browser_port)).await.map_err(|e| DbError::new(Stage::Dns, format!("cannot resolve {host}: {e}")))?.collect();
    let mut refused = false;
    for addr in addrs {
        match ask(addr, instance).await {
            Ok(Some(reply)) => {
                return match found(&reply, instance) {
                    Found::Port(port) => Ok(port),
                    Found::NoTcp => Err(DbError::new(
                        Stage::Tcp,
                        format!(
                            "instance {instance} on {host} does not accept TCP connections: TCP/IP is turned off for it in the SQL Server Configuration Manager"
                        ),
                    )),
                    Found::Unknown => Err(unknown(host, instance)),
                };
            }
            Ok(None) => {}
            // A refusal (ICMP port unreachable) reads as ConnectionRefused on Unix, and on
            // Windows as ConnectionReset (WSAECONNRESET), which a UDP socket has no other cause
            // for.
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => refused = true,
            Err(e) => return Err(DbError::new(Stage::Tcp, format!("asking the SQL Server Browser on {host}: {e}"))),
        }
    }
    if refused {
        return Err(DbError::new(
            Stage::Tcp,
            format!(
                "the SQL Server Browser does not run on {host} (UDP port {browser_port} refused), so the port of instance {instance} is not known: give the port"
            ),
        ));
    }
    Err(unknown(host, instance))
}

fn unknown(host: &str, instance: &str) -> DbError {
    DbError::new(
        Stage::Tcp,
        format!(
            "the SQL Server Browser on {host} did not give a port for instance {instance}: the instance may not exist, or the Browser is stopped or a firewall blocks UDP port 1434. Giving the instance's port avoids asking it"
        ),
    )
}

/// Sends the request for `instance` to `addr`; the answer, or `None` when none came. The socket
/// is connected, so only an answer from `addr` is read, and a refusal (ICMP port unreachable)
/// comes back as an error.
async fn ask(addr: SocketAddr, instance: &str) -> io::Result<Option<Vec<u8>>> {
    let local: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { (std::net::Ipv6Addr::UNSPECIFIED, 0).into() };
    let socket = UdpSocket::bind(local).await?;
    socket.connect(addr).await?;
    let request = request(instance);
    let mut buf = vec![0u8; 4096];
    for wait in WAITS {
        socket.send(&request).await?;
        if let Ok(read) = tokio::time::timeout(wait, socket.recv(&mut buf)).await {
            let n = read?;
            return Ok(Some(buf[..n].to_vec()));
        }
    }
    Ok(None)
}

fn request(instance: &str) -> Vec<u8> {
    let mut r = Vec::with_capacity(instance.len() + 2);
    r.push(CLNT_UCAST_INST);
    r.extend_from_slice(instance.as_bytes());
    r.push(0);
    r
}

/// Reads the Browser's answer: `SVR_RESP`, a two byte length, then records like
/// `ServerName;DB1;InstanceName;SALES;IsClustered;No;Version;10.50.1600.1;tcp;50000;;`, key and
/// value pairs ended by `;;`.
fn found(reply: &[u8], instance: &str) -> Found {
    if reply.len() < 3 || reply[0] != SVR_RESP {
        return Found::Unknown;
    }
    let len = usize::from(u16::from_le_bytes([reply[1], reply[2]]));
    let data = String::from_utf8_lossy(&reply[3..reply.len().min(3 + len)]);
    for record in data.split(";;") {
        let parts: Vec<&str> = record.split(';').collect();
        let value = |key: &str| parts.chunks(2).find(|kv| kv.len() == 2 && kv[0].eq_ignore_ascii_case(key)).map(|kv| kv[1]);
        if !value("InstanceName").is_some_and(|n| n.eq_ignore_ascii_case(instance)) {
            continue;
        }
        return match value("tcp").map(|p| p.trim().parse::<u16>()) {
            Some(Ok(port)) if port > 0 => Found::Port(port),
            Some(_) => Found::Unknown,
            None => Found::NoTcp,
        };
    }
    Found::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(data: &str) -> Vec<u8> {
        let mut r = vec![SVR_RESP];
        r.extend_from_slice(&u16::try_from(data.len()).unwrap().to_le_bytes());
        r.extend_from_slice(data.as_bytes());
        r
    }

    /// The instance is found by name whatever its case, also among several; one without `tcp`
    /// has TCP turned off; anything else is no answer for it.
    #[test]
    fn reading_the_answer() {
        let one = reply("ServerName;DB1;InstanceName;PHOTODATABASE;IsClustered;No;Version;10.50.1600.1;tcp;50000;;");
        assert_eq!(found(&one, "PhotoDatabase"), Found::Port(50000));
        let two = reply("ServerName;DB1;InstanceName;A;IsClustered;No;tcp;1500;;ServerName;DB1;InstanceName;B;IsClustered;No;np;\\\\DB1\\pipe\\x;tcp;1600;;");
        assert_eq!(found(&two, "b"), Found::Port(1600));
        assert_eq!(found(&two, "C"), Found::Unknown);
        let pipes = reply("ServerName;DB1;InstanceName;A;IsClustered;No;np;\\\\DB1\\pipe\\sql\\query;;");
        assert_eq!(found(&pipes, "A"), Found::NoTcp);
        assert_eq!(found(&reply("ServerName;DB1;InstanceName;A;tcp;x;;"), "A"), Found::Unknown);
        assert_eq!(found(&[SVR_RESP, 200], "A"), Found::Unknown, "a short answer");
        assert_eq!(found(&reply("ServerName;DB1;InstanceName;A;tcp;1500;;")[..10], "A"), Found::Unknown, "cut off");
        assert_eq!(request("SALES"), b"\x04SALES\x00");
    }

    /// A Browser on a local port: the request it gets is answered with the port; a lost first
    /// datagram is sent again; an instance it is silent about, and a port nothing listens on,
    /// say so.
    #[tokio::test]
    async fn asking_a_browser() {
        let browser = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = browser.local_addr().unwrap().port();
        let serve = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let mut asked = Vec::new();
            for _ in 0..4 {
                let (n, from) = browser.recv_from(&mut buf).await.unwrap();
                asked.push(buf[..n].to_vec());
                match asked.len() {
                    // The first request goes unanswered, as if lost.
                    1 => {}
                    2 => drop(browser.send_to(&reply("ServerName;H;InstanceName;SALES;IsClustered;No;tcp;50000;;"), from).await),
                    // Unknown instances: the Browser is silent.
                    _ => {}
                }
            }
            asked
        });
        assert_eq!(instance_port("127.0.0.1", port, "SALES").await.unwrap(), 50000);
        let e = instance_port("127.0.0.1", port, "NOPE").await.unwrap_err();
        assert!(e.message.contains("did not give a port for instance NOPE"), "{}", e.message);
        assert_eq!(serve.await.unwrap(), [request("SALES"), request("SALES"), request("NOPE"), request("NOPE")]);

        if kvero_testkit::skip_under_wine("a UDP datagram to a closed port is not refused there") {
            return;
        }
        let closed = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let free = closed.local_addr().unwrap().port();
        drop(closed);
        let e = instance_port("127.0.0.1", free, "SALES").await.unwrap_err();
        assert!(e.message.contains("does not run on 127.0.0.1"), "{}", e.message);
    }
}
