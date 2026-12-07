//! Watching PostgreSQL's protocol as it goes by, and TLS under it.
//!
//! The simple-query API of `tokio-postgres` keeps only column names, but the server's
//! RowDescription message carries each column's type id. [`Sniff`] wraps the byte stream and reads
//! those ids (and the transaction status of every ReadyForQuery, the command tags and the
//! ParameterStatus values) as the bytes go by, without changing them, so no second round trip
//! (`prepare`) is needed. Under TLS it watches the plain messages one layer up ([`PgTls`]).
//!
//! Only a run reads the column types and command tags back, so the watcher keeps them only while
//! one is under way ([`Recording`]): what the driver asks on its own (a prepare, a catalog query,
//! the session's settings) leaves nothing behind that the next run could take for its own. The
//! server's notices are passed on by the same rule, and the login's besides ([`Listening`]).

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, TlsConnect};

/// What [`Sniff`] saw in the server's messages.
#[derive(Debug, Default)]
pub(super) struct Observed {
    /// Type id and type modifier of each column, one entry per RowDescription of the run under
    /// way that it has not read yet.
    pub(super) descriptions: VecDeque<Vec<(u32, i32)>>,
    /// Command tags (`INSERT 0 3`, `CREATE TABLE`), one per CommandComplete or empty query of the
    /// run under way that it has not read yet.
    pub(super) tags: VecDeque<String>,
    /// The transaction status byte of the last ReadyForQuery: `I`, `T` or `E`.
    pub(super) status: u8,
    /// ParameterStatus values: `server_version`, `TimeZone`, …
    pub(super) params: HashMap<String, String>,
    pub(super) tls: bool,
    /// Whose messages go by now, which decides what of them is kept.
    pub(super) listening: Listening,
}

/// Whose messages go by on the session. The transaction status and the ParameterStatus values
/// are kept whoever's they are; the rest only as said here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Listening {
    /// The login, and the questions the connect asks before it hands the session over (its types
    /// and settings). The server's notices are passed on for the first run to show, as nothing
    /// else would: a warning about the database's collation version, a login event trigger's.
    #[default]
    Login,
    /// A request of the driver's own: a prepare, a catalog query, the session's settings after a
    /// run, a read in the user's transaction. Nothing of it is the user's, so nothing is kept.
    Own,
    /// A run or a copy ([`Recording`]): its column types, command tags and notices are kept for
    /// it to read.
    Run,
}

impl Observed {
    /// Whether a notice the server sends now is passed on, to be shown with a run's output: one
    /// of the run's or of the login's, not one that a request of the driver's own raised (a
    /// prepare's warning about a backslash in a string, the log line of a catalog query under the
    /// user's `log_statement`).
    pub(super) fn keeps_notices(&self) -> bool {
        self.listening != Listening::Own
    }

    /// The connect has handed the session over: from now on only a run's messages are kept.
    pub(super) fn handed_over(&mut self) {
        self.listening = Listening::Own;
    }
}

pub(super) type Shared = Arc<Mutex<Observed>>;

pub(super) fn lock(s: &Shared) -> MutexGuard<'_, Observed> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// The watcher keeps what it sees for a run or a copy until this is dropped, however that ends:
/// with its result, an error, a cancel, or its future dropped where it was. Whatever the run did
/// not read back goes then too (the tag of a `COPY`), so the next run starts from nothing.
///
/// What goes by meanwhile is the run's alone. The driver sends one request at a time on the
/// session and reads it to its end, and what `tokio-postgres` sends by itself (the close of a
/// prepared statement) has no description or tag. A cancel goes over a connection of its own,
/// with a watcher of its own, and the schema session's queries over another session. A run that
/// fails reads the rest of its answer first, also one that `tokio-postgres` gives up on a message
/// it does not take (the CopyOutResponse of a `COPY … TO STDOUT`, after which the server still
/// sends the whole copy), so none of it can come during the next run.
pub(super) struct Recording(Shared);

