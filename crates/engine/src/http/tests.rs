//! The client against the fake HTTPS server of `kvero-testkit`, in this process: a certificate
//! of a throwaway CA for `localhost`, given as the profile's `tls_ca` would be.

use std::io::Read;
use std::time::Duration;

use kvero_testkit::{Answer, FakeHttps, FakeProxy, Tunnel};

use super::*;

/// The most an answer of these tests may have: more than any of them sends, and as much as an
/// Azure Monitor result.
const LIMIT: usize = 64 * 1024 * 1024;

/// A client of `fake`, trusting its CA, reached directly with `proxies`.
fn client_with(fake: &FakeHttps, proxies: &ProxyEnv) -> Client {
    Client::new(&fake.url(), Route::Direct, Some(fake.ca_file().to_str().unwrap()), proxies).unwrap()
}

fn client(fake: &FakeHttps) -> Client {
    client_with(fake, &ProxyEnv::none())
}

/// Waits up to 10 s, letting the runtime run (the connection tasks live on it), for `done`.
async fn until(done: impl Fn() -> bool) -> bool {
    for _ in 0..1000 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    done()
}

fn text(r: &Response) -> String {
    let mut s = String::new();
    r.body.reader(u64::MAX).read_to_string(&mut s).unwrap();
    s
}

/// A reader stops past the limit it was given, counted decompressed, and says so: a few
/// kilobytes of gzip can inflate to gigabytes. A body of exactly the limit reads whole; one
/// that is broken is not "too large".
#[test]
fn a_reader_stops_past_its_limit() {
    let plain = Body::new(Bytes::from_static(b"abcdef"), Encoding::Identity);
    let mut s = String::new();
    assert_eq!(plain.reader(6).read_to_string(&mut s).unwrap(), 6);
    let mut r = plain.reader(5);
    assert!(r.read_to_string(&mut String::new()).is_err() && r.too_large());

    let inflated = 16 << 20;
    let bomb = Body::new(kvero_testkit::https::gzip(&vec![b'0'; inflated]).into(), Encoding::Gzip);
    assert!(bomb.len() < 64 << 10, "{}", bomb.len());
    let mut r = bomb.reader(1 << 20);
    let mut got = Vec::new();
    assert!(r.read_to_end(&mut got).is_err() && r.too_large());
    assert!(got.len() <= 1 << 20, "{}", got.len());
    let mut all = Vec::new();
    assert_eq!(bomb.reader(inflated as u64).read_to_end(&mut all).unwrap(), inflated);

    let broken = Body::new(Bytes::from_static(b"not gzip at all"), Encoding::Gzip);
    let mut r = broken.reader(1 << 20);
    assert!(r.read_to_end(&mut Vec::new()).is_err() && !r.too_large());
}

/// Requests one after the other go on one connection, kept between them.
#[tokio::test]
async fn one_connection_serves_request_after_request() {
    let fake = FakeHttps::start(|req| Answer::json(200, format!("{{\"path\":\"{}\"}}", req.path)));
    let mut c = client(&fake);
    assert!(!c.is_alive(), "nothing opened yet");
    for i in 0..3 {
        let r = c.send(&Request::get(format!("/n/{i}"), LIMIT)).await.unwrap();
        assert_eq!((r.status, text(&r)), (200, format!("{{\"path\":\"/n/{i}\"}}")));
        assert!(c.is_alive());
    }
    assert_eq!(fake.connections(), 1);
    assert!(fake.requests().iter().all(|r| r.connection == 1));
}

/// With a server that knows it, the handshake agrees on the hybrid post-quantum key exchange,
/// which the engine offers first ([`crate::tls`]).
#[tokio::test]
async fn the_key_exchange_is_post_quantum() {
    let fake = FakeHttps::start(|_| Answer::new(204));
    let r = client(&fake).send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(r.status, 204);
    assert_eq!(fake.key_exchanges(), [rustls::NamedGroup::X25519MLKEM768]);
}

