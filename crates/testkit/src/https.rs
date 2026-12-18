//! A fake HTTPS server and a fake HTTP proxy in the test's own process, for the engine's HTTPS
//! client and the drivers built on it (Azure Monitor Logs, `PLAN-APPINSIGHTS.md` section 10).
//! There is no emulator for the Azure Monitor query APIs, so the tests answer with recorded
//! answers instead.
//!
//! [`FakeHttps`] listens on `127.0.0.1` with a port the system picks, with a certificate for
//! `localhost` from a throwaway CA ([`make_certs`]). A connection profile reaches it through its
//! `endpoint` ([`FakeHttps::url`]) and `tls_ca` ([`FakeHttps::ca_file`]), the same way in the
//! engine's tests and in the app's GUI tests. Every request is answered by the test's handler and
//! recorded ([`FakeHttps::requests`]) with its method, path, headers and body; connections are
//! counted, so a test can tell a kept connection from a new one. The [`Answer`] says how the
//! answer goes: gzipped, chunked, slow, never finished, or with the connection closed after it.
//! The server knows the hybrid post-quantum key exchange `X25519MLKEM768`, and records the one
//! each connection's handshake agreed on ([`FakeHttps::key_exchanges`]).
//!
//! Serving the answers recorded in A1 (`crates/testkit/fixtures/azure-logs/`, one JSON body per
//! file, its status in that folder's README): every one of them came gzipped and chunked, with
//! `Content-Type: application/json; charset=utf-8` and `Preference-Applied`.
//!
//! ```no_run
//! use kvero_testkit::{Answer, FakeHttps};
//! use std::path::PathBuf;
//! let a1 = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs");
//! let fake = FakeHttps::start(move |req| match (req.method.as_str(), req.path.as_str()) {
//!     ("POST", "/v1/workspaces/w-1/query") if req.header("authorization").is_none() => {
//!         Answer::file(401, a1.join("err-401-la.json")).gzip().chunked()
//!     }
//!     ("POST", "/v1/workspaces/w-1/query") => {
//!         Answer::file(200, a1.join("print-la.json")).header("Preference-Applied", "wait=180").gzip().chunked()
//!     }
//!     _ => Answer::file(404, a1.join("err-404-la.json")),
//! });
//! // The profile: `endpoint = fake.url()`, `tls_ca = fake.ca_file()`; then, after the run:
//! let sent = &fake.requests()[0];
//! assert_eq!(sent.header("accept-encoding"), Some("gzip"));
//! ```
//!
//! [`FakeProxy`] is an HTTP proxy that opens `CONNECT` tunnels, to `localhost` only, and records
//! each tunnel asked for with the credentials it came with; with credentials of its own it
//! answers 407 to any other.
//!
//! Each connection is served on a thread of its own, blocking: simple, and a test opens a few.
//! Dropping the server or the proxy closes everything it has open.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{NamedGroup, ServerConfig, ServerConnection, StreamOwned};

use crate::make_certs;

/// The size of the chunks of [`Answer::chunked`].
const CHUNK: usize = 16 * 1024;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A request the fake server received.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    /// The request target as sent: the path with its query, e.g. `/v1/apps/x/query`.
    pub path: String,
    /// The headers in the order they came, names as sent.
    pub headers: Vec<(String, String)>,
    /// The body, after any chunked transfer coding was taken off.
    pub body: Vec<u8>,
    /// The connection it came on: 1 for the first one the server accepted, and so on.
    pub connection: usize,
}

impl Recorded {
    /// The value of header `name` (any case), the first one if it came more than once.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The body as text (lossy UTF-8).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// How the connection ends after an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    /// It is kept for the next request.
    Keep,
    /// `Connection: close`, then closed.
    Announced,
    /// Closed without a word, as a server whose idle timeout ran out does.
    Silent,
}

/// The answer to one request, built from [`Answer::new`] and the methods after it.
#[derive(Clone, Debug)]
pub struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    gzip: bool,
    /// Chunked transfer in chunks of this size; else `Content-Length`.
    chunked: Option<usize>,
    close: Close,
    delay: Option<Duration>,
    stall: bool,
}

