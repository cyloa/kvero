//! The engine's HTTPS client (`PLAN-APPINSIGHTS.md` sections 3 and 4): Azure Monitor Logs
//! first, later Entra's own sign-in and BigQuery. HTTP/1.1 through hyper's connection-level
//! client, over TLS of our own (`rustls` with `aws-lc-rs`, the hybrid post-quantum key exchange
//! first; the certificate is always checked, against the system's roots or the profile's
//! `tls_ca`), over the stream the connection's route gives: TCP, an SSH channel, or a tunnel
//! through the proxy of `HTTPS_PROXY` ([`ProxyEnv`]). A route through SSH does not use the
//! proxy.
//!
//! - **One connection, reused.** A [`Client`] belongs to one tab and sends one request at a
//!   time. It keeps its connection while that stays usable; once the server has closed it, the
//!   next request opens a new one. No HTTP/2: one request at a time does not need it.
//! - **The answer is read whole as it arrives**, still compressed, into one buffer ([`Body`]),
//!   up to a size the caller gives. The buffer holds no more than the answer's length, which
//!   is what the caller counts against its memory budget. An HTTP answer left half-read while
//!   the result store pauses would be cut off by Azure's front ends, and nothing could fetch
//!   the rest again. A worker thread then reads it through [`Body::reader`], which
//!   decompresses gzip.
//! - **Cancel is dropping the future** of [`Client::send`]: the connection it used goes with it,
//!   closed, never reused for another request.
//! - **Secrets.** The bearer token goes into the `Authorization` header marked sensitive, which
//!   `http` leaves out of its `Debug` output, and into no log or error. hyper's write buffers are
//!   not wiped; that is no worse than a token in a driver's login packet. A proxy's password is
//!   handled the same way ([`proxy`]).
//!
//! Errors are [`DbError`]s at the stage that failed: the SSH stages, the name lookup, TCP (the
//! proxy too), TLS, and [`Stage::Disconnected`] for a connection that broke off. An HTTP error
//! status is not an error here: it comes back as a [`Response`] for the caller to read.

mod body;
mod proxy;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, HeaderValue, PROXY_AUTHORIZATION, USER_AGENT};
use hyper::{HeaderMap, Method as HttpMethod, Uri};
use hyper_util::rt::TokioIo;
use kvero_core::config::HttpsEndpoint;
use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::Secret;
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

pub(crate) use body::{Body, BodyReader, Encoding};
pub(crate) use proxy::Proxy;
pub use proxy::ProxyEnv;

use crate::session::{self, Route};
use crate::tls;

/// How long the TLS handshake may take once the stream is open.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

const USER_AGENT_VALUE: &str = concat!("Kvero/", env!("CARGO_PKG_VERSION"));

/// What the buffer of an answer without a length up front starts with.
const FIRST_BUFFER: usize = 64 * 1024;

/// Where requests go: `https://host[:port][/base]`, the base path put in front of every
/// request's path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    /// The host name or address as the certificate names it, an IPv6 address without brackets.
    host: String,
    port: u16,
    /// The path in front of every request's, without a `/` at the end; empty for none.
    base: String,
}

impl Endpoint {
    /// Reads `url` as a profile's `endpoint` is read ([`HttpsEndpoint::parse`]), so the client
    /// takes what the profile's check took: `https://` only, as a token never goes in the clear;
    /// no user or password, query or fragment. The error says what is wrong, and shows the URL
    /// unless it may hold a password.
    pub(crate) fn parse(url: &str) -> Result<Endpoint, DbError> {
        let HttpsEndpoint { host, port, path } = HttpsEndpoint::parse(url).map_err(|why| {
            let url = url.trim();
            match url.contains('@') {
                true => DbError::new(Stage::Tcp, format!("the endpoint {why}")),
                false => DbError::new(Stage::Tcp, format!("the endpoint \"{url}\" {why}")),
            }
        })?;
        Ok(Endpoint { host, port, base: path })
    }

    /// The `Host` header: the port only when it is not 443.
    fn host_header(&self) -> String {
        match (self.port, self.host.contains(':')) {
            (443, false) => self.host.clone(),
            (443, true) => format!("[{}]", self.host),
            _ => proxy::authority(&self.host, self.port),
        }
    }
}

