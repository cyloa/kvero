//! The control socket's server (PLAN-MCP sections 2 and 5): where `kvero mcp`, the bridge
//! an MCP client starts, reaches the running app.
//!
//! A thread accepts connections (of the same user only, see `kvero_platform::control`) and a
//! thread per connection reads its request lines, which go to the window as
//! [`ControlEvent`]s. Answers go back through [`ControlServer::respond`], the one function that
//! writes to a bridge, and it takes nothing but an [`assist::Response`](Response): what the app
//! sends the client is what those types can hold. It hands the line to a writer thread of the
//! connection's, so a bridge that stops reading holds up neither the window nor other bridges.
//!
//! Each connection is one bridge, so one MCP client session; its calls and grants end with it.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kvero_core::assist::{Request, Response, wire};
use kvero_platform::control::{ControlListener, ControlStream};

/// A bridge's connection, numbered by the server.
pub type BridgeId = u64;

/// What arrives on the socket.
#[derive(Debug)]
pub enum ControlEvent {
    Connected(BridgeId),
    Request {
        bridge: BridgeId,
        call: u64,
        request: Request,
    },
    /// The bridge went (the MCP client's session ended, or the bridge crashed).
    Disconnected(BridgeId),
}

/// Where answers to bridges go: the server, or a recorder in tests.
pub trait ControlLink {
    fn respond(&self, bridge: BridgeId, call: u64, r: &Response);
}

/// The longest request line read: the client's SQL and note, generously.
const MAX_LINE: usize = 4 * 1024 * 1024;

/// The most answer lines waiting for a bridge that does not read them; one more ends its
/// connection, so a bridge that only sends cannot make the app hold answers without end.
const MAX_QUEUED: usize = 256;

/// A connected bridge: its writer thread's lines, and the connection, to end it.
struct Conn {
    lines: SyncSender<String>,
    stream: ControlStream,
}

type Streams = Arc<Mutex<HashMap<BridgeId, Conn>>>;

