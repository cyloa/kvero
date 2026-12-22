//! One authenticated russh session: connecting over a byte stream (a TCP socket, or a jump
//! host's channel for a nested session), checking the host key ([`host_key`]), logging in
//! ([`auth`], with key files in [`key_file`]), and opening `direct-tcpip` channels.

mod auth;
mod host_key;
mod key_file;
#[cfg(test)]
mod test_server;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle, Msg};
use russh::{Channel, ChannelOpenFailure, Disconnect};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::profile::{self, Hop, SshEnv, SshOptions};
use crate::prompt::Prompter;
use crate::{Cause, SshError, Unreached};
use host_key::{Client, HandlerError};

/// The receive window of each channel: what the server may send on it before the reader takes
/// some out, and so the most an unread channel holds (a paused result, for example). The
/// window grows again as the data is read (see the `Kvero:` notes in `vendor/russh`), so a
/// channel nobody reads stops only its own sender, never the session or its other channels.
/// 2 MiB is OpenSSH's default as well; a channel read promptly always leaves the server at
/// least half of it, which keeps a link with 100 ms round trips at 10 MiB/s or more.
const CHANNEL_WINDOW: u32 = 2 * 1024 * 1024;

/// Room in a channel's queue, in messages. A data message carries at least one byte, so a
/// window's worth always fits and the session never waits for a reader; the rest is for
/// the few other messages (end of data, close, window changes).
const CHANNEL_QUEUE: usize = CHANNEL_WINDOW as usize + 1024;

/// A live session and what is needed to explain its failures.
pub(crate) struct Session {
    /// Shared with the tasks that open channels ([`Session::open_direct`]).
    handle: Arc<Handle<Client>>,
    /// Those tasks, while they wait for the server. Each holds a clone of the handle, and
    /// the connection lasts as long as any handle does, so the set stops them when the session
    /// is dropped: otherwise a dropped session stayed connected until the server answered,
    /// about two minutes for a firewalled target. A channel the server confirms after that
    /// goes away with the connection.
    opens: Mutex<JoinSet<()>>,
    /// Why the session ended, once it has.
    lost: Arc<Mutex<Option<String>>>,
    pub label: String,
}

impl Session {
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// Why the session ended, as the server or the network said, once it has.
    fn lost(&self) -> Option<String> {
        self.lost.lock().ok().and_then(|l| l.clone())
    }

    /// Why the session ended, for streams that find it gone.
    pub fn lost_reason(&self) -> String {
        self.lost().unwrap_or_else(|| "the connection was closed".to_owned())
    }

    pub async fn close(&self) {
        let _ = self.handle.disconnect(Disconnect::ByApplication, "", "en").await;
    }

    /// Opens a `direct-tcpip` channel to `host:port` as seen from the SSH host.
    pub async fn open_direct(&self, host: &str, port: u16, timeout: Duration) -> Result<Channel<Msg>, SshError> {
        let target = format!("{}:{port}", profile::bracketed(host));
        // The SSH host could not connect to the target, or the target did not answer: an
        // allow list in front of it may be what stopped it.
        let err = |reason: String, reached: bool| SshError::Channel {
            ssh_host: self.label.clone(),
            target: target.clone(),
            reason,
            unreached: (!reached).then_some(Unreached::Target),
        };
        // The open runs as a task of its own, and opens do not wait for each other: one
        // that the SSH host is slow to answer (a firewalled target) holds up no other. Each
        // gets its own answer, the server's text for a refusal included. When the wait here
        // runs out first, the task stays to close the channel should the server confirm it
        // after all; otherwise the server would keep it, and its connection to the target,
        // until the session ends. The task ends with the session (see `opens`).
        let (tx, rx) = oneshot::channel();
        let handle = self.handle.clone();
        let to = host.to_owned();
        {
            let mut opens = self.opens.lock().unwrap_or_else(|p| p.into_inner());
            // The opens that have ended are let go of here.
            while opens.try_join_next().is_some() {}
            opens.spawn(async move {
                let r = handle.channel_open_direct_tcpip(to, u32::from(port), "127.0.0.1", 0).await;
                if let Err(Ok(late)) = tx.send(r) {
                    let _ = late.close().await;
                }
            });
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(ch))) => Ok(ch),
            Ok(Ok(Err(russh::Error::ChannelOpenRefused(kind, text)))) => Err(err(open_failure_text(&kind, &text), !connect_failed(&kind))),
            Ok(Ok(Err(russh::Error::ChannelOpenFailure(kind)))) => Err(err(open_failure_text(&kind, ""), !connect_failed(&kind))),
            Ok(Ok(Err(e))) if self.is_closed() => {
                Err(SshError::session(&self.label, format!("lost while opening a channel: {}", self.lost().unwrap_or_else(|| e.to_string()))))
            }
            Ok(Ok(Err(e))) => Err(err(e.to_string(), true)),
            // The task ended without an answer: the runtime is shutting down.
            Ok(Err(_)) => Err(SshError::session(&self.label, "lost while opening a channel")),
            Err(_) => Err(err(format!("the SSH host did not answer within {} s (is the address reachable from it?)", timeout.as_secs()), false)),
        }
    }
}