/// A connection the server closed, said or not, is not used again: the next request opens a
/// new one.
#[tokio::test]
async fn a_closed_connection_is_replaced() {
    let fake = FakeHttps::start(|req| match req.path.as_str() {
        "/close" => Answer::new(200).close(),
        "/hang-up" => Answer::new(200).hang_up(),
        _ => Answer::new(200),
    });
    let mut c = client(&fake);
    c.send(&Request::get("/close", LIMIT)).await.unwrap();
    c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(fake.connections(), 2, "Connection: close");
    c.send(&Request::get("/hang-up", LIMIT)).await.unwrap();
    assert!(until(|| !c.is_alive()).await, "the end of the connection is seen without a request");
    c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(fake.connections(), 3, "closed without a word");
    // An idle timeout on the server's side.
    fake.close_all();
    assert!(until(|| !c.is_alive()).await);
    let r = c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!((r.status, fake.connections()), (200, 4));
    assert_eq!(fake.requests().len(), 5, "every request was sent once");
}

/// A body gzipped and chunked as Azure sends it, one with a `Content-Length`, and one both
/// gzipped and with a length: each is kept as it came and read back as the server meant it.
#[tokio::test]
async fn gzip_chunked_and_content_length() {
    let rows: String = (0..20_000).map(|i| format!("[{i},\"row {i}\"],")).collect();
    let json = format!("{{\"tables\":[{{\"rows\":[{}]}}]}}", rows.trim_end_matches(','));
    let sent = json.clone();
    let fake = FakeHttps::start(move |req| match req.path.as_str() {
        "/gzip-chunked" => Answer::json(200, sent.clone()).gzip().chunked_by(1000),
        "/gzip" => Answer::json(200, sent.clone()).gzip(),
        _ => Answer::json(200, sent.clone()),
    });
    let mut c = client(&fake);
    let r = c.send(&Request::get("/gzip-chunked", LIMIT)).await.unwrap();
    assert_eq!((r.body.encoding(), r.header("content-encoding"), r.header("transfer-encoding")), (Encoding::Gzip, Some("gzip"), Some("chunked")));
    assert!(r.body.len() < json.len() / 3, "kept compressed: {} bytes", r.body.len());
    assert_eq!(text(&r), json);
    let parsed: serde_json::Value = serde_json::from_reader(r.body.reader(u64::MAX)).unwrap();
    assert_eq!(parsed["tables"][0]["rows"][19_999][1], "row 19999");
    let r = c.send(&Request::get("/gzip", LIMIT)).await.unwrap();
    assert_eq!((r.body.encoding(), text(&r) == json), (Encoding::Gzip, true));
    let r = c.send(&Request::get("/plain", LIMIT)).await.unwrap();
    assert_eq!((r.body.encoding(), r.body.len(), r.header("content-length")), (Encoding::Identity, json.len(), Some(json.len().to_string().as_str())));
    assert_eq!(text(&r), json);
    assert_eq!(fake.connections(), 1);
    assert!(fake.requests().iter().all(|r| r.header("accept-encoding") == Some("gzip")));
}

/// An answer larger than the cap is an error, whether its length came first or it grew in
/// chunks; one of exactly the cap is read. The connection of a refused one is not reused.
#[tokio::test]
async fn the_size_cap_holds() {
    let fake = FakeHttps::start(|req| match req.path.as_str() {
        "/chunked" => Answer::json(200, "x".repeat(10_000)).chunked_by(1000),
        _ => Answer::json(200, "x".repeat(10_000)),
    });
    let mut c = client(&fake);
    for path in ["/length", "/chunked"] {
        let e = c.send(&Request::get(path, 9_999)).await.unwrap_err();
        assert_eq!(e.stage, Stage::Query, "{path}");
        assert!(e.message.contains("larger than") && e.message.contains("not read to its end"), "{}", e.message);
        assert!(!c.is_alive());
    }
    let r = c.send(&Request::get("/chunked", 10_000)).await.unwrap();
    assert_eq!(r.body.len(), 10_000);
    assert_eq!(fake.connections(), 3);
}