impl Recording {
    pub(super) fn start(shared: &Shared) -> Recording {
        lock(shared).listening = Listening::Run;
        Recording(shared.clone())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let mut o = lock(&self.0);
        o.listening = Listening::Own;
        o.descriptions.clear();
        o.tags.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// The next byte is the answer to an SSLRequest: `S` (TLS follows, the bytes below are
    /// encrypted) or `N` (plain messages follow).
    SslReply,
    /// TLS runs over this stream; the plain messages are watched one layer up.
    Passive,
    /// Plain protocol messages.
    Framing,
}

/// A stream wrapper that reads the backend messages passing through it, without changing them.
pub(super) struct Sniff<S> {
    inner: S,
    shared: Shared,
    mode: Mode,
    head: [u8; 5],
    head_len: usize,
    left: usize,
    kind: u8,
    body: Vec<u8>,
}

impl<S> Sniff<S> {
    pub(super) fn new(inner: S, shared: Shared, mode: Mode) -> Sniff<S> {
        Sniff { inner, shared, mode, head: [0; 5], head_len: 0, left: 0, kind: 0, body: Vec::new() }
    }

    fn feed(&mut self, mut data: &[u8]) {
        loop {
            match self.mode {
                Mode::Passive => return,
                Mode::SslReply => {
                    let Some((&first, rest)) = data.split_first() else { return };
                    if first == b'S' {
                        self.mode = Mode::Passive;
                        return;
                    }
                    self.mode = Mode::Framing;
                    data = rest;
                }
                Mode::Framing => {
                    if data.is_empty() {
                        return;
                    }
                    if self.head_len < 5 {
                        let n = (5 - self.head_len).min(data.len());
                        self.head[self.head_len..self.head_len + n].copy_from_slice(&data[..n]);
                        self.head_len += n;
                        data = &data[n..];
                        if self.head_len < 5 {
                            return;
                        }
                        self.kind = self.head[0];
                        let len = u32::from_be_bytes([self.head[1], self.head[2], self.head[3], self.head[4]]) as usize;
                        self.left = len.saturating_sub(4);
                        self.body.clear();
                        if self.left == 0 {
                            self.complete();
                        }
                        continue;
                    }
                    let n = self.left.min(data.len());
                    if matches!(self.kind, b'T' | b'Z' | b'C' | b'S') {
                        self.body.extend_from_slice(&data[..n]);
                    }
                    self.left -= n;
                    data = &data[n..];
                    if self.left == 0 {
                        self.complete();
                    }
                }
            }
        }
    }