/// Whether the SSH host refused a channel because it could not connect to the target.
fn connect_failed(kind: &ChannelOpenFailure) -> bool {
    matches!(kind, ChannelOpenFailure::ConnectFailed)
}

fn open_failure_text(kind: &ChannelOpenFailure, text: &str) -> String {
    let code = match kind {
        ChannelOpenFailure::ConnectFailed => "connect failed",
        ChannelOpenFailure::AdministrativelyProhibited => "administratively prohibited (does the SSH server allow TCP forwarding?)",
        ChannelOpenFailure::UnknownChannelType => "unknown channel type",
        ChannelOpenFailure::ResourceShortage => "resource shortage",
        ChannelOpenFailure::Other { .. } => "refused",
    };
    if text.is_empty() { code.to_owned() } else { format!("{code}: {text}") }
}

/// A short text for a russh error in a user-facing message.
fn describe(e: &russh::Error) -> String {
    match e {
        russh::Error::KeepaliveTimeout => "the server stopped answering keepalives".to_owned(),
        russh::Error::InactivityTimeout => "inactivity timeout".to_owned(),
        russh::Error::IO(io) => describe_io(io),
        russh::Error::Disconnect | russh::Error::HUP => "the connection was closed".to_owned(),
        other => other.to_string(),
    }
}

/// The connection to the SSH server failed underneath the session. The usual cases get a
/// sentence instead of the bare system text ("early eof" for a socket that simply closed).
fn describe_io(io: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match io.kind() {
        ErrorKind::UnexpectedEof => "the connection to the SSH server closed without a word \
                                     from the server (it was stopped or restarted, or the \
                                     network in between dropped the connection)"
            .to_owned(),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe => {
            format!(
                "the connection to the SSH server was cut off ({io}); the server or the network \
                 in between dropped it"
            )
        }
        ErrorKind::TimedOut => "the network to the SSH server stopped answering (timed out)".to_owned(),
        _ => format!("the connection to the SSH server failed: {io}"),
    }
}

/// Connects over `stream` and logs in: `stream` is a TCP connection to the SSH host
/// ([`tcp_connect`]), or the jump host's channel for a nested session.
pub(crate) async fn connect(env: &SshEnv, opts: &SshOptions, prompter: Arc<dyn Prompter>, hop: &Hop, stream: Box<dyn Transport>) -> Result<Session, SshError> {
    let lost = Arc::new(Mutex::new(None));
    let prompting = Arc::new(AtomicBool::new(false));
    let client = Client::new(hop, env.trust_record.clone(), prompter.clone(), prompting.clone(), lost.clone());
    let config = Arc::new(client::Config {
        keepalive_interval: Some(opts.keepalive),
        keepalive_max: 3,
        inactivity_timeout: None,
        nodelay: true,
        window_size: CHANNEL_WINDOW,
        channel_buffer_size: CHANNEL_QUEUE,
        preferred: russh::Preferred { key: client.key_order().into(), host_key_certificates: client.certificate_order().into(), ..Default::default() },
        ..Default::default()
    });
    let session_err = |reason: String| SshError::session(&hop.label, reason);

    let handshake = client::connect_stream(config, stream, client);
    tokio::pin!(handshake);
    let mut deadline = tokio::time::Instant::now() + opts.connect_timeout;
    let mut handle = loop {
        tokio::select! {
            r = &mut handshake => break r.map_err(|e| match e {
                HandlerError::Ssh(e) => e,
                HandlerError::Russh(e) => session_err(format!("handshake failed: {}", describe(&e))),
            })?,
            () = tokio::time::sleep_until(deadline) => {
                if prompting.load(Ordering::SeqCst) {
                    deadline = tokio::time::Instant::now() + opts.connect_timeout;
                } else {
                    return Err(session_err(format!(
                        "no SSH handshake within {} s (is this an SSH server?)",
                        opts.connect_timeout.as_secs()
                    )));
                }
            }
        }
    };

    // The prompter hears where the login starts and how it ended, so that a secret it keeps
    // goes in only once this hop let the user in; a hop after it may still refuse.
    let target = hop.target();
    prompter.login_started(&target);
    let login = auth::authenticate(&mut handle, env, &prompter, hop).await;
    prompter.login_ended(&target, login.is_ok()).await;
    login?;
    Ok(Session { handle: Arc::new(handle), opens: Mutex::new(JoinSet::new()), lost, label: hop.label.clone() })
}

