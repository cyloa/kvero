//! `kvero mcp`, the bridge an MCP client starts, in a scripted MCP session over stdio against a
//! fake app on the control socket (PLAN-MCP section 11, "Bridge"): no app, no tools; requests
//! and answers pass through; progress while a call waits; the MCP client's cancel reaches the app
//! and is not answered; the app going away ends the calls that wait.
//!
//! The bridge runs in the environment of `kvero_testkit::isolated` (folders of its own, nothing
//! of the caller's environment), so it reaches the fake socket and nothing of the user's.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use kvero_core::assist::{Request, Response, wire};
use kvero_platform::control::{ControlListener, ControlStream};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(10);

struct Bridge {
    child: Child,
    /// Dropped to end the bridge's input.
    stdin: Option<ChildStdin>,
    out: Receiver<Value>,
    _dir: tempfile::TempDir,
    socket: std::path::PathBuf,
}

impl Bridge {
    fn start() -> Bridge {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run = p.join("run");
        let mut bridge = Command::new(env!("CARGO_BIN_EXE_kvero"));
        let mut child = kvero_testkit::isolated(&mut bridge, p)
            .arg("mcp")
            .env("KVERO_MCP_PROGRESS_MS", "150")
            .current_dir(p)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, out) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"));
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let socket = run.join("kvero").join("control.sock");
        Bridge { child, stdin: Some(stdin), out, _dir: dir, socket }
    }

    fn send(&mut self, v: Value) {
        let stdin = self.stdin.as_mut().expect("input open");
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    fn call(&mut self, id: u64, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    /// The next message the bridge writes.
    fn next(&mut self) -> Value {
        self.out.recv_timeout(T).expect("the bridge answers")
    }

    /// The answer to request `id`, keeping the notifications that came before it.
    fn answer(&mut self, id: u64) -> (Value, Vec<Value>) {
        let mut notes = Vec::new();
        loop {
            let v = self.next();
            if v.get("id") == Some(&json!(id)) {
                return (v, notes);
            }
            notes.push(v);
        }
    }

    fn tool(&mut self, id: u64, name: &str, args: Value, progress: Option<&str>) {
        let mut params = json!({ "name": name, "arguments": args });
        if let Some(p) = progress {
            params["_meta"] = json!({ "progressToken": p });
        }
        self.call(id, "tools/call", params);
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The app's side of the socket: request lines in, answers out.
struct FakeApp {
    reader: BufReader<ControlStream>,
    writer: ControlStream,
}

impl FakeApp {
    fn accept(l: &ControlListener) -> FakeApp {
        let s = l.accept().unwrap();
        s.set_read_timeout(Some(T)).unwrap();
        FakeApp { writer: s.try_clone().unwrap(), reader: BufReader::new(s) }
    }

    fn request(&mut self) -> (u64, Request) {
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("a request comes");
        wire::decode_request(line.trim()).unwrap()
    }

    fn respond(&mut self, call: u64, r: &Response) {
        writeln!(self.writer, "{}", wire::encode_response(call, r)).unwrap();
    }
}

fn text_of(v: &Value) -> String {
    v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string()
}

#[test]
fn a_session_through_the_bridge() {
    let mut b = Bridge::start();
    b.call(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }));
    let (v, _) = b.answer(1);
    assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(v["result"]["serverInfo"]["name"], "kvero");
    assert!(v["result"]["capabilities"]["tools"].is_object());
    b.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    b.call(2, "tools/list", json!({}));
    let (v, _) = b.answer(2);
    assert_eq!(v["result"]["tools"].as_array().unwrap().len(), 6);
    b.call(3, "ping", json!({}));
    assert_eq!(b.answer(3).0["result"], json!({}));
    b.call(4, "resources/list", json!({}));
    assert_eq!(b.answer(4).0["error"]["code"], -32601);

    // No app: every tool says so.
    b.tool(5, "list_connections", json!({}), None);
    let (v, _) = b.answer(5);
    assert_eq!(v["result"]["isError"], true);
    assert!(text_of(&v).contains("Kvero is not open"));
    // Bad arguments never reach the app.
    b.tool(6, "run", json!({ "conn": "x" }), None);
    assert!(text_of(&b.answer(6).0).contains("arguments"));

    // The app starts: the bridge introduces itself, then asks.
    let listener = ControlListener::bind(&b.socket).unwrap();
    b.tool(7, "list_connections", json!({}), None);
    let mut app = FakeApp::accept(&listener);
    let (call, req) = app.request();
    assert_eq!(call, 0);
    let Request::Hello { project, client } = req else { panic!("{req:?}") };
    assert!(!project.is_empty());
    assert_eq!(client.as_deref(), Some("test"), "the name from `clientInfo` goes with the hello");
    let (call, req) = app.request();
    assert_eq!(req, Request::ListConnections);
    app.respond(call, &Response::Connections(Vec::new()));
    let (v, _) = b.answer(7);
    assert_eq!(v["result"]["isError"], false);
    assert_eq!(v["result"]["structuredContent"], json!({ "connections": [] }));

    // A run waits for the user: progress keeps the call alive, rising each time.
    b.tool(8, "run", json!({ "conn": "Shop dev", "sql": "SELECT 1", "note": "n" }), Some("tok-8"));
    let (run_call, req) = app.request();
    assert!(matches!(req, Request::Run { .. }));
    let started = Instant::now();
    let mut seen = Vec::new();
    while seen.len() < 3 && started.elapsed() < T {
        let v = b.next();
        assert_eq!(v["method"], "notifications/progress", "{v}");
        assert_eq!(v["params"]["progressToken"], "tok-8");
        seen.push(v["params"]["progress"].as_u64().unwrap());
    }
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");

    // Esc in the MCP client: the app hears of it, and the call gets no answer.
    b.send(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 8, "reason": "Esc" } }));
    let (_, req) = app.request();
    assert_eq!(req, Request::Cancel { call: run_call });
    app.respond(run_call, &Response::Cancelled);
    b.call(9, "ping", json!({}));
    let (_, notes) = b.answer(9);
    assert!(notes.iter().all(|n| n.get("id").is_none()), "no answer to the cancelled call: {notes:?}");

    // Another run, answered.
    b.tool(10, "run", json!({ "conn": "Shop dev", "sql": "SELECT 1" }), None);
    let (call, _) = app.request();
    app.respond(call, &Response::Refused(kvero_core::assist::refusal::NEEDS_RUN));
    let (v, _) = b.answer(10);
    assert_eq!(v["result"]["isError"], true);
    assert!(text_of(&v).contains("refused"));

    // The app closes while a call waits: the call ends, and the next one says it is not open.
    b.tool(11, "run", json!({ "conn": "Shop dev", "sql": "SELECT 2" }), None);
    let _ = app.request();
    drop(app);
    drop(listener);
    let (v, _) = b.answer(11);
    assert!(text_of(&v).contains("was closed"), "{v}");
    b.tool(12, "list_connections", json!({}), None);
    assert!(text_of(&b.answer(12).0).contains("not open"));

    // The end of the input ends the bridge.
    b.stdin = None;
    assert!(b.child.wait().unwrap().success());
}