/// A chunked answer, as Azure sends every one, is held in no more than its length: the caller
/// counts that length against the result's memory budget, while a buffer left as it grew
/// (doubling) would hold up to twice as much. Its buffer never grows past the cap either.
#[tokio::test]
async fn a_chunked_answer_holds_no_more_than_it_counts() {
    let size = 33 * 1024 * 1024 + 1;
    let fake = FakeHttps::start(move |_| Answer::json(200, vec![b'x'; size]).chunked_by(64 * 1024));
    let mut c = client(&fake);
    for limit in [LIMIT, size] {
        let r = c.send(&Request::get("/big", limit)).await.unwrap();
        let counted = r.body.len();
        assert_eq!(counted, size);
        let held = r.body.held();
        assert_eq!(held, counted, "{counted} bytes are counted against the budget, but the buffer holds {held}");
    }
}

/// Cancel is dropping the request: the connection goes with it, the server sees it closed, and
/// the next request comes on a new one. Before the answer began and in the middle of it.
#[tokio::test]
async fn a_dropped_request_is_not_reused() {
    let fake = FakeHttps::start(|req| match req.path.as_str() {
        "/stall" => Answer::json(200, "y".repeat(100_000)).stall(),
        "/slow" => Answer::new(200).delay(Duration::from_secs(30)),
        _ => Answer::json(200, "{}"),
    });
    let mut c = client(&fake);
    c.send(&Request::get("/warm", LIMIT)).await.unwrap();
    for (n, path) in [(1, "/stall"), (2, "/slow")] {
        let sent = fake.requests().len();
        let r = tokio::time::timeout(Duration::from_millis(300), c.send(&Request::get(path, LIMIT))).await;
        assert!(r.is_err(), "{path} is still under way when dropped");
        assert_eq!(fake.requests().len(), sent + 1, "{path} reached the server");
        assert!(!c.is_alive());
        assert!(until(|| fake.ended() == n).await, "the server sees the connection of {path} closed");
        let r = c.send(&Request::get("/after", LIMIT)).await.unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(fake.requests().last().unwrap().connection, n + 1, "a new connection after {path}");
    }
}

/// The request as sent: method, path under the endpoint's base, the JSON body, the caller's
/// headers and the client's own. The answer's headers are there to read.
#[tokio::test]
async fn the_request_goes_as_built() {
    let fake = FakeHttps::start(|_| Answer::json(429, "{}").header("Retry-After", "7").header("Preference-Applied", "wait=180"));
    let base = format!("{}/v1/", fake.url());
    let mut c = Client::new(&base, Route::Direct, Some(fake.ca_file().to_str().unwrap()), &ProxyEnv::none()).unwrap();
    let token = Secret::new("eyJ0eXAiOiJKV1QifQ.e30.c2lnbmF0dXJl");
    let body = r#"{"query":"print 1","timespan":"2026-12-01T00:00:00Z/2026-12-02T00:00:00Z"}"#;
    let request = Request::post_json("/workspaces/w-1/query?x=1", body.as_bytes().to_vec(), LIMIT)
        .header("Prefer", "wait=180,include-render=true,include-statistics=true")
        .bearer(&token);
    let r = c.send(&request).await.unwrap();
    assert_eq!((r.status, r.header("retry-after"), r.header("Preference-Applied")), (429, Some("7"), Some("wait=180")));
    let sent = &fake.requests()[0];
    assert_eq!((sent.method.as_str(), sent.path.as_str(), sent.text().as_str()), ("POST", "/v1/workspaces/w-1/query?x=1", body));
    assert_eq!(sent.header("host"), Some(format!("localhost:{}", fake.port()).as_str()));
    assert_eq!(sent.header("authorization"), Some("Bearer eyJ0eXAiOiJKV1QifQ.e30.c2lnbmF0dXJl"));
    assert_eq!(sent.header("content-type"), Some("application/json"));
    assert_eq!(sent.header("content-length"), Some(body.len().to_string().as_str()));
    assert_eq!(sent.header("prefer"), Some("wait=180,include-render=true,include-statistics=true"));
    assert_eq!(sent.header("accept-encoding"), Some("gzip"));
    assert!(sent.header("user-agent").is_some_and(|a| a.starts_with("Kvero/")));
    let get = Request::get("/apps/a-1/metadata", LIMIT);
    c.send(&get).await.unwrap();
    let sent = &fake.requests()[1];
    assert_eq!((sent.method.as_str(), sent.path.as_str(), sent.header("authorization"), sent.body.len()), ("GET", "/v1/apps/a-1/metadata", None, 0));
}

