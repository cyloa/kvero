//! Where an HTTPS API is: a profile's `endpoint` (Azure Monitor Logs) and the URLs the engine's
//! HTTPS client is given. One reader for both, [`HttpsEndpoint::parse`], so that what the
//! profile's check lets through is what the client reaches, and one for a host and port,
//! [`Authority::parse`], which the client's proxy settings read too. [`endpoint_problem`] adds
//! the hosts an endpoint may name at all, as the Azure CLI's token goes with every request.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

use super::{Cloud, Connection};

/// A host and port as a URL writes them after its scheme: `host`, `host:port`, `[v6]` or
/// `[v6]:port`. Of the host only its brackets are checked; it may be empty, and the caller says
/// what that means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authority<'a> {
    /// The name or address as written, an IPv6 address without its brackets.
    pub host: &'a str,
    /// The port, when one is written: `host:` with nothing after the colon names none.
    pub port: Option<u16>,
}

/// Why a host and port cannot be read ([`Authority::parse`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorityError {
    /// A `[` without an IPv6 address and the `]` after it, or something other than `:port`
    /// after the `]`.
    Brackets,
    /// A port that is not a number from 1 to 65535 in digits.
    Port,
}

impl<'a> Authority<'a> {
    /// Reads `text`. A port is digits only (no sign), and never 0, which no server listens on.
    pub fn parse(text: &'a str) -> Result<Authority<'a>, AuthorityError> {
        let (host, port) = match text.strip_prefix('[') {
            Some(v6) => {
                let (host, after) = v6.split_once(']').ok_or(AuthorityError::Brackets)?;
                if host.parse::<Ipv6Addr>().is_err() {
                    return Err(AuthorityError::Brackets);
                }
                match after {
                    "" => (host, None),
                    _ => (host, Some(after.strip_prefix(':').ok_or(AuthorityError::Brackets)?)),
                }
            }
            None => {
                let (host, port) = match text.rsplit_once(':') {
                    Some((host, port)) => (host, Some(port)),
                    None => (text, None),
                };
                if host.contains([':', '[', ']']) {
                    return Err(AuthorityError::Brackets);
                }
                (host, port)
            }
        };
        let port = match port {
            None | Some("") => None,
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => Some(p.parse::<u16>().ok().filter(|&n| n != 0).ok_or(AuthorityError::Port)?),
            Some(_) => return Err(AuthorityError::Port),
        };
        Ok(Authority { host, port })
    }
}

/// An `https://` URL that names where an API is: its host, its port, and the path its requests
/// go under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsEndpoint {
    /// The host name in lower case, or the address; an IPv6 address without its brackets.
    pub host: String,
    /// The URL's port, else 443.
    pub port: u16,
    /// The path in front of every request's, without a `/` at its end; empty for none.
    pub path: String,
}

/// Why a URL is not an [`HttpsEndpoint`]. Its text says it of "the endpoint", and never repeats
/// the URL, which may hold a password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointError {
    /// Another scheme, or none: a token never goes in the clear.
    NotHttps,
    /// White space or a control character in it.
    Space,
    QueryOrFragment,
    /// An `@`, which in front of the host would give a user name.
    User,
    NoHost,
    Authority(AuthorityError),
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EndpointError::NotHttps => "is not an https:// URL",
            EndpointError::Space => "has white space or a control character in it",
            EndpointError::QueryOrFragment => "has a query or a fragment, which an endpoint cannot have",
            EndpointError::User => "has a user name in it, which an endpoint cannot have",
            EndpointError::NoHost => "names no host",
            EndpointError::Authority(AuthorityError::Brackets) => "does not write its IPv6 address as [address] or [address]:port",
            EndpointError::Authority(AuthorityError::Port) => "has a port that is not a number from 1 to 65535",
        })
    }
}

