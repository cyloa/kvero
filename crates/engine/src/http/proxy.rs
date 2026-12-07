//! The proxy the environment names for HTTPS (`HTTPS_PROXY`, `NO_PROXY`), and the `CONNECT`
//! tunnel through it. TLS still goes end to end: the proxy only passes the bytes on.
//!
//! A proxy URL with `user:password@` in it counts as a password (CLAUDE.md): the credentials are
//! taken out into a [`Secret`] at once, the variable's text is wiped, and no message names more of
//! the proxy than its host and port.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use kvero_core::config::{Authority, AuthorityError};
use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::Secret;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroize;

use crate::session::{self, Route, Transport};

/// How long the proxy may take to open the tunnel, the connection to it included.
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);

/// The most a proxy's answer to `CONNECT` may have before its end.
const MAX_HEAD: usize = 16 * 1024;

/// The proxy settings for HTTPS: the proxy of `HTTPS_PROXY`, and the hosts `NO_PROXY` reaches
/// without it. The app reads them from its environment ([`ProxyEnv::from_env`], what
/// [`EngineOptions::new`](crate::EngineOptions::new) does); a test gives its own, none unless
/// it tests the proxy, so that the developer's proxy settings change no test.
#[derive(Clone, Debug, Default)]
pub struct ProxyEnv {
    /// The proxy, or why its URL cannot be used (said only when a request would go through it).
    proxy: Option<Result<Proxy, &'static str>>,
    /// `NO_PROXY` as it is: a list of names, addresses and networks, separated by commas.
    no_proxy: String,
}

impl ProxyEnv {
    /// The settings of this process's environment: `https_proxy`, else `HTTPS_PROXY`, and
    /// `no_proxy`, else `NO_PROXY`, the lower-case names first as curl takes them. The text of
    /// the proxy variable is wiped once it is read.
    pub fn from_env() -> ProxyEnv {
        let var = |names: [&str; 2]| names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()));
        let mut proxy = var(["https_proxy", "HTTPS_PROXY"]);
        let no_proxy = var(["no_proxy", "NO_PROXY"]);
        let env = ProxyEnv::new(proxy.as_deref(), no_proxy.as_deref());
        proxy.zeroize();
        env
    }

    /// The settings that `https_proxy` and `no_proxy`, as those variables would hold them, give.
    pub fn new(https_proxy: Option<&str>, no_proxy: Option<&str>) -> ProxyEnv {
        let proxy = https_proxy.map(str::trim).filter(|p| !p.is_empty()).map(Proxy::parse);
        ProxyEnv { proxy, no_proxy: no_proxy.unwrap_or_default().to_owned() }
    }

    /// No proxy: every host is reached directly.
    pub fn none() -> ProxyEnv {
        ProxyEnv::default()
    }

    /// The proxy a connection to `host:port` goes through: none without one, or when
    /// `NO_PROXY` names the host. A proxy URL that cannot be used is an error then, which does
    /// not show it.
    pub(crate) fn proxy_for(&self, host: &str, port: u16) -> Result<Option<Proxy>, DbError> {
        match &self.proxy {
            None => Ok(None),
            Some(_) if bypass(&self.no_proxy, host, port) => Ok(None),
            Some(Ok(p)) => Ok(Some(p.clone())),
            Some(Err(why)) => Err(DbError::new(Stage::Tcp, format!("HTTPS_PROXY is not a proxy URL Kvero can use: {why}"))),
        }
    }
}

/// An HTTP proxy: where it is, and the `Proxy-Authorization` value its URL's credentials give.
#[derive(Clone)]
pub(crate) struct Proxy {
    host: String,
    port: u16,
    /// `Basic …` of the URL's `user:password`.
    authorization: Option<Secret>,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy").field("host", &self.host).field("port", &self.port).field("credentials", &self.authorization.is_some()).finish()
    }
}

impl Proxy {
    /// `[http://][user[:password]@]host[:port][/]`; the port defaults to 80, as for any
    /// `http://` URL. User and password may be percent-encoded. The error says what is wrong
    /// without repeating any of it.
    fn parse(url: &str) -> Result<Proxy, &'static str> {
        let rest = match url.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => rest,
            Some(_) => return Err("only an http:// proxy is supported"),
            None => url,
        };
        // A password may hold '/', '?' or '#' that were not encoded, so the credentials end at
        // the last '@', and only what follows them is cut at the path.
        let (credentials, rest) = match rest.rfind('@') {
            Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
            None => (None, rest),
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("its host holds white space or control characters");
        }
        let Authority { host, port } = Authority::parse(authority).map_err(|e| match e {
            AuthorityError::Port => "its port is not a number from 1 to 65535",
            AuthorityError::Brackets => "it does not write its IPv6 address as [address] or [address]:port",
        })?;
        if host.is_empty() {
            return Err("it names no host");
        }
        let authorization = credentials.map(basic).transpose()?;
        Ok(Proxy { host: host.to_ascii_lowercase(), port: port.unwrap_or(80), authorization })
    }

    /// `host:port`, the only part of the proxy a message shows.
    fn name(&self) -> String {
        authority(&self.host, self.port)
    }
}