/// The token is in no `Debug` output: not of our request, not of the one hyper sends, where
/// its header is marked sensitive.
#[test]
fn the_token_is_not_in_debug() {
    let token = Secret::new("eyJhbGciOi.secret-token-value.sig");
    let endpoint = Endpoint::parse("https://api.loganalytics.azure.com").unwrap();
    let request = Request::post_json("/v1/workspaces/w/query", "{}", LIMIT).header("Prefer", "wait=180").bearer(&token);
    let built = request.build(&endpoint).unwrap();
    assert!(built.headers()[AUTHORIZATION].is_sensitive());
    for shown in [format!("{request:?}"), format!("{request:#?}"), format!("{built:?}"), format!("{:?}", built.headers())] {
        assert!(!shown.contains("secret-token-value"), "{shown}");
    }
    // Nor the body of ours, whose query may hold a hidden string.
    let hidden = Request::post_json("/q", r#"{"query":"print h'topsecret'"}"#, LIMIT);
    assert!(!format!("{hidden:?}").contains("topsecret"), "{hidden:?}");
    // A header the caller names Authorization is marked as well.
    let by_hand = Request::get("/", LIMIT).header("Authorization", "Bearer by-hand-token").build(&endpoint).unwrap();
    assert!(!format!("{by_hand:?}").contains("by-hand-token"));
}

/// The certificate is always checked: against the system's roots when no `tls_ca` is given,
/// which do not have the test's CA; against another CA; and for the name it is for.
#[tokio::test]
async fn a_bad_certificate_is_refused() {
    let fake = FakeHttps::start(|_| Answer::new(200));
    let other = FakeHttps::start(|_| Answer::new(200));
    let wrong_ca = other.ca_file();
    for (url, ca, why) in [
        (fake.url(), None, "the system's roots"),
        (fake.url(), Some(wrong_ca.to_str().unwrap()), "another CA"),
        (format!("https://127.0.0.1:{}", fake.port()), Some(fake.ca_file().to_str().unwrap()), "a name it is not for"),
    ] {
        let mut c = Client::new(&url, Route::Direct, ca, &ProxyEnv::none()).unwrap();
        let e = c.send(&Request::get("/", LIMIT)).await.unwrap_err();
        assert_eq!(e.stage, Stage::Tls, "{why}: {}", e.message);
        assert!(e.message.contains("was not accepted"), "{why}: {}", e.message);
    }
    assert!(fake.requests().is_empty(), "no request went out");
    let r = client(&fake).send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(r.status, 200, "with its tls_ca");
    let e = Client::new(&fake.url(), Route::Direct, Some("/nonexistent/ca.pem"), &ProxyEnv::none()).err().unwrap();
    assert_eq!(e.stage, Stage::Tls);
}

/// A connection test opens the connection at once, stage by stage; the request after it takes
/// that connection.
#[tokio::test]
async fn connect_reports_its_stages() {
    let fake = FakeHttps::start(|_| Answer::new(204));
    let mut c = client(&fake);
    let mut stages = Vec::new();
    c.connect(&mut |s| stages.push(s)).await.unwrap();
    assert_eq!(stages, [Stage::Tcp, Stage::Tls]);
    let r = c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!((r.status, r.body.is_empty(), fake.connections()), (204, true, 1));
}

/// Through a proxy: a `CONNECT` tunnel with the credentials of the proxy URL, which reach the
/// proxy and nothing else; TLS goes on to the server inside it. Wrong or missing credentials,
/// and a proxy that is not there, are errors that name the proxy by its host and port only.
#[tokio::test]
async fn through_a_proxy_with_credentials() {
    let fake = FakeHttps::start(|_| Answer::json(200, "{}"));
    let password = "pa:ss@w0rd/#1";
    let proxy = FakeProxy::start(Some(("ann", password)));
    let target = format!("localhost:{}", fake.port());
    let mut c = client_with(&fake, &ProxyEnv::new(Some(&proxy.url_with("ann", password)), None));
    for _ in 0..2 {
        assert_eq!(c.send(&Request::get("/", LIMIT)).await.unwrap().status, 200);
    }
    assert_eq!(proxy.tunnels(), [Tunnel { target: target.clone(), credentials: Some(format!("ann:{password}")), status: 200 }], "one tunnel, kept");
    assert!(fake.requests().iter().all(|r| r.header("proxy-authorization").is_none()), "the credentials go to the proxy only");

    let at = format!("127.0.0.1:{}", proxy.port());
    let errors = [
        (ProxyEnv::new(Some(&proxy.url_with("ann", "wrong-w0rd")), None), "did not accept the user name and password"),
        (ProxyEnv::new(Some(&proxy.url()), None), "wants a user name and password"),
    ];
    for (env, said) in errors {
        let e = client_with(&fake, &env).send(&Request::get("/", LIMIT)).await.unwrap_err();
        assert_eq!(e.stage, Stage::Tcp);
        assert!(e.message.contains(&format!("the proxy {at} ")) && e.message.contains(said), "{}", e.message);
        assert!(!e.message.contains("w0rd") && !e.message.contains("ann"), "{}", e.message);
    }
    let gone = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let e =
        client_with(&fake, &ProxyEnv::new(Some(&format!("http://ann:{password}@127.0.0.1:{gone}")), None)).send(&Request::get("/", LIMIT)).await.unwrap_err();
    assert_eq!(e.stage, Stage::Tcp);
    assert!(e.message.starts_with(&format!("the proxy 127.0.0.1:{gone} (HTTPS_PROXY) cannot be reached")), "{}", e.message);
    assert!(!e.message.contains("w0rd") && !e.message.contains("ann:"), "{}", e.message);
}

/// `NO_PROXY` names the host: the request goes directly, the proxy never sees it.
#[tokio::test]
async fn no_proxy_goes_direct() {
    let fake = FakeHttps::start(|_| Answer::new(200));
    let proxy = FakeProxy::start(None);
    for no_proxy in ["localhost".to_string(), ".localhost".to_string(), format!("example.com, localhost:{}", fake.port())] {
        let mut c = client_with(&fake, &ProxyEnv::new(Some(&proxy.url()), Some(&no_proxy)));
        assert_eq!(c.send(&Request::get("/", LIMIT)).await.unwrap().status, 200, "{no_proxy}");
    }
    assert!(proxy.tunnels().is_empty());
    let mut c = client_with(&fake, &ProxyEnv::new(Some(&proxy.url()), Some("localhost:1")));
    c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(proxy.tunnels().len(), 1, "another port is not named");
}

/// An answer in an encoding that was not asked for cannot be read: an error, not garbage.
#[tokio::test]
async fn an_unknown_encoding_is_an_error() {
    let fake = FakeHttps::start(|_| Answer::json(200, "{}").header("Content-Encoding", "br"));
    let e = client(&fake).send(&Request::get("/", LIMIT)).await.unwrap_err();
    assert_eq!((e.stage, e.message.as_str()), (Stage::Driver, "localhost answered in an encoding that was not asked for (br)"));
}

/// A server that is not there is a connection error with its address.
#[tokio::test]
async fn a_server_that_is_not_there() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut c = Client::new(&format!("https://127.0.0.1:{port}"), Route::Direct, None, &ProxyEnv::none()).unwrap();
    let e = c.send(&Request::get("/", LIMIT)).await.unwrap_err();
    assert_eq!(e.stage, Stage::Tcp);
    assert!(e.message.starts_with(&format!("cannot connect to 127.0.0.1:{port}")), "{}", e.message);
}

