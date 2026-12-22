//! `kvero mcp`, the bridge an MCP client starts, in a scripted MCP session over stdio against a
//! fake app on the control socket (PLAN-MCP section 11, "Bridge"): no app, no tools; requests
//! and answers pass through; progress while a call waits; the MCP client's cancel reaches the app
//! and is not answered; the app going away ends the calls that wait.
//!
//! And in a session against the app itself, on a real engine and an SQLite file: what the user
//! approves on the card, once or as a grant, as the MCP client hears of it.
//!
//! The bridge runs in the environment of `kvero_testkit::isolated` (folders of its own, nothing
//! of the caller's environment), so it reaches the fake socket and nothing of the user's.

#[allow(dead_code, unused_imports)]
#[path = "gui/support/mod.rs"]
mod support;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use kvero::control::ControlEvent;
use kvero_core::assist::{Request, Response, wire};
use kvero_platform::control::{ControlListener, ControlStream};
use kvero_ui::window::NamedKey;
use serde_json::{Value, json};
use support::{NONE, Rig};

const T: Duration = Duration::from_secs(10);

struct Bridge {
    child: Child,
    /// Dropped to end the bridge's input.
    stdin: Option<ChildStdin>,
    out: Receiver<Value>,
    dir: std::rc::Rc<tempfile::TempDir>,
    socket: std::path::PathBuf,
}

impl Bridge {
    /// A bridge in folders of its own.
    fn start() -> Bridge {
        Bridge::start_in(std::rc::Rc::new(tempfile::tempdir().unwrap()))
    }

    /// A bridge in the folders `dir`: of the same user as another one there.
    fn start_in(dir: std::rc::Rc<tempfile::TempDir>) -> Bridge {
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
        Bridge { child, stdin: Some(stdin), out, dir, socket }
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

/// The app on an engine of its own with a shop of three orders, and the control socket the
/// bridges of this test reach it by.
struct App {
    rig: Rig,
    events: Receiver<ControlEvent>,
}

impl App {
    /// The app listens at `socket`. `None` on a machine without fonts, as the rig says.
    fn start(socket: &std::path::Path) -> Option<App> {
        const ORDERS: &str = "CREATE TABLE orders (id INTEGER PRIMARY KEY, state TEXT);
            INSERT INTO orders VALUES (1, 'CANARY-1'), (2, 'CANARY-2'), (3, 'CANARY-3');";
        let mut rig = Rig::builder()
            .connections(&profile(false))
            .prepare(|dir, engine, events| {
                use kvero_engine::{Command, Delivery, RunEvent, Split};
                std::fs::write(dir.join("shop.sqlite"), b"").unwrap();
                let (delivery, split) = (Delivery::Grid, Split::Batches);
                engine.send(Command::Open { tab: 999, session: 0, connection: "dev".into(), connect: false });
                engine.send(Command::Run { tab: 999, run: 1, sql: ORDERS.into(), delivery, split, range: None, history: false });
                while !matches!(events.recv_timeout(T).expect("the shop is made").run(), Some((999, _, RunEvent::Done { .. }))) {}
                engine.send(Command::Close { tab: 999 });
            })
            .start()?;
        let events = rig.listen(socket);
        Some(App { rig, events })
    }

    /// Hands over what the bridges and the engine sent until `done` gives something.
    fn until<T>(&mut self, what: &str, mut done: impl FnMut(&mut Rig) -> Option<T>) -> T {
        let started = Instant::now();
        loop {
            while let Ok(ev) = self.events.try_recv() {
                self.rig.control(ev);
            }
            self.rig.settle(Duration::from_millis(10));
            if let Some(t) = done(&mut self.rig) {
                return t;
            }
            assert!(started.elapsed() < support::T, "timed out waiting for {what}");
        }
    }

    /// The bridge's answer to request `id`.
    fn answer(&mut self, b: &Bridge, id: u64) -> Value {
        self.until(&format!("the answer to request {id}"), |_| b.out.try_iter().find(|v| v.get("id") == Some(&json!(id))))
    }

    /// A `run` the client sends as request `id`, which waits for a card.
    fn asks(&mut self, b: &mut Bridge, id: u64) {
        b.tool(id, "run", json!({ "conn": "Shop dev", "sql": "SELECT id, state FROM orders" }), None);
        self.until("a card", |r| (r.mcp_waiting() == 1).then_some(()));
    }

    /// Run on the card, with the grant for the session ticked if `grant`.
    fn approve(&mut self, grant: bool) {
        self.rig.open_card();
        if grant {
            self.rig.key(NamedKey::Tab, NONE);
            self.rig.key(NamedKey::Space, NONE);
        }
        self.rig.wait_armed();
        self.rig.press("Run");
    }

    /// The profile with counts shown to the client, or not.
    fn show_counts(&mut self, on: bool) {
        self.rig.rewrite_config(&profile(on));
    }
}

fn profile(counts: bool) -> String {
    format!(
        "[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"sqlite\"\nenv = \"dev\"\n\
         database = \"$DIR/shop.sqlite\"\nmcp = \"run\"\nmcp_counts = {counts}\n"
    )
}

/// The result set of the answer `v` to a run that went well.
fn set_of(v: &Value) -> Value {
    let statement = &v["result"]["structuredContent"]["statements"][0];
    assert_eq!(statement["outcome"], "ok", "{v}");
    assert!(!v.to_string().contains("CANARY"), "a value reached the client: {v}");
    statement["result_sets"][0].clone()
}

fn hello(b: &mut Bridge) {
    b.call(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }));
    b.answer(1);
    b.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
}

/// What the user approves on the card, told through the bridge, the socket, the app and its
/// engine: Run answers the one request on it, and the next one of the same text waits for a card
/// of its own; a grant answers the later ones of its own client without. Neither tells the counts
/// the profile hid when the user approved, though it shows them by the time of the answer.
#[test]
fn one_approval_and_a_grant_through_the_bridge() {
    let mut b = Bridge::start();
    let Some(mut app) = App::start(&b.socket) else { return };
    hello(&mut b);

    // One approval, and the counts shown before the run it approved is taken up.
    app.asks(&mut b, 2);
    let held = app.rig.hold_engine();
    app.approve(false);
    app.show_counts(true);
    drop(held);
    let set = set_of(&app.answer(&b, 2));
    assert_eq!(set["columns"][0]["name"], "id");
    assert!(set.get("rows").is_none() && set.get("more_rows").is_none(), "approved without counts: {set}");
    // It was for that request alone. The next is approved with the counts shown.
    app.asks(&mut b, 3);
    app.approve(false);
    let set = set_of(&app.answer(&b, 3));
    assert_eq!((&set["rows"], &set["more_rows"]), (&json!(3), &json!(false)));

    // A grant given with the counts hidden.
    app.show_counts(false);
    app.asks(&mut b, 4);
    app.approve(true);
    set_of(&app.answer(&b, 4));
    app.show_counts(true);
    b.tool(5, "run", json!({ "conn": "Shop dev", "sql": "SELECT id FROM orders" }), None);
    let set = set_of(&app.answer(&b, 5));
    assert_eq!(app.rig.mcp_waiting(), 0, "the grant covered it: no card");
    assert!(set.get("rows").is_none() && set.get("more_rows").is_none(), "granted without counts: {set}");

    // Another client of the same user has no part in the grant.
    let mut other = Bridge::start_in(b.dir.clone());
    hello(&mut other);
    app.asks(&mut other, 2);
    app.approve(false);
    assert_eq!(set_of(&app.answer(&other, 2))["rows"], 3, "approved with the counts shown");
}