/// `host:port` as a request line and a `Host` header write it: an IPv6 address in brackets.
pub(super) fn authority(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// The `Proxy-Authorization` value of `user[:password]` from a URL, percent-decoded. The
/// decoded text is wiped once it is encoded.
fn basic(credentials: &str) -> Result<Secret, &'static str> {
    let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
    let mut plain = percent_decode(user).ok_or("its user name is not percent-encoded properly")?;
    plain.push(b':');
    let mut p = percent_decode(password).ok_or("its password is not percent-encoded properly")?;
    plain.extend_from_slice(&p);
    p.zeroize();
    let mut value = String::with_capacity(6 + plain.len().div_ceil(3) * 4);
    value.push_str("Basic ");
    base64(&plain, &mut value);
    plain.zeroize();
    Ok(Secret::new(value))
}

fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Standard base64 with padding, appended to `out`.
fn base64(data: &[u8], out: &mut String) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char } else { '=' });
        }
    }
}

/// Whether `NO_PROXY` reaches `host:port` without the proxy. Its entries, separated by commas:
/// `*` for every host; a name, which takes the name itself and every name under it (`.` or `*.`
/// in front changes nothing); an IP address, or a network as `address/bits`, which take a host
/// written as an address; any of these with `:port` for that port only. Names are compared
/// without case and never looked up. As in curl, a host written as an address is matched
/// against the addresses and networks only: an entry such as `0.0.1` or `192.168.` is a name,
/// and the end of `10.0.0.1` or `10.0.192.168` is not a name under it.
pub(super) fn bypass(no_proxy: &str, host: &str, port: u16) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    let ip = host.parse::<IpAddr>().ok();
    no_proxy.split([',', ' ']).map(str::trim).filter(|e| !e.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        let Some((spec, entry_port)) = entry_parts(entry) else { return false };
        if entry_port.is_some_and(|p| p != port) {
            return false;
        }
        if let Some(net) = network(&spec) {
            return ip.is_some_and(|ip| in_network(ip, net));
        }
        let name = spec.trim_start_matches('*').trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
        ip.is_none() && !name.is_empty() && (host == name || host.strip_suffix(&name).is_some_and(|rest| rest.ends_with('.')))
    })
}

/// An entry of `NO_PROXY` as what it names and its port. `[v6]:port`, `[v6]/bits` and `[v6]`
/// lose their brackets; a bare IPv6 address or network is not split at its colons. `None` for
/// a port that is not one ([`Authority::parse`]).
fn entry_parts(entry: &str) -> Option<(String, Option<u16>)> {
    if let Some(v6) = entry.strip_prefix('[')
        && let Some((addr, after)) = v6.split_once(']')
        && after.starts_with('/')
    {
        addr.parse::<std::net::Ipv6Addr>().ok()?;
        return Some((format!("{addr}{after}"), None));
    }
    if network(entry).is_some() {
        return Some((entry.to_owned(), None));
    }
    let Authority { host, port } = Authority::parse(entry).ok()?;
    Some((host.to_owned(), port))
}

/// An address (`10.0.0.1`, `::1`) or a network (`10.0.0.0/8`) as an address and its prefix
/// length.
fn network(entry: &str) -> Option<(IpAddr, u8)> {
    let (addr, bits) = match entry.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u8>().ok()?)),
        None => (entry, None),
    };
    let addr: IpAddr = addr.parse().ok()?;
    let max = if addr.is_ipv4() { 32 } else { 128 };
    let bits = bits.unwrap_or(max);
    (bits <= max).then_some((addr, bits))
}