/// The endpoint: `https://` only, a port and a base path when given, an IPv6 address in
/// brackets; anything else says what is wrong. It is read as the profile's check reads it
/// (`kvero_core::config::HttpsEndpoint`), so port 0 and white space inside it are refused here
/// too.
#[test]
fn endpoints_are_read() {
    let e = Endpoint::parse("https://api.loganalytics.azure.com").unwrap();
    assert_eq!((e.host.as_str(), e.port, e.base.as_str(), e.host_header()), ("api.loganalytics.azure.com", 443, "", "api.loganalytics.azure.com".to_string()));
    let e = Endpoint::parse(" HTTPS://Localhost:8443/la/ ").unwrap();
    assert_eq!((e.host.as_str(), e.port, e.base.as_str(), e.host_header()), ("localhost", 8443, "/la", "localhost:8443".to_string()));
    let e = Endpoint::parse("https://[::1]:9/").unwrap();
    assert_eq!((e.host.as_str(), e.port, e.host_header()), ("::1", 9, "[::1]:9".to_string()));
    for (url, why) in [
        ("http://api.loganalytics.azure.com", "is not an https:// URL"),
        ("api.loganalytics.azure.com", "is not an https:// URL"),
        ("https://", "names no host"),
        ("https://h:x", "has a port that is not a number from 1 to 65535"),
        ("https://h:0", "has a port that is not a number from 1 to 65535"),
        ("https://h:+443", "has a port that is not a number from 1 to 65535"),
        ("https://local host", "has white space or a control character in it"),
        ("https://[h]:443", "does not write its IPv6 address as [address] or [address]:port"),
        ("https://h/x?y=1", "has a query or a fragment, which an endpoint cannot have"),
    ] {
        let e = Endpoint::parse(url).unwrap_err();
        assert_eq!((e.stage, e.message), (Stage::Tcp, format!("the endpoint \"{url}\" {why}")));
    }
    // A URL that may hold a password is not repeated.
    for (url, why) in [("https://u:hunter2@h", "has a user name in it, which an endpoint cannot have"), ("http://u:hunter2@h", "is not an https:// URL")] {
        let e = Endpoint::parse(url).unwrap_err();
        assert_eq!(e.message, format!("the endpoint {why}"));
    }
    let e = Request::get("no-slash", LIMIT).build(&Endpoint::parse("https://h").unwrap()).unwrap_err();
    assert_eq!(e.stage, Stage::Driver);
}