/// A byte stream an SSH session can run over: a TCP socket or a jump host's channel.
pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Transport for T {}

/// Resolves and connects to the SSH host of `profile`, keeping DNS and TCP failures apart.
pub(crate) async fn tcp_connect(profile: &str, host: &str, port: u16, timeout: Duration) -> Result<TcpStream, SshError> {
    let dns_err = |reason: String| SshError::Dns { host: host.to_owned(), reason };
    let addrs: Vec<_> = match tokio::time::timeout(timeout, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(a)) => a.collect(),
        Ok(Err(e)) => return Err(dns_err(e.to_string())),
        Err(_) => return Err(dns_err(format!("no answer within {} s", timeout.as_secs()))),
    };
    if addrs.is_empty() {
        return Err(dns_err("no addresses".to_owned()));
    }
    let mut last = String::new();
    let mut cause = None;
    for a in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Ok(Err(e)) => (last, cause) = (format!("{a}: {e}"), Cause::of(e.kind())),
            Err(_) => (last, cause) = (format!("{a}: no answer within {} s", timeout.as_secs()), Some(Cause::NoAnswer)),
        }
    }
    Err(SshError::Tcp { host: host.to_owned(), port, reason: last, profile: profile.to_owned(), cause })
}

#[cfg(test)]
mod tests {
    use super::test_server::*;
    use super::*;

    /// B40: an open the SSH host is slow to answer holds up no other open on the session,
    /// and a refused open still gets the server's own text.
    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_channel_open_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let session = login(stored_password("right"), Answers::new(None, None), dir.path()).await;
        let session = Arc::new(opened(session));
        let slow = tokio::spawn({
            let s = session.clone();
            async move { s.open_direct("slow", 5432, Duration::from_secs(10)).await.map(drop) }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        assert!(session.open_direct("fast", 5432, Duration::from_secs(10)).await.is_ok());
        assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
        let e = session.open_direct("refused", 1, Duration::from_secs(10)).await.err().unwrap();
        assert!(e.to_string().contains("connect failed: Connection refused"), "{e}");
        assert!(!slow.is_finished());
        assert!(slow.await.unwrap().is_ok());
    }

    /// B41: an open that timed out here but that the server confirms later is closed, so the
    /// server does not keep the channel (and its connection to the target).
    #[tokio::test(flavor = "current_thread")]
    async fn a_late_channel_confirmation_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let server = TestServer::default();
        let closed = server.closed.clone();
        let session = connect_to(server, &test_env(dir.path()), &test_hop(stored_password("right")), Answers::new(None, None)).await;
        let session = opened(session);
        let e = session.open_direct("late", 5432, Duration::from_millis(100)).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Channel, "{e}");
        for _ in 0..100 {
            if !closed.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(closed.lock().unwrap().len(), 1, "the late channel was not closed");
        assert!(!session.is_closed());
    }

    /// R14: a session dropped without `close()` (after a profile change) while an open still
    /// waits for the server ends its connection at once. Before, the open's task kept the
    /// connection until the server answered, about two minutes for a firewalled target.
    #[tokio::test(flavor = "current_thread")]
    async fn a_dropped_session_ends_with_an_open_pending() {
        let dir = tempfile::tempdir().unwrap();
        let server = TestServer::default();
        let ended = server.ended.clone();
        let session = connect_to(server, &test_env(dir.path()), &test_hop(stored_password("right")), Answers::new(None, None)).await;
        let session = opened(session);
        let e = session.open_direct("hang", 5432, Duration::from_millis(100)).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Channel, "{e}");
        // An open whose caller gave up waiting, too.
        let gave_up = tokio::time::timeout(Duration::from_millis(50), session.open_direct("hang", 5433, Duration::from_secs(60))).await;
        assert!(gave_up.is_err());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!ended.load(Ordering::SeqCst));
        drop(session);
        for _ in 0..100 {
            if ended.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ended.load(Ordering::SeqCst), "the connection outlived the dropped session");
    }

    #[test]
    fn a_closed_connection_reads_as_a_sentence() {
        let e = russh::Error::IO(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "early eof"));
        let t = describe(&e);
        assert!(t.contains("closed without a word"), "{t}");
        assert!(!t.contains("early eof"), "{t}");
        let e = russh::Error::IO(std::io::ErrorKind::ConnectionReset.into());
        assert!(describe(&e).contains("cut off"), "{}", describe(&e));
    }
}
