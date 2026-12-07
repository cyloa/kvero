//! Kustainer, the Kusto engine in a container (`mcr.microsoft.com/azuredataexplorer/kustainer-
//! linux`), for checking KQL handling against a real server: it creates tables with management
//! commands and runs queries over its REST API, with no Azure and no sign-in. Azure Monitor
//! Logs speaks the same language over another API, so what Kustainer accepts and the columns it
//! gives tell what Azure Monitor would, for queries that use neither workspaces nor plugins
//! (PLAN-APPINSIGHTS section 10).
//!
//! The container is `kvero-test-kusto-…`, its port published on 127.0.0.1 with a port Docker
//! picks, and is removed when the [`Kusto`] is dropped.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use crate::{Container, unique_id};

/// The image: about 3.5 GB, pulled on first use.
pub const KUSTO_IMAGE: &str = "mcr.microsoft.com/azuredataexplorer/kustainer-linux:latest";

/// The database every Kustainer has and the queries go to.
pub const KUSTO_DATABASE: &str = "NetDefaultDB";

/// How long the server may take to answer after its container started.
const READY_WITHIN: Duration = Duration::from_secs(300);

/// A running Kustainer, removed when dropped.
#[derive(Debug)]
pub struct Kusto {
    container: Container,
    port: u16,
    /// From `docker run` returning to the server's first answer.
    pub ready_after: Duration,
}

impl Kusto {
    /// Starts a Kustainer (pulling the image if it is not here) and waits until it answers a
    /// query. Its memory is held to 4 GB, which it asks for at most.
    pub fn start() -> Kusto {
        let name = format!("kvero-test-kusto-{}", unique_id());
        let container = Container::run(name, &["-e", "ACCEPT_EULA=Y", "-m", "4g", "-p", "127.0.0.1::8080"], KUSTO_IMAGE, &[]);
        let port = container.published(8080);
        let started = Instant::now();
        let mut kusto = Kusto { container, port, ready_after: Duration::ZERO };
        loop {
            match kusto.query("print 1") {
                Ok(_) => break,
                Err(e) if started.elapsed() > READY_WITHIN => {
                    panic!("Kustainer did not answer within {READY_WITHIN:?}: {e}\n{}", kusto.container.logs())
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
        kusto.ready_after = started.elapsed();
        kusto
    }

    /// The container's name.
    pub fn name(&self) -> &str {
        self.container.name()
    }

    /// Runs a management command (`.create table …`): the answer's JSON, or the server's
    /// error as it sent it.
    pub fn mgmt(&self, csl: &str) -> Result<String, String> {
        self.post("/v1/rest/mgmt", csl)
    }

    /// Runs a query: the answer's JSON (v1: `Tables` of `Columns` and `Rows`), or the server's
    /// error as it sent it (a JSON `error` with its `@message`).
    pub fn query(&self, csl: &str) -> Result<String, String> {
        self.post("/v1/rest/query", csl)
    }

    /// One request on a connection of its own, closed after the answer.
    fn post(&self, path: &str, csl: &str) -> Result<String, String> {
        let body = format!("{{\"db\":{},\"csl\":{}}}", json_string(KUSTO_DATABASE), json_string(csl));
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(120))).map_err(|e| e.to_string())?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json; charset=utf-8\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.port,
            body.len()
        );
        s.write_all(head.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
        let (status, body) = response(&raw)?;
        if status == 200 { Ok(body) } else { Err(format!("HTTP {status}: {body}")) }
    }
}

/// The status and the body of an HTTP/1.1 response read to its end, its chunks joined.
fn response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no end of the headers")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| format!("no status in {head:?}"))?;
    let chunked = head.lines().any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    let mut body = &raw[split + 4..];
    let bytes = if chunked {
        let mut out = Vec::new();
        loop {
            let line_end = body.windows(2).position(|w| w == b"\r\n").ok_or("a chunk without its size")?;
            let size = std::str::from_utf8(&body[..line_end]).ok().and_then(|s| usize::from_str_radix(s.split(';').next()?.trim(), 16).ok());
            let size = size.ok_or("a chunk size that is no number")?;
            if size == 0 {
                break;
            }
            let start = line_end + 2;
            out.extend_from_slice(body.get(start..start + size).ok_or("a chunk cut short")?);
            body = body.get(start + size + 2..).unwrap_or_default();
        }
        out
    } else {
        body.to_vec()
    };
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

/// `s` as a JSON string, quoted and escaped.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_are_read_whole_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(response(plain).unwrap(), (200, "{}".to_string()));
        let chunked = b"HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=y\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(response(chunked).unwrap(), (400, "{\"a\":1}".to_string()));
        assert!(response(b"HTTP/1.1 200").is_err());
    }

    #[test]
    fn strings_are_escaped_for_json() {
        assert_eq!(json_string("a \"b\" \\ c\n\u{1}"), "\"a \\\"b\\\" \\\\ c\\n\\u0001\"");
    }
}