fn in_network(ip: IpAddr, (net, bits): (IpAddr, u8)) -> bool {
    let shift = |len: u32| if bits == 0 { 0 } else { u128::MAX << (len - u32::from(bits)) };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = shift(32) as u32;
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = shift(128);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// A stream to `host:port` through `proxy`'s `CONNECT` tunnel, with its credentials when the
/// URL had some. The errors name the proxy by its host and port only.
pub(super) async fn tunnel(proxy: &Proxy, host: &str, port: u16) -> Result<Transport, DbError> {
    let at = proxy.name();
    let target = authority(host, port);
    let open = async {
        let mut s = session::open_stream(&Route::Direct, &proxy.host, proxy.port)
            .await
            .map_err(|e| DbError::new(e.stage, format!("the proxy {at} (HTTPS_PROXY) cannot be reached: {}", e.message)))?;
        let mut request = zeroize::Zeroizing::new(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n").into_bytes());
        if let Some(a) = &proxy.authorization {
            request.extend_from_slice(b"Proxy-Authorization: ");
            request.extend_from_slice(a.expose().as_bytes());
            request.extend_from_slice(b"\r\n");
        }
        request.extend_from_slice(b"\r\n");
        let written = s.write_all(&request).await;
        drop(request);
        let lost = |e: std::io::Error| DbError::new(Stage::Tcp, format!("the proxy {at} closed the connection: {}", e.kind()));
        written.map_err(lost)?;
        let status = read_status(&mut s).await.map_err(lost)?;
        match status {
            Some(200..=299) => Ok(s),
            Some(407) if proxy.authorization.is_some() => {
                Err(DbError::new(Stage::Tcp, format!("the proxy {at} did not accept the user name and password of HTTPS_PROXY (407)")))
            }
            Some(407) => Err(DbError::new(
                Stage::Tcp,
                format!("the proxy {at} wants a user name and password (407): give them in HTTPS_PROXY, as http://user:password@host:port"),
            )),
            Some(code) => Err(DbError::new(Stage::Tcp, format!("the proxy {at} refused the tunnel to {target} ({code})"))),
            None => Err(DbError::new(Stage::Tcp, format!("the proxy {at} did not answer as an HTTP proxy"))),
        }
    };
    match tokio::time::timeout(TUNNEL_TIMEOUT, open).await {
        Ok(r) => r,
        Err(_) => Err(DbError::new(Stage::Tcp, format!("the proxy {at} did not open the tunnel within {} s", TUNNEL_TIMEOUT.as_secs()))),
    }
}

/// Reads the proxy's answer up to the empty line that ends its head, a byte at a time so that
/// nothing of the tunnel behind it is taken, and returns its status; `None` when it is not an
/// HTTP answer.
async fn read_status(s: &mut Transport) -> std::io::Result<Option<u16>> {
    let mut head = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && !head.ends_with(b"\n\n") {
        if head.len() >= MAX_HEAD {
            return Ok(None);
        }
        if s.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.push(byte[0]);
    }
    let line = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split_whitespace();
    Ok(match (parts.next(), parts.next()) {
        (Some(v), Some(code)) if v.starts_with("HTTP/1.") => code.parse().ok(),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> Proxy {
        Proxy::parse(url).unwrap()
    }

    /// The credentials go into the `Basic` value, percent-decoded; the rest of the URL gives the
    /// host and port, 80 unless said. The `Debug` of a proxy says only whether it has any.
    #[test]
    fn a_proxy_url_is_parsed() {
        let p = parsed("http://ann:s3cr%40t%2F@Proxy.Corp:3128/");
        assert_eq!((p.host.as_str(), p.port), ("proxy.corp", 3128));
        // "ann:s3cr@t/" in base64.
        assert_eq!(p.authorization.as_ref().map(Secret::expose), Some("Basic YW5uOnMzY3JAdC8="));
        assert!(!format!("{p:?}").contains("YW5u"), "{p:?}");
        let p = parsed("proxy.corp");
        assert_eq!((p.host.as_str(), p.port, p.authorization.is_none()), ("proxy.corp", 80, true));
        let p = parsed("http://[::1]:8080");
        assert_eq!((p.host.as_str(), p.port, p.name()), ("::1", 8080, "[::1]:8080".to_string()));
        // A password with '/', '@' and '#' not encoded, as people write them.
        let p = parsed("http://bob:a/b@c#d@10.1.2.3:3128");
        assert_eq!((p.host.as_str(), p.port), ("10.1.2.3", 3128));
        assert_eq!(p.authorization.as_ref().map(Secret::expose), Some("Basic Ym9iOmEvYkBjI2Q="));
        assert_eq!(parsed("http://user@h:1").authorization.as_ref().map(Secret::expose), Some("Basic dXNlcjo="));
    }

    /// What cannot be used says why, and none of it repeats the URL.
    #[test]
    fn a_bad_proxy_url_says_why_without_itself() {
        for (url, why) in [
            ("socks5://u:hunter2@h:1080", "only an http:// proxy is supported"),
            ("https://u:hunter2@h:443", "only an http:// proxy is supported"),
            ("http://u:hunter2@h:port", "its port is not a number from 1 to 65535"),
            ("http://u:hunter2@h:0", "its port is not a number from 1 to 65535"),
            ("http://u:hunter2@[h]:3128", "it does not write its IPv6 address as [address] or [address]:port"),
            ("http://u:hunter2@::1", "it does not write its IPv6 address as [address] or [address]:port"),
            ("http://u:hunter2@fe80::443", "it does not write its IPv6 address as [address] or [address]:port"),
            ("http://u:hunter2@h:8080:3128", "it does not write its IPv6 address as [address] or [address]:port"),
            ("http://u:hunter2@proxy corp:3128", "its host holds white space or control characters"),
            ("http://u:hunter2@:3128", "it names no host"),
            ("http://u:hunter2%zz@h:3128", "its password is not percent-encoded properly"),
        ] {
            assert_eq!(Proxy::parse(url).err(), Some(why), "{url}");
            let e = ProxyEnv::new(Some(url), None).proxy_for("api.loganalytics.io", 443).unwrap_err();
            assert_eq!((e.stage, e.message.as_str()), (Stage::Tcp, format!("HTTPS_PROXY is not a proxy URL Kvero can use: {why}").as_str()));
            assert!(!e.message.contains("hunter2"));
        }
        assert!(ProxyEnv::new(Some("socks5://h"), Some("*")).proxy_for("x", 443).unwrap().is_none(), "not used, so no error");
    }

    #[test]
    fn base64_as_rfc_4648_says() {
        for (plain, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
        {
            let mut out = String::new();
            base64(plain.as_bytes(), &mut out);
            assert_eq!(out, encoded, "{plain}");
        }
    }

    /// `NO_PROXY`: `*`; a name with every name under it, with or without a dot in front, any
    /// case; an address or a network for a host written as one; a port where given.
    #[test]
    fn no_proxy_names_hosts_networks_and_ports() {
        let list = "localhost, .internal.example,*.corp.example, Contoso.COM:8443,10.0.0.0/8,::1,[fd00::]/8";
        for (host, port, direct) in [
            ("localhost", 443, true),
            ("api.internal.example", 443, true),
            ("internal.example", 443, true),
            ("a.b.corp.example", 443, true),
            ("contoso.com", 8443, true),
            ("api.contoso.com", 8443, true),
            ("contoso.com", 443, false),
            ("notcontoso.com", 8443, false),
            ("10.4.5.6", 443, true),
            ("11.4.5.6", 443, false),
            ("::1", 443, true),
            ("[::1]", 443, true),
            ("fd12::5", 443, true),
            ("api.loganalytics.io", 443, false),
            ("LOCALHOST.", 443, true),
        ] {
            assert_eq!(bypass(list, host, port), direct, "{host}:{port}");
        }
        assert!(bypass("*", "anything", 1));
        assert!(!bypass("", "anything", 1));
        assert!(!bypass("10.0.0.0/8", "ten.example", 443), "names are not looked up");
        assert!(bypass("[::1]:8443", "::1", 8443) && !bypass("[::1]:8443", "::1", 443));
        assert!(bypass("[::1]:", "::1", 443));
        assert!(!bypass("[::1]:0", "::1", 0) && !bypass("[::1]:+443", "::1", 443));
        assert!(!bypass("[example.com]:443", "example.com", 443));
    }

    /// A name entry takes names only, as curl has it: a host written as an address is not
    /// matched by the end of its text (`0.0.1` is not a name `10.0.0.1` is under), only by an
    /// address or a network.
    #[test]
    fn no_proxy_names_do_not_match_addresses() {
        for (list, host) in
            [("0.0.1", "10.0.0.1"), ("192.168.", "10.0.192.168"), (".0.1", "10.0.0.1"), ("*.1", "10.0.0.1"), ("0.1:443", "10.0.0.1"), ("1", "10.0.0.1")]
        {
            assert!(!bypass(list, host, 443), "{list} takes {host}");
        }
        for (list, host) in [("10.0.0.1", "10.0.0.1"), ("10.0.0.0/24", "10.0.0.1"), ("0.0.1, 10.0.0.1", "10.0.0.1")] {
            assert!(bypass(list, host, 443), "{list} does not take {host}");
        }
        assert!(bypass("0.0.1", "a.0.0.1", 443), "a name is still under a name that looks like an address's end");
    }

    /// The variable's proxy is used unless `NO_PROXY` names the host.
    #[test]
    fn the_proxy_is_skipped_for_no_proxy_hosts() {
        let env = ProxyEnv::new(Some("http://proxy.corp:3128"), Some("localhost"));
        assert_eq!(env.proxy_for("api.loganalytics.io", 443).unwrap().map(|p| p.name()), Some("proxy.corp:3128".to_string()));
        assert!(env.proxy_for("localhost", 4443).unwrap().is_none());
        assert!(ProxyEnv::none().proxy_for("api.loganalytics.io", 443).unwrap().is_none());
        assert!(ProxyEnv::new(Some("  "), None).proxy_for("x", 443).unwrap().is_none(), "an empty variable is none");
    }
}