/// The running server. Dropping it stops taking connections and closes the ones there are.
pub struct ControlServer {
    streams: Streams,
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl ControlServer {
    /// Listens at `path`; `wake` is called after each event, from the server's threads.
    pub fn start(path: &Path, wake: impl Fn() + Send + Sync + 'static) -> io::Result<(ControlServer, Receiver<ControlEvent>)> {
        let listener = ControlListener::bind(path)?;
        let (tx, rx) = mpsc::channel();
        let streams: Streams = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (s, st) = (streams.clone(), stop.clone());
        std::thread::Builder::new().name("kvero-control".into()).spawn(move || accept(listener, s, tx, wake, st))?;
        Ok((ControlServer { streams, path: path.to_path_buf(), stop }, rx))
    }
}

impl ControlLink for ControlServer {
    fn respond(&self, bridge: BridgeId, call: u64, r: &Response) {
        write_response(&self.streams, bridge, call, r);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for c in self.streams.lock().unwrap_or_else(|e| e.into_inner()).values() {
            c.stream.shutdown();
        }
        // Wakes the accept loop, which then sees the stop and ends, removing the socket.
        let _ = kvero_platform::control::connect(&self.path);
    }
}

/// The one place that writes to a bridge: an answer, as `wire` encodes it, on a line. It never
/// waits for the socket: the connection's writer thread does. A bridge whose writer is gone, or
/// that left [`MAX_QUEUED`] answers unread, is disconnected.
fn write_response(streams: &Streams, bridge: BridgeId, call: u64, r: &Response) {
    let line = wire::encode_response(call, r);
    let mut map = streams.lock().unwrap_or_else(|e| e.into_inner());
    let failed = map.get(&bridge).is_some_and(|c| c.lines.try_send(line).is_err());
    if failed && let Some(c) = map.remove(&bridge) {
        c.stream.shutdown();
    }
}

/// Writes a connection's answer lines until its bridge goes. A write that fails ends the
/// connection, and with it the bridge's reader.
fn write(mut stream: ControlStream, lines: Receiver<String>) {
    for line in lines {
        if stream.write_all(line.as_bytes()).and_then(|()| stream.write_all(b"\n")).and_then(|()| stream.flush()).is_err() {
            stream.shutdown();
            return;
        }
    }
}

/// The pause after a failed accept, longer with each failure in a row up to ten times this.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// Takes connections until the server stops. A failed accept is a shortage that passes (of
/// descriptors, of pipe instances, a client that went at once), so it is waited out rather than
/// ending the server, which would leave MCP closed until the app restarts; the first of a run
/// of them is said.
fn accept(listener: ControlListener, streams: Streams, tx: Sender<ControlEvent>, wake: Arc<dyn Fn() + Send + Sync>, stop: Arc<AtomicBool>) {
    let next = AtomicU64::new(1);
    let mut failed = 0u32;
    loop {
        let stream = match listener.accept() {
            Ok(s) => s,
            Err(_) if stop.load(Ordering::SeqCst) => return,
            Err(e) => {
                if failed == 0 {
                    eprintln!("kvero: control socket: {e}");
                }
                failed = failed.saturating_add(1);
                std::thread::sleep(ACCEPT_PAUSE * failed.min(10));
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                continue;
            }
        };
        failed = 0;
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let (Ok(reader), Ok(writer)) = (stream.try_clone(), stream.try_clone()) else { continue };
        let (lines, queued) = mpsc::sync_channel(MAX_QUEUED);
        if std::thread::Builder::new().name("kvero-bridge-out".into()).spawn(move || write(writer, queued)).is_err() {
            continue;
        }
        let bridge = next.fetch_add(1, Ordering::SeqCst);
        streams.lock().unwrap_or_else(|e| e.into_inner()).insert(bridge, Conn { lines, stream });
        let (s, t, w) = (streams.clone(), tx.clone(), wake.clone());
        let send = move |e: ControlEvent| {
            if t.send(e).is_ok() {
                w();
            }
        };
        send(ControlEvent::Connected(bridge));
        let spawned = std::thread::Builder::new().name("kvero-bridge".into()).spawn(move || {
            read(reader, bridge, &s, &send);
            s.lock().unwrap_or_else(|e| e.into_inner()).remove(&bridge);
            send(ControlEvent::Disconnected(bridge));
        });
        if spawned.is_err() {
            streams.lock().unwrap_or_else(|e| e.into_inner()).remove(&bridge);
        }
    }
}

/// Reads a bridge's request lines until it goes. A line that is no request is answered at once
/// with a refusal, when it says which call it is.
fn read(stream: ControlStream, bridge: BridgeId, streams: &Streams, send: &dyn Fn(ControlEvent)) {
    let mut r = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match Read::take(&mut r, MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) if line.len() > MAX_LINE => return,
            Ok(_) => {}
        }
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match wire::decode_request(text) {
            Ok((call, request)) => send(ControlEvent::Request { bridge, call, request }),
            Err((Some(call), why)) => write_response(streams, bridge, call, &Response::Refused(why)),
            Err((None, _)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A bridge connects, asks, gets its answer on a line, and its going is seen; a line that is
    /// no request is refused at once.
    #[test]
    fn requests_in_answers_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run").join("control.sock");
        let (server, events) = ControlServer::start(&path, || {}).unwrap();
        let mut c = kvero_platform::control::connect(&path).unwrap();
        let t = Duration::from_secs(5);
        let ControlEvent::Connected(b) = events.recv_timeout(t).unwrap() else { panic!() };
        c.write_all(format!("{}\n", wire::encode_request(1, &Request::ListConnections)).as_bytes()).unwrap();
        let ControlEvent::Request { bridge, call, request } = events.recv_timeout(t).unwrap() else { panic!() };
        assert_eq!((bridge, call, request), (b, 1, Request::ListConnections));
        server.respond(b, 1, &Response::Connections(Vec::new()));
        c.write_all(b"{\"call\": 2, \"tool\": \"format_disk\"}\n").unwrap();
        let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), r#"{"call":1,"result":{"connections":[]}}"#);
        assert_eq!(lines.next().unwrap().unwrap(), format!(r#"{{"call":2,"result":{{"refused":"{}"}}}}"#, kvero_core::assist::refusal::UNKNOWN_CALL));
        c.shutdown();
        assert!(matches!(events.recv_timeout(t).unwrap(), ControlEvent::Disconnected(x) if x == b));
        drop(server);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!path.exists(), "the socket goes with the server");
    }
}