impl Answer {
    /// `status` with no body.
    pub fn new(status: u16) -> Answer {
        Answer { status, headers: Vec::new(), body: Vec::new(), gzip: false, chunked: None, close: Close::Keep, delay: None, stall: false }
    }

    /// `status` with a JSON body, `Content-Type: application/json; charset=utf-8` as Azure sends
    /// it.
    pub fn json(status: u16, body: impl Into<Vec<u8>>) -> Answer {
        Answer::new(status).header("Content-Type", "application/json; charset=utf-8").body(body)
    }

    /// [`Answer::json`] with the body read from `path`, such as an answer recorded in A1. Panics
    /// when the file cannot be read.
    pub fn file(status: u16, path: impl AsRef<Path>) -> Answer {
        let path = path.as_ref();
        let body = std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        Answer::json(status, body)
    }

    /// One more header.
    pub fn header(mut self, name: &str, value: &str) -> Answer {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// The body, in place of the one before.
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Answer {
        self.body = body.into();
        self
    }

    /// The body gzipped when sent, with `Content-Encoding: gzip`.
    pub fn gzip(mut self) -> Answer {
        self.gzip = true;
        self
    }

    /// Sent with `Transfer-Encoding: chunked`, in chunks of 16 KiB, instead of with a
    /// `Content-Length`.
    pub fn chunked(self) -> Answer {
        self.chunked_by(CHUNK)
    }

    /// [`Answer::chunked`] in chunks of `size` bytes.
    pub fn chunked_by(mut self, size: usize) -> Answer {
        self.chunked = Some(size.max(1));
        self
    }

    /// With `Connection: close`, and the connection closed after it.
    pub fn close(mut self) -> Answer {
        self.close = Close::Announced;
        self
    }

    /// The connection closed after the answer without saying so before, as a server whose idle
    /// timeout ran out does.
    pub fn hang_up(mut self) -> Answer {
        self.close = Close::Silent;
        self
    }

    /// Sent only after `delay`: a slow server.
    pub fn delay(mut self, delay: Duration) -> Answer {
        self.delay = Some(delay);
        self
    }

    /// The head and the first half of the body are sent, the rest never: the connection stays
    /// open until the client goes away (a cancel) or the server is dropped.
    pub fn stall(mut self) -> Answer {
        self.stall = true;
        self
    }
}

type Handler = dyn Fn(&Recorded) -> Answer + Send + Sync;

/// What the server's threads share.
struct Shared {
    handler: Box<Handler>,
    requests: Mutex<Vec<Recorded>>,
    accepted: AtomicUsize,
    /// The key exchange of each connection whose handshake finished, by its number.
    key_exchanges: Mutex<Vec<(usize, NamedGroup)>>,
    ended: AtomicUsize,
    /// The connections still open, by their number, for [`FakeHttps::close_all`].
    open: Mutex<Vec<(usize, TcpStream)>>,
    stop: AtomicBool,
}

impl Shared {
    fn close_all(&self) {
        for (_, s) in lock(&self.open).drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

/// The fake HTTPS server (see the module's documentation).
pub struct FakeHttps {
    addr: SocketAddr,
    certs: PathBuf,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl FakeHttps {
    /// Starts a server that answers each request with what `handler` returns, with a CA and a
    /// certificate of its own made for it.
    pub fn start(handler: impl Fn(&Recorded) -> Answer + Send + Sync + 'static) -> FakeHttps {
        let dir = tempfile::tempdir().expect("a temporary folder for the certificates");
        let certs = make_certs(dir.path());
        let config = Arc::new(server_config(&certs));
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port on 127.0.0.1");
        let addr = listener.local_addr().expect("the port it got");
        let shared = Arc::new(Shared {
            handler: Box::new(handler),
            requests: Mutex::new(Vec::new()),
            accepted: AtomicUsize::new(0),
            key_exchanges: Mutex::new(Vec::new()),
            ended: AtomicUsize::new(0),
            open: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        });
        let s = shared.clone();
        let accept = thread::spawn(move || accept_loop(listener, config, s));
        FakeHttps { addr, certs, shared, accept: Some(accept), _dir: dir }
    }

    /// `https://localhost:<port>`, the name its certificate is for: a profile's `endpoint`.
    pub fn url(&self) -> String {
        format!("https://localhost:{}", self.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The CA that signed its certificate, as a PEM file: a profile's `tls_ca`.
    pub fn ca_file(&self) -> PathBuf {
        self.certs.join("ca.crt")
    }

    /// The requests received so far, in order.
    pub fn requests(&self) -> Vec<Recorded> {
        lock(&self.shared.requests).clone()
    }

    /// The connections accepted so far, those that failed the TLS handshake included.
    pub fn connections(&self) -> usize {
        self.shared.accepted.load(Ordering::SeqCst)
    }

    /// The key exchange each connection's TLS handshake agreed on, in the order of the
    /// connections; one that failed its handshake has none.
    pub fn key_exchanges(&self) -> Vec<NamedGroup> {
        let mut by_connection = lock(&self.shared.key_exchanges).clone();
        by_connection.sort_by_key(|(n, _)| *n);
        by_connection.into_iter().map(|(_, g)| g).collect()
    }

    /// The connections that have ended so far, closed by either side.
    pub fn ended(&self) -> usize {
        self.shared.ended.load(Ordering::SeqCst)
    }

    /// Closes every open connection from the server's side, without a word: what an idle
    /// timeout does.
    pub fn close_all(&self) {
        self.shared.close_all();
    }

    /// Waits up to 10 s for `done` to hold for the server; whether it did.
    pub fn wait_for(&self, done: impl Fn(&FakeHttps) -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if done(self) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        done(self)
    }
}

impl Drop for FakeHttps {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.close_all();
        // The accept loop waits for a connection: this one wakes it to see the stop.
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
    }
}

/// The TLS settings of the server: the certificate and key [`make_certs`] made, with the
/// `aws-lc-rs` provider as everywhere in the project. It knows the hybrid post-quantum key
/// exchange `X25519MLKEM768` whatever `rustls`'s features put in its defaults, and lists it
/// first; a `rustls` server takes the first of the client's groups it knows, so a client that
/// prefers the hybrid gets it.
fn server_config(certs: &Path) -> ServerConfig {
    let chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(certs.join("server.crt")).expect("the server certificate").collect::<Result<_, _>>().expect("a PEM certificate");
    let key = PrivateKeyDer::from_pem_file(certs.join("server.key")).expect("the server key");
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups.retain(|g| g.name() != NamedGroup::X25519MLKEM768);
    provider.kx_groups.insert(0, aws_lc_rs::kx_group::X25519MLKEM768);
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("the default TLS versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("the certificate and its key");
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

fn accept_loop(listener: TcpListener, config: Arc<ServerConfig>, shared: Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let n = shared.accepted.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(c) = stream.try_clone() {
            lock(&shared.open).push((n, c));
        }
        let (config, shared) = (config.clone(), shared.clone());
        thread::spawn(move || {
            serve(stream, n, config, &shared);
            lock(&shared.open).retain(|(i, _)| *i != n);
            shared.ended.fetch_add(1, Ordering::SeqCst);
        });
    }
}

type Tls = BufReader<StreamOwned<ServerConnection, TcpStream>>;

/// Serves connection number `n` until either side closes it.
fn serve(tcp: TcpStream, n: usize, config: Arc<ServerConfig>, shared: &Shared) {
    let _ = tcp.set_nodelay(true);
    let Ok(conn) = ServerConnection::new(config) else { return };
    let mut tls = StreamOwned::new(conn, tcp);
    // The handshake first, which reading a request would do as well, so its key exchange is
    // recorded once for the connection, not once per request.
    while tls.conn.is_handshaking() {
        if tls.conn.complete_io(&mut tls.sock).is_err() {
            return;
        }
    }
    if let Some(g) = tls.conn.negotiated_key_exchange_group() {
        lock(&shared.key_exchanges).push((n, g.name()));
    }
    let mut stream = BufReader::new(tls);
    loop {
        let Ok(Some(req)) = read_request(&mut stream, n) else { return };
        let client_closes = req.header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
        lock(&shared.requests).push(req.clone());
        let answer = (shared.handler)(&req);
        if let Some(d) = answer.delay
            && !wait_open(&mut stream, d, shared)
        {
            return;
        }
        if write_answer(stream.get_mut(), &answer, req.method == "HEAD").is_err() {
            return;
        }
        if answer.stall {
            // Nothing more is sent; the client sends nothing either, so a read returns only
            // when it goes away or the server closes the socket.
            let mut buf = [0u8; 1024];
            while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
            return;
        }
        if answer.close != Close::Keep || client_closes {
            let s = stream.get_mut();
            s.conn.send_close_notify();
            let _ = s.flush();
            let _ = s.sock.shutdown(Shutdown::Both);
            return;
        }
    }
}

/// Waits `delay` while watching the connection, as a server's socket shows a client that went
/// away (a cancel); false when it did, or when the server is dropped meanwhile.
fn wait_open(stream: &mut Tls, delay: Duration, shared: &Shared) -> bool {
    let until = Instant::now() + delay;
    while Instant::now() < until {
        if shared.stop.load(Ordering::SeqCst) {
            return false;
        }
        let _ = stream.get_ref().sock.set_nonblocking(true);
        let gone = match stream.fill_buf() {
            Ok(b) => b.is_empty(),
            Err(e) => e.kind() != io::ErrorKind::WouldBlock,
        };
        let _ = stream.get_ref().sock.set_nonblocking(false);
        if gone {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    !shared.stop.load(Ordering::SeqCst)
}

/// Reads one request; `None` when the connection ended before one began.
fn read_request(r: &mut impl BufRead, connection: usize) -> io::Result<Option<Recorded>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let headers = read_headers(r)?;
    let find = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let body = if find("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        read_chunked(r)?
    } else {
        let len = find("content-length").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
        let mut body = vec![0; len];
        r.read_exact(&mut body)?;
        body
    };
    Ok(Some(Recorded { method, path, headers, body, connection }))
}

/// Header lines up to the empty line that ends them.
fn read_headers(r: &mut impl BufRead) -> io::Result<Vec<(String, String)>> {
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return Ok(headers);
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
}

/// A chunked body, its trailers skipped.
fn read_chunked(r: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        r.read_line(&mut line)?;
        let size = line.trim().split(';').next().unwrap_or_default();
        let size = usize::from_str_radix(size, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a bad chunk size"))?;
        if size == 0 {
            read_headers(r)?;
            return Ok(body);
        }
        let start = body.len();
        body.resize(start + size, 0);
        r.read_exact(&mut body[start..])?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf)?;
    }
}

fn write_answer(w: &mut impl Write, a: &Answer, head_only: bool) -> io::Result<()> {
    let body = if a.gzip { gzip(&a.body) } else { a.body.clone() };
    let mut head = format!("HTTP/1.1 {} {}\r\n", a.status, reason(a.status));
    for (name, value) in &a.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if a.gzip {
        head.push_str("Content-Encoding: gzip\r\n");
    }
    if a.close == Close::Announced {
        head.push_str("Connection: close\r\n");
    }
    // These have no body, and say nothing of its length.
    let bodiless = a.status == 204 || a.status == 304 || (100..200).contains(&a.status);
    if !bodiless {
        match a.chunked {
            Some(_) => head.push_str("Transfer-Encoding: chunked\r\n"),
            None => head.push_str(&format!("Content-Length: {}\r\n", body.len())),
        }
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    if bodiless || head_only {
        return w.flush();
    }
    let sent = if a.stall { &body[..body.len() / 2] } else { &body[..] };
    match a.chunked {
        Some(size) => {
            for c in sent.chunks(size) {
                w.write_all(format!("{:x}\r\n", c.len()).as_bytes())?;
                w.write_all(c)?;
                w.write_all(b"\r\n")?;
            }
            if !a.stall {
                w.write_all(b"0\r\n\r\n")?;
            }
        }
        None => w.write_all(sent)?,
    }
    w.flush()
}

/// `data` gzipped, as a server sends a body with `Content-Encoding: gzip`.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).expect("gzip into memory");
    e.finish().expect("gzip into memory")
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        407 => "Proxy Authentication Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

/// A tunnel [`FakeProxy`] was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    /// Where to, as the `CONNECT` line said: `host:port`.
    pub target: String,
    /// The `user:password` of its `Proxy-Authorization: Basic …`, decoded.
    pub credentials: Option<String>,
    /// What the proxy answered: 200, or 407 for missing or wrong credentials, 403 for a target
    /// that is not this machine, 502 when the target did not answer.
    pub status: u16,
}

struct ProxyShared {
    credentials: Option<String>,
    tunnels: Mutex<Vec<Tunnel>>,
    open: Mutex<Vec<TcpStream>>,
    stop: AtomicBool,
}

/// A fake HTTP proxy that opens `CONNECT` tunnels to this machine only (see the module's
/// documentation).
pub struct FakeProxy {
    addr: SocketAddr,
    shared: Arc<ProxyShared>,
    accept: Option<JoinHandle<()>>,
}

impl FakeProxy {
    /// Starts a proxy; with `credentials` (user, password) it opens tunnels only for requests
    /// that bring them.
    pub fn start(credentials: Option<(&str, &str)>) -> FakeProxy {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port on 127.0.0.1");
        let addr = listener.local_addr().expect("the port it got");
        let shared = Arc::new(ProxyShared {
            credentials: credentials.map(|(u, p)| format!("{u}:{p}")),
            tunnels: Mutex::new(Vec::new()),
            open: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        });
        let s = shared.clone();
        let accept = thread::spawn(move || {
            for stream in listener.incoming() {
                if s.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if let Ok(c) = stream.try_clone() {
                    lock(&s.open).push(c);
                }
                let s = s.clone();
                thread::spawn(move || proxy(stream, &s));
            }
        });
        FakeProxy { addr, shared, accept: Some(accept) }
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>`, for `HTTPS_PROXY`.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    /// [`FakeProxy::url`] with `user:password@` in it, both percent-encoded.
    pub fn url_with(&self, user: &str, password: &str) -> String {
        format!("http://{}:{}@127.0.0.1:{}", percent_encode(user), percent_encode(password), self.addr.port())
    }

    /// The tunnels asked for so far, in order.
    pub fn tunnels(&self) -> Vec<Tunnel> {
        lock(&self.shared.tunnels).clone()
    }
}

impl Drop for FakeProxy {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for s in lock(&self.shared.open).drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
    }
}

/// Serves one client of the proxy: one `CONNECT`, then the bytes both ways.
fn proxy(client: TcpStream, shared: &ProxyShared) {
    let Ok(reader) = client.try_clone() else { return };
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let Ok(headers) = read_headers(&mut reader) else { return };
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default().to_owned());
    let credentials = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("proxy-authorization"))
        .and_then(|(_, v)| v.strip_prefix("Basic "))
        .and_then(|b| base64_decode(b.trim()))
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut upstream = None;
    let status = if method != "CONNECT" {
        405
    } else if shared.credentials.is_some() && credentials != shared.credentials {
        407
    } else if !is_local(&target) {
        403
    } else {
        match TcpStream::connect(&target) {
            Ok(s) => {
                upstream = Some(s);
                200
            }
            Err(_) => 502,
        }
    };
    lock(&shared.tunnels).push(Tunnel { target, credentials, status });
    let mut client = client;
    let Some(upstream) = upstream else {
        let ask = if status == 407 { "Proxy-Authenticate: Basic realm=\"kvero-test\"\r\n" } else { "" };
        let _ = client.write_all(format!("HTTP/1.1 {status} {}\r\n{ask}Content-Length: 0\r\nConnection: close\r\n\r\n", reason(status)).as_bytes());
        return;
    };
    if client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").is_err() {
        return;
    }
    if let Ok(c) = upstream.try_clone() {
        lock(&shared.open).push(c);
    }
    // `io::copy` drains `reader`'s internal buffer first, forwarding any bytes the client
    // pipelined after `CONNECT` without duplicating them.
    let (Ok(mut up_writer), Ok(mut up_reader)) = (upstream.try_clone(), upstream.try_clone()) else { return };
    let to_server = thread::spawn(move || {
        let _ = io::copy(&mut reader, &mut up_writer);
        let _ = up_writer.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut up_reader, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = upstream.shutdown(Shutdown::Both);
    let _ = to_server.join();
}

/// Whether `target` (`host:port`) is this machine: the proxy opens no tunnel anywhere else.
fn is_local(target: &str) -> bool {
    let host = target.rsplit_once(':').map_or(target, |(h, _)| h);
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Standard base64, padding optional; `None` for anything else.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use rustls::crypto::CryptoProvider;

    use super::*;

    /// A client over plain `rustls`, as little as a test of the fake needs: one connection,
    /// requests written by hand.
    struct Client {
        tls: StreamOwned<rustls::ClientConnection, TcpStream>,
    }

    impl Client {
        fn connect(fake: &FakeHttps) -> Client {
            Client::connect_with(fake, aws_lc_rs::default_provider())
        }

        /// [`Client::connect`] with `provider`, which says what key exchanges it offers.
        fn connect_with(fake: &FakeHttps, provider: CryptoProvider) -> Client {
            let mut roots = rustls::RootCertStore::empty();
            for c in CertificateDer::pem_file_iter(fake.ca_file()).unwrap() {
                roots.add(c.unwrap()).unwrap();
            }
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let conn = rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().unwrap()).unwrap();
            Client { tls: StreamOwned::new(conn, TcpStream::connect(("127.0.0.1", fake.port())).unwrap()) }
        }

        /// Sends `request` and reads the answer to its end: the head, and the body as sent.
        fn ask(&mut self, request: &str) -> (String, Vec<u8>) {
            self.tls.write_all(request.as_bytes()).unwrap();
            let mut r = BufReader::new(&mut self.tls);
            let mut status = String::new();
            r.read_line(&mut status).unwrap();
            let headers = read_headers(&mut r).unwrap();
            let find = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
            let body = if find("transfer-encoding").is_some() {
                read_chunked(&mut r).unwrap()
            } else {
                let mut b = vec![0; find("content-length").map_or(0, |l| l.parse().unwrap())];
                r.read_exact(&mut b).unwrap();
                b
            };
            let head = headers.iter().fold(status.trim_end().to_owned(), |h, (n, v)| format!("{h}\n{n}: {v}"));
            (head, body)
        }
    }

    /// The handler sees method, path, headers and body; the answer goes back on the same
    /// connection, gzipped and chunked when asked; every request is recorded with its
    /// connection.
    #[test]
    fn answers_and_records_on_one_connection() {
        let fake = FakeHttps::start(|req| match req.path.as_str() {
            "/plain" => Answer::json(200, format!("{{\"got\":{}}}", req.text())),
            _ => Answer::json(200, "x".repeat(40_000)).gzip().chunked_by(1000),
        });
        let mut c = Client::connect(&fake);
        let (head, body) = c.ask("POST /plain HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\n[42]");
        assert!(head.starts_with("HTTP/1.1 200 OK\n") && head.contains("Content-Length: 12"), "{head}");
        assert_eq!(body, b"{\"got\":[42]}");
        let (head, body) = c.ask("GET /zipped HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(head.contains("Content-Encoding: gzip") && head.contains("Transfer-Encoding: chunked"), "{head}");
        let mut text = String::new();
        flate2::read::GzDecoder::new(&body[..]).read_to_string(&mut text).unwrap();
        assert_eq!(text, "x".repeat(40_000));
        let sent = fake.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!((sent[0].method.as_str(), sent[0].path.as_str(), sent[0].body.as_slice()), ("POST", "/plain", &b"[42]"[..]));
        assert_eq!(sent[1].header("HOST"), Some("localhost"));
        assert_eq!((sent[0].connection, sent[1].connection, fake.connections()), (1, 1, 1));
    }

    /// The key exchange of each connection is recorded once, however many requests it carries:
    /// the hybrid post-quantum one for a client that offers it, else the classical one it
    /// offers. Since rustls 0.23.49 the server takes the most secure group a client offers, not
    /// the client's first, so the second client offers no hybrid.
    #[test]
    fn records_the_key_exchange_of_each_connection() {
        let fake = FakeHttps::start(|_| Answer::new(204));
        let offering =
            |groups: &[&'static dyn rustls::crypto::SupportedKxGroup]| CryptoProvider { kx_groups: groups.to_vec(), ..aws_lc_rs::default_provider() };
        let (hybrid, x25519) = (aws_lc_rs::kx_group::X25519MLKEM768, aws_lc_rs::kx_group::X25519);
        let mut c = Client::connect_with(&fake, offering(&[hybrid, x25519]));
        c.ask("GET /1 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        c.ask("GET /2 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        Client::connect_with(&fake, offering(&[x25519])).ask("GET /3 HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert_eq!(fake.key_exchanges(), [NamedGroup::X25519MLKEM768, NamedGroup::X25519]);
        assert_eq!(fake.requests().len(), 3);
    }

    /// A chunked request body is read whole.
    #[test]
    fn reads_a_chunked_request() {
        let fake = FakeHttps::start(|_| Answer::new(204));
        let mut c = Client::connect(&fake);
        let (head, body) = c.ask("POST /q HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n");
        assert!(head.starts_with("HTTP/1.1 204 No Content") && !head.contains("Content-Length"), "{head}");
        assert!(body.is_empty());
        assert_eq!(fake.requests()[0].body, b"abcde");
    }

    /// `close` and `hang_up` end the connection after the answer; `close_all` ends an idle one.
    #[test]
    fn closes_when_told() {
        let fake = FakeHttps::start(|req| match req.path.as_str() {
            "/close" => Answer::new(200).close(),
            "/hang-up" => Answer::new(200).hang_up(),
            _ => Answer::new(200),
        });
        let (head, _) = Client::connect(&fake).ask("GET /close HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(head.contains("Connection: close"), "{head}");
        let (head, _) = Client::connect(&fake).ask("GET /hang-up HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(!head.contains("Connection"), "{head}");
        assert!(fake.wait_for(|f| f.ended() == 2));
        let mut idle = Client::connect(&fake);
        idle.ask("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        fake.close_all();
        assert!(fake.wait_for(|f| f.ended() == 3));
    }

    /// The proxy records each tunnel with its credentials, refuses those without the right
    /// ones and any target that is not this machine, and pipes the bytes of the others.
    #[test]
    fn the_proxy_tunnels_with_credentials() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = target.local_addr().unwrap().port();
        let echo = thread::spawn(move || {
            let (mut s, _) = target.accept().unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            s.write_all(&buf).unwrap();
        });
        let proxy = FakeProxy::start(Some(("ann", "p:w@d")));
        assert!(proxy.url_with("ann", "p:w@d").starts_with("http://ann:p%3Aw%40d@127.0.0.1:"));
        let ask = |auth: &str, target: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
            s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n").as_bytes()).unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut status = String::new();
            r.read_line(&mut status).unwrap();
            read_headers(&mut r).unwrap();
            (status, s)
        };
        let local = format!("127.0.0.1:{port}");
        assert!(ask("", &local).0.starts_with("HTTP/1.1 407"));
        // "ann:p:w@d" in base64.
        let auth = "Proxy-Authorization: Basic YW5uOnA6d0Bk\r\n";
        assert!(ask(auth, "example.com:443").0.starts_with("HTTP/1.1 403"));
        let (status, mut s) = ask(auth, &local);
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        s.write_all(b"ping").unwrap();
        let mut back = [0u8; 4];
        s.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ping");
        echo.join().unwrap();
        let t = proxy.tunnels();
        assert_eq!(t.iter().map(|t| t.status).collect::<Vec<_>>(), [407, 403, 200]);
        assert_eq!((t[0].credentials.as_deref(), t[2].credentials.as_deref(), t[2].target.as_str()), (None, Some("ann:p:w@d"), local.as_str()));
    }
}