/// The method of a [`Request`]: what the APIs here need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
}

/// One request: a path under the client's endpoint, headers, a bearer token, a JSON body, and
/// the most the answer may have. Its `Debug` shows neither the token nor the body, whose query
/// may hold hidden strings: only whether there is a token, and the body's length.
#[derive(Clone)]
pub(crate) struct Request<'a> {
    method: Method,
    /// Starts with `/`; may have a query.
    path: String,
    headers: Vec<(&'static str, String)>,
    bearer: Option<&'a Secret>,
    body: Bytes,
    /// The most the answer may have as it arrives (compressed when it is). The client has no
    /// size of its own: how large an answer may be is the API's to say, and the caller's
    /// memory budget's.
    limit: usize,
}

impl<'a> Request<'a> {
    /// A `GET` of `path` (with its query, if any) under the endpoint, whose answer may have up
    /// to `limit` bytes as it arrives. A larger one is an error, and is not read on.
    pub(crate) fn get(path: impl Into<String>, limit: usize) -> Request<'a> {
        Request { method: Method::Get, path: path.into(), headers: Vec::new(), bearer: None, body: Bytes::new(), limit }
    }

    /// A `POST` of `body`, JSON (`Content-Type: application/json` unless a header says
    /// otherwise), to `path` under the endpoint; its answer as for [`Request::get`].
    pub(crate) fn post_json(path: impl Into<String>, body: impl Into<Bytes>, limit: usize) -> Request<'a> {
        Request { method: Method::Post, body: body.into(), ..Request::get(path, limit) }
    }

    /// One more header, such as `Prefer`. A second one of the same name replaces the first.
    /// `Host` and `Accept-Encoding` are the client's own and cannot be set; a token goes through
    /// [`Request::bearer`].
    pub(crate) fn header(mut self, name: &'static str, value: impl Into<String>) -> Request<'a> {
        self.headers.push((name, value.into()));
        self
    }

    /// `Authorization: Bearer <token>`, marked sensitive.
    pub(crate) fn bearer(mut self, token: &'a Secret) -> Request<'a> {
        self.bearer = Some(token);
        self
    }

    /// The request as hyper sends it to `endpoint`.
    fn build(&self, endpoint: &Endpoint) -> Result<hyper::Request<Full<Bytes>>, DbError> {
        let invalid = |what: String| DbError::new(Stage::Driver, what);
        if !self.path.starts_with('/') {
            return Err(invalid(format!("the request path \"{}\" does not start with '/'", self.path)));
        }
        let uri: Uri = format!("{}{}", endpoint.base, self.path).parse().map_err(|_| invalid(format!("\"{}\" is not a request path", self.path)))?;
        let mut request = hyper::Request::new(Full::new(self.body.clone()));
        *request.method_mut() = match self.method {
            Method::Get => HttpMethod::GET,
            Method::Post => HttpMethod::POST,
        };
        *request.uri_mut() = uri;
        let headers = request.headers_mut();
        for (name, value) in &self.headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid(format!("\"{name}\" is not a header name")))?;
            let mut value = HeaderValue::from_str(value).map_err(|_| invalid(format!("the value of the header {name} cannot be sent")))?;
            if name == AUTHORIZATION || name == PROXY_AUTHORIZATION {
                value.set_sensitive(true);
            }
            headers.insert(name, value);
        }
        let host = HeaderValue::from_str(&endpoint.host_header()).map_err(|_| invalid(format!("\"{}\" cannot be sent as a host name", endpoint.host)))?;
        headers.insert(HOST, host);
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        headers.entry(USER_AGENT).or_insert(HeaderValue::from_static(USER_AGENT_VALUE));
        if self.method == Method::Post {
            headers.entry(CONTENT_TYPE).or_insert(HeaderValue::from_static("application/json"));
        }
        if let Some(token) = self.bearer {
            headers.insert(AUTHORIZATION, bearer(token)?);
        }
        Ok(request)
    }
}

impl std::fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("headers", &self.headers.iter().map(|(name, _)| *name).collect::<Vec<_>>())
            .field("bearer", &self.bearer.is_some())
            .field("body_len", &self.body.len())
            .field("limit", &self.limit)
            .finish()
    }
}