/// Through an SSH channel: the SSH host opens the connection to the endpoint, the proxy of the
/// environment is not used, the connection is kept as a direct one is, and a dropped request
/// closes its channel.
#[tokio::test]
async fn through_an_ssh_channel() {
    let fake = FakeHttps::start(|req| match req.path.as_str() {
        "/stall" => Answer::json(200, "z".repeat(50_000)).stall(),
        _ => Answer::json(200, "{}").gzip().chunked(),
    });
    let proxy = FakeProxy::start(None);
    let (ssh_port, channels) = ssh_host::start().await;
    let dir = tempfile::tempdir().unwrap();
    let env = kvero_ssh::SshEnv { local_user: "tester".into(), ..kvero_ssh::SshEnv::isolated(dir.path()) };
    let prompter = kvero_ssh::testing::ScriptedPrompter::new(kvero_ssh::HostKeyDecision::AcceptOnce);
    let manager = kvero_ssh::SshManager::new(env, kvero_ssh::SshOptions::default(), Arc::new(prompter));
    let mut profile = kvero_ssh::SshProfile::new("hop", "127.0.0.1", kvero_ssh::SshAuth::Password { password: Some(Secret::new(ssh_host::PASSWORD)) });
    profile.port = Some(ssh_port);
    let route = Route::Ssh { manager: manager.clone(), profile: Box::new(profile), name: "telemetry".into() };
    let mut c = Client::new(&fake.url(), route, Some(fake.ca_file().to_str().unwrap()), &ProxyEnv::new(Some(&proxy.url()), None)).unwrap();
    let mut stages = Vec::new();
    c.connect(&mut |s| stages.push(s)).await.unwrap();
    assert_eq!(stages, [Stage::SshAuth, Stage::Channel, Stage::Tls]);
    for _ in 0..2 {
        let r = c.send(&Request::get("/", LIMIT)).await.unwrap();
        assert_eq!((r.status, text(&r).as_str()), (200, "{}"));
    }
    let to = format!("localhost:{}", fake.port());
    assert_eq!(*channels.lock().unwrap(), std::slice::from_ref(&to), "one channel, to the endpoint's name, kept");
    assert!(proxy.tunnels().is_empty(), "no proxy through SSH");
    assert!(tokio::time::timeout(Duration::from_millis(300), c.send(&Request::get("/stall", LIMIT))).await.is_err());
    assert!(until(|| fake.ended() == 1).await, "the dropped request's channel is closed");
    c.send(&Request::get("/", LIMIT)).await.unwrap();
    assert_eq!(*channels.lock().unwrap(), [to.clone(), to]);
    manager.close_all().await;
}