impl HttpsEndpoint {
    /// Reads `url`: `https://` in any case, a host, a port if any ([`Authority::parse`]), and a
    /// path; white space around it is not part of it. No user or password, query, fragment,
    /// white space or control character, and no `@` anywhere, so that no reader of the URL can
    /// take a host other than this one from it.
    pub fn parse(url: &str) -> Result<HttpsEndpoint, EndpointError> {
        let url = url.trim();
        let rest = match url.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => rest,
            _ => return Err(EndpointError::NotHttps),
        };
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(EndpointError::Space);
        }
        if rest.contains(['?', '#']) {
            return Err(EndpointError::QueryOrFragment);
        }
        if rest.contains('@') {
            return Err(EndpointError::User);
        }
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let Authority { host, port } = Authority::parse(authority).map_err(EndpointError::Authority)?;
        if host.is_empty() {
            return Err(EndpointError::NoHost);
        }
        Ok(HttpsEndpoint { host: host.to_ascii_lowercase(), port: port.unwrap_or(443), path: path.trim_end_matches('/').to_owned() })
    }
}

/// The hosts an Azure Monitor Logs `endpoint` may name besides this computer, in `cloud`: that
/// cloud's query APIs. Every request takes the token `az` gives for the cloud's resource
/// ([`AzureTargetKind::resource`](super::AzureTargetKind::resource)), so an endpoint that named
/// any other host would hand that token to it.
///
/// Global Azure: Microsoft documents `api.loganalytics.azure.com` for workspaces, and
/// `api.loganalytics.io` as the name it replaces, which "will continue to be supported for the
/// foreseeable future" (<https://learn.microsoft.com/en-us/azure/azure-monitor/logs/api/access-api>),
/// and `api.applicationinsights.io` for App Insights resources
/// (<https://learn.microsoft.com/en-us/azure/azure-monitor/app/azure-ad-authentication>,
/// "Query Application Insights by using Microsoft Entra authentication"); A1 queried
/// `api.loganalytics.azure.com` and `api.applicationinsights.io`, and the two APIs take each
/// other's tokens. Azure in China: the two hosts of
/// [`AzureTargetKind::api_host`](super::AzureTargetKind::api_host).
pub fn azure_monitor_hosts(cloud: Cloud) -> &'static [&'static str] {
    match cloud {
        Cloud::Global => &["api.loganalytics.azure.com", "api.loganalytics.io", "api.applicationinsights.io"],
        Cloud::China => &["api.loganalytics.azure.cn", "api.applicationinsights.azure.cn"],
    }
}

/// Whether `url` can be the `endpoint` of a profile in `cloud` that connects directly
/// ([`endpoint_problem`]).
pub fn valid_endpoint(url: &str, cloud: Cloud) -> bool {
    endpoint_problem(url, cloud, None).is_none()
}

/// What is wrong with `url` as the `endpoint` of a profile in `cloud` that connects through the
/// SSH profile `ssh`, if any; `None` when nothing is.
/// It is an [`HttpsEndpoint`] whose host is one of `cloud`'s [`azure_monitor_hosts`] or this
/// computer (`localhost`, `127.0.0.0/8`, `::1`, for the tests' fake server), with a port and a
/// path of its own if it likes. So all it can do is name where the query API is, never send the
/// token anywhere else. Behind an SSH host `localhost` is that host's own, where any of its users
/// can listen, so a profile with `ssh` names a query API only. Another cloud's API is refused too,
/// as its token is another; the message names the `cloud` that would reach it.
pub fn endpoint_problem(url: &str, cloud: Cloud, ssh: Option<&str>) -> Option<String> {
    let Ok(endpoint) = HttpsEndpoint::parse(url) else {
        return Some("not an https:// URL of a host (and a path), without a user, query or fragment".to_string());
    };
    let host = endpoint.host.as_str();
    if azure_monitor_hosts(cloud).contains(&host) {
        return None;
    }
    if this_computer(host) {
        return ssh.map(|profile| {
            format!(
                "behind the SSH profile \"{profile}\", {host} is the SSH host's own, and what listens there would get the Azure CLI's token: \
                 leave the endpoint out, or connect without SSH"
            )
        });
    }
    let other = Cloud::ALL.into_iter().find(|&c| c != cloud && azure_monitor_hosts(c).contains(&host));
    let hint = match other {
        Some(c) => format!("; {host} is the API of {}, which cloud = \"{}\" chooses", c.label(), c.key()),
        None => String::new(),
    };
    let near = if ssh.is_none() { ", or this computer (localhost, 127.0.0.1, ::1) for tests" } else { "" };
    Some(format!(
        "the Azure CLI's token for Azure Monitor in {} would be sent to {host}: only {} may be named{near}{hint}",
        cloud.label(),
        azure_monitor_hosts(cloud).join(", ")
    ))
}