/// `Bearer <token>` as a header value marked sensitive. It is built in one buffer that the
/// header takes over, so no other copy of the token is left behind.
fn bearer(token: &Secret) -> Result<HeaderValue, DbError> {
    let mut value = Vec::with_capacity(7 + token.expose().len());
    value.extend_from_slice(b"Bearer ");
    value.extend_from_slice(token.expose().as_bytes());
    let mut value = HeaderValue::from_maybe_shared(Bytes::from(value))
        .map_err(|_| DbError::new(Stage::Token, "the token has characters that cannot be sent in a header"))?;
    value.set_sensitive(true);
    Ok(value)
}

/// An answer: its status, its headers, and its whole body as it arrived.
#[derive(Debug)]
pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Body,
}

impl Response {
    /// The value of header `name` (any case), when it is text: `Content-Type`,
    /// `Preference-Applied`, `WWW-Authenticate`, `Retry-After` and the like.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// A kept connection: hyper's handle for requests, and the task that moves its bytes. Dropping
/// it ends the task, which closes the connection.
struct Conn {
    sender: SendRequest<Full<Bytes>>,
    task: tokio::task::AbortHandle,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The HTTPS client of one tab (see the module's documentation).
pub(crate) struct Client {
    endpoint: Endpoint,
    server_name: ServerName<'static>,
    route: Route,
    /// The proxy of the environment for this endpoint; never through SSH.
    proxy: Option<Proxy>,
    tls: TlsConnector,
    conn: Option<Conn>,
}

impl Client {
    /// A client for the endpoint `base_url` (`https://host[:port][/base]`), reached along
    /// `route`, its certificate checked against `tls_ca` (a PEM file, `~` allowed) or else the
    /// system's roots. A direct route goes through the proxy of `proxies` unless its `NO_PROXY`
    /// names the host; a route through SSH never does. Nothing is opened yet.
    pub(crate) fn new(base_url: &str, route: Route, tls_ca: Option<&str>, proxies: &ProxyEnv) -> Result<Client, DbError> {
        let endpoint = Endpoint::parse(base_url)?;
        let server_name = tls::server_name(&endpoint.host)?;
        let config = tls::verifying(tls_ca)?;
        let mut config = Arc::unwrap_or_clone(config);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let proxy = match route {
            Route::Direct => proxies.proxy_for(&endpoint.host, endpoint.port)?,
            Route::Ssh { .. } => None,
        };
        Ok(Client { endpoint, server_name, route, proxy, tls: TlsConnector::from(Arc::new(config)), conn: None })
    }

    /// Whether a connection is kept and still open, as far as can be told without waiting.
    /// False only means that the next request opens a new one.
    pub(crate) fn is_alive(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| !c.sender.is_closed())
    }

    /// Opens the connection now unless one is kept, calling `progress` with each stage that
    /// passed (the SSH login, the channel or TCP connection, TLS): for a connection test.
    /// [`Client::send`] opens one by itself otherwise.
    pub(crate) async fn connect(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<(), DbError> {
        if !self.is_alive() {
            self.conn = None;
            self.conn = Some(self.open(progress).await?);
        }
        Ok(())
    }

    /// Sends `request` and reads its answer to the end, on the kept connection or a new one.
    /// When the kept one turns out closed before the request went out on it, the request goes
    /// on a new one, once. An HTTP error status is an answer like any other.
    ///
    /// Dropping the future cancels: the connection is closed with it and never reused. There is
    /// no time limit on the answer here (the TLS handshake and a proxy's tunnel have theirs):
    /// a caller that wants one wraps the future, which is the same as a cancel.
    pub(crate) async fn send(&mut self, request: &Request<'_>) -> Result<Response, DbError> {
        let mut message = request.build(&self.endpoint)?;
        // Taken out for the request: put back only once its answer is read to the end, so a
        // request dropped halfway takes it along.
        let mut kept = self.conn.take().filter(|c| !c.sender.is_closed());
        loop {
            let reused = kept.is_some();
            let mut conn = match kept.take() {
                Some(c) => c,
                None => self.open(&mut |_| {}).await?,
            };
            if let Err(e) = conn.sender.ready().await {
                if reused {
                    continue;
                }
                return Err(self.request_error(&e));
            }
            match conn.sender.try_send_request(message).await {
                Ok(answer) => {
                    let response = read(answer, request.limit, &self.endpoint.host).await?;
                    self.conn = Some(conn);
                    return Ok(response);
                }
                Err(mut e) => match e.take_message() {
                    Some(m) if reused => message = m,
                    _ => return Err(self.request_error(e.error())),
                },
            }
        }
    }

    /// A new connection to the endpoint along the route, through the proxy if there is one,
    /// with TLS, and its task started.
    async fn open(&self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Conn, DbError> {
        let (host, port) = (&self.endpoint.host, self.endpoint.port);
        let stream = match &self.proxy {
            Some(p) => {
                let s = proxy::tunnel(p, host, port).await?;
                progress(Stage::Tcp);
                s
            }
            None => session::open_transport(&self.route, host, port, progress).await?,
        };
        let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, self.tls.connect(self.server_name.clone(), stream)).await {
            Err(_) => return Err(DbError::new(Stage::Tls, format!("{host} did not finish the TLS handshake within {} s", HANDSHAKE_TIMEOUT.as_secs()))),
            Ok(Err(e)) => return Err(tls_error(host, &e)),
            Ok(Ok(s)) => s,
        };
        progress(Stage::Tls);
        let (sender, connection) =
            http1::handshake(TokioIo::new(tls)).await.map_err(|e| DbError::new(Stage::Driver, format!("HTTP with {host} could not start: {e}")))?;
        // The connection's bytes move in a task of their own, as hyper wants; it ends when the
        // connection closes, or when the client drops the connection.
        let task = tokio::spawn(async move {
            let _ = connection.await;
        })
        .abort_handle();
        Ok(Conn { sender, task })
    }

    /// The error of a request that got no answer.
    fn request_error(&self, e: &hyper::Error) -> DbError {
        let host = &self.endpoint.host;
        if e.is_parse() || e.is_parse_status() {
            return DbError::new(Stage::Driver, format!("{host} did not answer in HTTP/1.1: {e}"));
        }
        DbError::new(Stage::Disconnected, format!("the connection to {host} closed before the answer came: {e}"))
    }
}

/// Reads `answer` to its end, up to `limit` bytes as they arrive.
async fn read(answer: hyper::Response<hyper::body::Incoming>, limit: usize, host: &str) -> Result<Response, DbError> {
    let (parts, mut incoming) = answer.into_parts();
    let encoding = Encoding::of(&parts.headers, host)?;
    let too_large = || {
        let mb = limit as f64 / (1024.0 * 1024.0);
        DbError::new(Stage::Query, format!("the answer of {host} is larger than {mb:.0} MB as sent; it was not read to its end"))
    };
    let declared = parts.headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    // A length said up front is taken at once; a chunked answer (every one of Azure's) grows
    // as it comes, doubling as a `Vec` does, but never past the limit.
    let mut data = Vec::with_capacity(declared.map_or(FIRST_BUFFER.min(limit), |n| n as usize));
    while let Some(frame) = incoming.frame().await {
        let frame = frame.map_err(|e| DbError::new(Stage::Disconnected, format!("the connection to {host} broke off while the answer came: {e}")))?;
        if let Ok(chunk) = frame.into_data() {
            let len = data.len() + chunk.len();
            if len > limit {
                return Err(too_large());
            }
            if len > data.capacity() {
                data.reserve_exact((data.capacity() * 2).clamp(len, limit) - data.len());
            }
            data.extend_from_slice(&chunk);
        }
    }
    // What the doubling left unused goes back before the buffer is kept: `Bytes` would keep the
    // whole allocation, up to twice the answer, while the caller counts the answer's length
    // against the memory budget ([`Body::len`]). Allocators shrink in place, so this needs no
    // second buffer.
    data.shrink_to_fit();
    Ok(Response { status: parts.status.as_u16(), headers: parts.headers, body: Body::new(Bytes::from(data), encoding) })
}

/// A failed TLS handshake with `host`: a certificate that was not accepted says so.
fn tls_error(host: &str, e: &std::io::Error) -> DbError {
    match e.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(_)) => {
            DbError::new(Stage::Tls, format!("the certificate of {host} was not accepted: {e}")).with_obstacle(crate::tls::certificate_problem(e))
        }
        _ => DbError::new(Stage::Tls, format!("the TLS handshake with {host} failed: {e}")),
    }
}