/// An SSH host in this process: user `tester` logs in with [`ssh_host::PASSWORD`], and each
/// `direct-tcpip` channel to `localhost` is piped to that port on 127.0.0.1; the channels asked
/// for are recorded.
mod ssh_host {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::server::{self, Auth, Msg};
    use russh::{Channel, ChannelOpenFailure, MethodKind, MethodSet};

    pub(super) const PASSWORD: &str = "ssh-test-pw";

    type Channels = Arc<Mutex<Vec<String>>>;

    struct Host {
        channels: Channels,
    }

    impl server::Handler for Host {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(if user == "tester" && password == PASSWORD { Auth::Accept } else { Auth::Reject { proceed_with_methods: None, partial_success: false } })
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host: &str,
            port: u32,
            _originator: &str,
            _originator_port: u32,
            reply: server::ChannelOpenHandle,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.lock().unwrap().push(format!("{host}:{port}"));
            let target = match (host, u16::try_from(port)) {
                ("localhost", Ok(port)) => tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok(),
                _ => None,
            };
            match target {
                Some(mut target) => {
                    reply.accept().await;
                    tokio::spawn(async move {
                        let mut stream = channel.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut target).await;
                    });
                }
                None => reply.reject(ChannelOpenFailure::Other { code: 2, reason: "Connection refused".into() }).await,
            }
            Ok(())
        }
    }

    /// Starts the host on a port of 127.0.0.1, on the test's runtime: its port, and the
    /// channels it will be asked for.
    pub(super) async fn start() -> (u16, Channels) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let channels = Channels::default();
        let config = Arc::new(server::Config {
            keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&[9; 32]))],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            methods: MethodSet::from(&[MethodKind::Password][..]),
            ..Default::default()
        });
        let recorded = channels.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let host = Host { channels: recorded.clone() };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, socket, host).await {
                        let _ = running.await;
                    }
                });
            }
        });
        (port, channels)
    }
}