/// Whether `host` (as [`HttpsEndpoint::parse`] gives it) is this computer: `localhost`,
/// `127.0.0.0/8` or `::1`, where the tests' fake server listens.
fn this_computer(host: &str) -> bool {
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Where the Azure Resource Graph requests of profile `conn` go (the connection form's
/// "Find…"), without a `/` at the end: its cloud's Resource Manager
/// ([`Cloud::resource_manager`]), unless the profile connects directly and its `endpoint` is on
/// this computer (the tests' fake server), which then takes them too, its port and path kept.
/// Their token is for Azure Resource Manager, which can do whatever the account's roles allow,
/// so nothing a profile can write sends it anywhere else. Behind an SSH host `localhost` is that
/// host's own, not this computer, so a profile with `ssh` always goes to Resource Manager
/// (through the SSH host). An endpoint that names a host of the query API leaves them at
/// Resource Manager too, and one that names any other host, or this computer behind an SSH host,
/// is refused before a token is asked for ([`endpoint_problem`]), and gets Resource Manager here
/// as well.
pub fn resource_graph_base(conn: &Connection) -> String {
    let direct = conn.ssh.is_none();
    let local = conn.endpoint.as_deref().filter(|e| direct && HttpsEndpoint::parse(e).is_ok_and(|e| this_computer(&e.host)));
    local.unwrap_or(conn.cloud.resource_manager()).trim().trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Resource Graph goes to the cloud's Resource Manager whatever host of the query API the
    /// endpoint names, and to the endpoint only when that is this computer, its port and path
    /// kept. An endpoint the profile's check refuses sends nothing anywhere else either. Behind
    /// an SSH host a loopback endpoint is that host's: Resource Manager it is.
    #[test]
    fn resource_graph_goes_to_resource_manager_or_this_computer() {
        let profile = |cloud: Cloud, endpoint: Option<&str>, ssh: Option<&str>| {
            let mut c = Connection::new(crate::driver::Engine::AzureLogs);
            (c.cloud, c.endpoint, c.ssh) = (cloud, endpoint.map(str::to_string), ssh.map(str::to_string));
            c
        };
        for (cloud, endpoint, base) in [
            (Cloud::Global, None, "https://management.azure.com"),
            (Cloud::China, None, "https://management.chinacloudapi.cn"),
            (Cloud::Global, Some("https://api.loganalytics.azure.com"), "https://management.azure.com"),
            (Cloud::China, Some("https://api.loganalytics.azure.cn/"), "https://management.chinacloudapi.cn"),
            (Cloud::Global, Some(" https://127.0.0.1:8443/azure/ "), "https://127.0.0.1:8443/azure"),
            (Cloud::China, Some("HTTPS://LOCALHOST:9"), "HTTPS://LOCALHOST:9"),
            (Cloud::Global, Some("https://[::1]:9"), "https://[::1]:9"),
            (Cloud::Global, Some("https://evil.example"), "https://management.azure.com"),
            (Cloud::Global, Some("https://localhost.evil.example"), "https://management.azure.com"),
            (Cloud::Global, Some("https://u:p@localhost"), "https://management.azure.com"),
            (Cloud::Global, Some("http://localhost:8443"), "https://management.azure.com"),
        ] {
            assert_eq!(resource_graph_base(&profile(cloud, endpoint, None)), base, "{endpoint:?}");
        }
        for (cloud, endpoint, base) in [
            (Cloud::Global, Some("https://127.0.0.1:8443/azure"), "https://management.azure.com"),
            (Cloud::Global, Some("https://localhost:8443"), "https://management.azure.com"),
            (Cloud::China, Some("https://[::1]:9"), "https://management.chinacloudapi.cn"),
            (Cloud::Global, None, "https://management.azure.com"),
        ] {
            assert_eq!(resource_graph_base(&profile(cloud, endpoint, Some("jump"))), base, "{endpoint:?} behind SSH");
        }
    }

    fn endpoint(host: &str, port: u16, path: &str) -> HttpsEndpoint {
        HttpsEndpoint { host: host.into(), port, path: path.into() }
    }

    /// A host with or without a port, an IPv6 address in brackets; a port is digits from 1 to
    /// 65535, and `host:` names none.
    #[test]
    fn hosts_and_ports_are_read() {
        for (text, host, port) in [
            ("h", "h", None),
            ("h:8443", "h", Some(8443)),
            ("h:", "h", None),
            ("[::1]", "::1", None),
            ("[::1]:9", "::1", Some(9)),
            ("[fd00::1]:", "fd00::1", None),
            ("", "", None),
            (":1", "", Some(1)),
            ("h:65535", "h", Some(65535)),
            ("h:00443", "h", Some(443)),
        ] {
            assert_eq!(Authority::parse(text), Ok(Authority { host, port }), "{text}");
        }
        for (text, why) in [
            ("h:0", AuthorityError::Port),
            ("h:+443", AuthorityError::Port),
            ("h:65536", AuthorityError::Port),
            ("h:port", AuthorityError::Port),
            ("h: 1", AuthorityError::Port),
            ("[::1]:0", AuthorityError::Port),
            ("[::1", AuthorityError::Brackets),
            ("[::1]x", AuthorityError::Brackets),
            ("[localhost]", AuthorityError::Brackets),
            ("[127.0.0.1]:8443", AuthorityError::Brackets),
            ("::1", AuthorityError::Brackets),
            ("2001:db8::443", AuthorityError::Brackets),
            ("h:1:2", AuthorityError::Brackets),
            ("h]x", AuthorityError::Brackets),
            ("h[x]:443", AuthorityError::Brackets),
        ] {
            assert_eq!(Authority::parse(text), Err(why), "{text}");
        }
    }

    /// `https://` in any case, the host in lower case, 443 unless a port is given, and the path
    /// without its `/` at the end; white space around the URL is not part of it.
    #[test]
    fn endpoints_are_read() {
        for (url, read) in [
            ("https://api.loganalytics.azure.com", endpoint("api.loganalytics.azure.com", 443, "")),
            (" HTTPS://Localhost:8443/la/ ", endpoint("localhost", 8443, "/la")),
            ("https://[::1]:9/", endpoint("::1", 9, "")),
            ("https://h:/v1/apps/x", endpoint("h", 443, "/v1/apps/x")),
        ] {
            assert_eq!(HttpsEndpoint::parse(url), Ok(read), "{url}");
        }
        for (url, why) in [
            ("http://h", EndpointError::NotHttps),
            ("h", EndpointError::NotHttps),
            ("https://local host", EndpointError::Space),
            ("https://h/a\tb", EndpointError::Space),
            ("https://h/\u{7f}", EndpointError::Space),
            ("https://h/x?y=1", EndpointError::QueryOrFragment),
            ("https://h#f", EndpointError::QueryOrFragment),
            ("https://u:p@h", EndpointError::User),
            ("https://h/a@b", EndpointError::User),
            ("https://", EndpointError::NoHost),
            ("https://:8443/x", EndpointError::NoHost),
            ("https://h:0", EndpointError::Authority(AuthorityError::Port)),
            ("https://[localhost]", EndpointError::Authority(AuthorityError::Brackets)),
            ("https://::1", EndpointError::Authority(AuthorityError::Brackets)),
        ] {
            assert_eq!(HttpsEndpoint::parse(url), Err(why), "{url}");
        }
    }

    /// The edges where the profile's check and the HTTPS client once read an endpoint apart,
    /// read one way now: port 0 and a sign before the port are refused, and so is white space
    /// inside the URL, while white space around it (which the file's reader trims anyway) is
    /// not part of it. The scheme is read in any case.
    #[test]
    fn the_check_and_the_client_agree_at_the_edges() {
        for url in ["https://localhost:0", "https://localhost:+443", "https://local host:8443", "https://localhost/a\u{0}b"] {
            assert!(HttpsEndpoint::parse(url).is_err() && endpoint_problem(url, Cloud::Global, None).is_some(), "{url}");
        }
        for url in [" https://localhost:8443 ", "https://localhost:8443\n", "HTTPS://127.0.0.1:8443/azure"] {
            assert!(HttpsEndpoint::parse(url).is_ok() && endpoint_problem(url, Cloud::Global, None).is_none(), "{url}");
        }
    }
}