    fn complete(&mut self) {
        self.head_len = 0;
        let body = std::mem::take(&mut self.body);
        let mut o = lock(&self.shared);
        let run = o.listening == Listening::Run;
        match self.kind {
            b'T' if run => o.descriptions.push_back(parse_row_description(&body)),
            b'Z' => o.status = body.first().copied().unwrap_or(b'I'),
            b'C' if run => o.tags.push_back(cstr(&body).0.to_string()),
            // EmptyQueryResponse: `tokio-postgres` reports it as a CommandComplete too.
            b'I' if run => o.tags.push_back(String::new()),
            b'S' => {
                let (name, rest) = cstr(&body);
                let (value, _) = cstr(rest);
                o.params.insert(name.to_string(), value.to_string());
            }
            _ => {}
        }
        drop(o);
        self.body = body;
        self.body.clear();
    }
}

/// A NUL-terminated string at the start of `b`, and what follows it.
fn cstr(b: &[u8]) -> (&str, &[u8]) {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = std::str::from_utf8(&b[..end]).unwrap_or("");
    (s, b.get(end + 1..).unwrap_or(&[]))
}

fn parse_row_description(body: &[u8]) -> Vec<(u32, i32)> {
    let mut out = Vec::new();
    if body.len() < 2 {
        return out;
    }
    let n = i16::from_be_bytes([body[0], body[1]]).max(0) as usize;
    let mut rest = &body[2..];
    for _ in 0..n {
        let (_, after) = cstr(rest);
        if after.len() < 18 {
            break;
        }
        let oid = u32::from_be_bytes([after[6], after[7], after[8], after[9]]);
        let typmod = i32::from_be_bytes([after[12], after[13], after[14], after[15]]);
        out.push((oid, typmod));
        rest = &after[18..];
    }
    out
}

impl<S: AsyncRead + Unpin> AsyncRead for Sniff<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let r = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &r {
            this.feed(&buf.filled()[before..]);
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Sniff<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// The `tokio-postgres` TLS connector on top of `rustls`.
#[derive(Clone)]
pub(super) struct PgTls {
    pub(super) config: Option<Arc<ClientConfig>>,
    pub(super) name: Option<ServerName<'static>>,
    pub(super) shared: Shared,
}

impl<S> TlsConnect<S> for PgTls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = Sniff<tokio_rustls::client::TlsStream<S>>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Stream>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let (Some(config), Some(name)) = (self.config, self.name) else {
                return Err(io::Error::other("TLS is turned off for this connection"));
            };
            let tls = tokio_rustls::TlsConnector::from(config).connect(name, stream).await?;
            lock(&self.shared).tls = true;
            Ok(Sniff::new(tls, self.shared, Mode::Framing))
        })
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> tokio_postgres::tls::TlsStream for Sniff<tokio_rustls::client::TlsStream<S>> {
    /// No channel binding: SCRAM then authenticates without `-PLUS`, which `tokio-postgres`
    /// prefers but does not require.
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes backend messages as the server sends them.
    fn msg(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![kind];
        v.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        v.extend_from_slice(body);
        v
    }

    fn row_description(fields: &[(&str, u32, i32)]) -> Vec<u8> {
        let mut b = (fields.len() as i16).to_be_bytes().to_vec();
        for (name, oid, typmod) in fields {
            b.extend_from_slice(name.as_bytes());
            b.push(0);
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0i16.to_be_bytes());
            b.extend_from_slice(&oid.to_be_bytes());
            b.extend_from_slice(&(-1i16).to_be_bytes());
            b.extend_from_slice(&typmod.to_be_bytes());
            b.extend_from_slice(&0i16.to_be_bytes());
        }
        msg(b'T', &b)
    }

    #[test]
    fn sniff_reads_types_tags_and_status_in_any_split() {
        let mut stream = vec![b'N'];
        stream.extend(msg(b'S', b"server_version\x0017.2\x00"));
        stream.extend(msg(b'Z', b"I"));
        stream.extend(row_description(&[("id", 23, -1), ("name", 1043, 24), ("amount", 1700, (10 << 16 | 2) + 4)]));
        stream.extend(msg(b'D', b"\x00\x03whatever"));
        stream.extend(msg(b'C', b"SELECT 1\x00"));
        stream.extend(msg(b'I', b""));
        stream.extend(msg(b'Z', b"T"));
        for step in [1, 2, 3, 7, stream.len()] {
            let shared = Shared::default();
            let _run = Recording::start(&shared);
            let mut s = Sniff::new((), shared.clone(), Mode::SslReply);
            for part in stream.chunks(step) {
                s.feed(part);
            }
            let o = lock(&shared);
            assert_eq!(o.params.get("server_version").map(String::as_str), Some("17.2"), "step {step}");
            assert_eq!(o.descriptions, [vec![(23, -1), (1043, 24), (1700, (10 << 16 | 2) + 4)]]);
            assert_eq!(o.tags, ["SELECT 1", ""]);
            assert_eq!(o.status, b'T');
        }
    }

    /// One request's answer: a result of one column, its tag, and the transaction status.
    fn answer(oid: u32, tag: &[u8], status: &[u8]) -> Vec<u8> {
        let mut v = row_description(&[("x", oid, -1)]);
        v.extend(msg(b'D', b"\x00\x01\x00\x00\x00\x011"));
        v.extend(msg(b'C', tag));
        v.extend(msg(b'Z', status));
        v
    }

    /// The column types and tags of a request that is no run's (a prepare, a catalog query, the
    /// settings asked after a run) are not kept, so the run after it reads only its own; the
    /// transaction status and the server's parameters are kept from every message. A run's are
    /// kept while it is under way, and what it left unread goes with its end, also when it ends
    /// early (an error, a cancel, its future dropped).
    #[test]
    fn only_a_run_leaves_types_and_tags_and_only_for_itself() {
        let shared = Shared::default();
        let mut s = Sniff::new((), shared.clone(), Mode::Framing);
        // The login and the connect's own questions.
        s.feed(&msg(b'S', b"server_version\x0017.2\x00"));
        s.feed(&answer(26, b"SELECT 1\x00", b"I"));
        lock(&shared).handed_over();
        // Requests of the driver's own.
        s.feed(&answer(25, b"SELECT 1\x00", b"T"));
        s.feed(&msg(b'S', b"TimeZone\x00UTC\x00"));
        {
            let o = lock(&shared);
            assert!(o.descriptions.is_empty() && o.tags.is_empty(), "{o:?}");
            assert_eq!((o.status, o.params.get("TimeZone").map(String::as_str)), (b'T', Some("UTC")));
        }

        let run = Recording::start(&shared);
        s.feed(&answer(23, b"SELECT 1\x00", b"T"));
        s.feed(&answer(20, b"INSERT 0 1\x00", b"T"));
        {
            let mut o = lock(&shared);
            assert_eq!(o.descriptions, [vec![(23, -1)], vec![(20, -1)]]);
            assert_eq!(o.tags, ["SELECT 1", "INSERT 0 1"]);
            // The run reads its first result back, and ends before the second.
            o.descriptions.pop_front();
            o.tags.pop_front();
        }
        drop(run);
        s.feed(&answer(16, b"SELECT 1\x00", b"I"));
        let o = lock(&shared);
        assert!(o.descriptions.is_empty() && o.tags.is_empty(), "{o:?}");
        assert_eq!((o.listening, o.status), (Listening::Own, b'I'));
    }

    /// Notices are passed on during the login and a run, not during a request of the driver's
    /// own.
    #[test]
    fn notices_are_kept_for_the_login_and_a_run() {
        let shared = Shared::default();
        assert!(lock(&shared).keeps_notices(), "the login's");
        lock(&shared).handed_over();
        assert!(!lock(&shared).keeps_notices(), "a request of the driver's own");
        let run = Recording::start(&shared);
        assert!(lock(&shared).keeps_notices(), "a run's");
        drop(run);
        assert!(!lock(&shared).keeps_notices(), "after the run");
    }

    /// The key exchange the driver's TLS agrees on with the rig's PostgreSQL server, asked of
    /// the client's side: PostgreSQL does not say which one it took (`pg_stat_ssl` has no column
    /// for it). The SSLRequest is sent by hand, then the driver's own connector takes over.
    async fn key_exchange(port: u16) -> Option<rustls::NamedGroup> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        // SSLRequest: its length (8) and the code 80877103.
        tcp.write_all(&[0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f]).await.unwrap();
        let mut answer = [0u8; 1];
        tcp.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"S", "the server takes TLS");
        let config = crate::tls::for_mode(kvero_core::config::TlsMode::Require, None).unwrap();
        let tls = PgTls { config, name: Some(crate::tls::server_name("localhost").unwrap()), shared: Shared::default() };
        let s = TlsConnect::connect(tls, tcp).await.unwrap();
        s.inner.get_ref().1.negotiated_key_exchange_group().map(|g| g.name())
    }

    /// The driver's TLS offers the hybrid post-quantum key exchange first. PostgreSQL takes it
    /// when its OpenSSL (3.5 or later) knows it and its `ssl_groups` (PostgreSQL 18) lists it.
    /// PostgreSQL 17 takes the one curve of its `ssl_ecdh_curve`, P-256, which it asks the
    /// client for again (a HelloRetryRequest), as it did before the hybrid was offered.
    #[test]
    #[ignore = "needs Docker: cargo test -p kvero-engine --lib postgres::sniff -- --ignored"]
    fn the_key_exchange_postgres_takes() {
        use kvero_testkit::PgTls;
        use rustls::NamedGroup;

        let rig = kvero_testkit::Rig::start("engine-sniff", &[PgTls::PostQuantum, PgTls::On], &[]);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(rt.block_on(key_exchange(rig.pgs[0].published)), Some(NamedGroup::X25519MLKEM768), "PostgreSQL 18");
        assert_eq!(rt.block_on(key_exchange(rig.pgs[1].published)), Some(NamedGroup::secp256r1), "PostgreSQL 17");
    }

    #[test]
    fn sniff_goes_passive_under_tls() {
        let shared = Shared::default();
        let mut s = Sniff::new((), shared.clone(), Mode::SslReply);
        s.feed(b"S\x17\x03\x03garbage");
        assert_eq!(s.mode, Mode::Passive);
        assert!(lock(&shared).tags.is_empty());
    }
}
