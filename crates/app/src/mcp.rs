//! `kvero mcp`: the MCP server an MCP client starts (PLAN-MCP section 2). It translates
//! MCP tool calls into requests on the running app's control socket and passes the answers
//! back. It holds no passwords, opens no database connection and keeps no state beyond the
//! calls under way: without the app, every tool answers that Kvero is not open.
//!
//! The transport is newline-delimited JSON-RPC on stdin and stdout. Only `initialize`,
//! `tools/list`, `tools/call`, `ping`, progress and cancellation are spoken. While a call waits
//! (a `run` waits for the user), a progress notification goes out every 10 seconds, so the
//! client's idle timeout does not end it; the client's `notifications/cancelled` (the user gave
//! up on the call) is passed on, and the app takes the request out of its queue or cancels it.
//!
//! The MCP tools are one path to the data; the client's shell is another, and the bridge cannot
//! close it. `--print-config` prints the setup for the one client it was worked out for, Claude
//! Code: how to register the server, and the settings that keep its other paths to the data
//! closed (section 8). `--check-sandbox`, run by the client through its sandboxed shell, says
//! which of those paths a sandboxed command can still reach. Claude Code has no sandbox on native
//! Windows, so there `--print-config` gives the deny rules alone and says so, and
//! `--check-sandbox` shows what any command can reach.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kvero_core::assist::wire::{self, Tool};
use kvero_core::assist::{NOTE_CHARS, Request};
use kvero_platform::control::ControlStream;
use serde_json::{Value, json};

/// The protocol versions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How often a waiting call says it is still waiting.
const PROGRESS_EVERY: Duration = Duration::from_secs(10);

const NOT_OPEN: &str = "Kvero is not open. The tools work while the app runs, with a person at it who approves runs; \
                        ask the user to start it.";
const CLOSED: &str = "Kvero was closed while the call waited; nothing more of it will run.";

const INSTRUCTIONS: &str = "Kvero keeps database rows away from you: no tool returns a cell value or a server's \
    own message. Write SQL; check it with check_sql; hand it to the user with propose, who runs it and reads the grid. \
    explain and run wait for the user's approval in the app and return shapes only (columns, types, counts). \
    list_connections shows the connections the user opened to you.";

fn usage() -> i32 {
    eprintln!("usage: kvero mcp                  the MCP server an MCP client starts (stdio)");
    eprintln!("       kvero mcp --print-config   how to set a client up for it (Claude Code)");
    eprintln!("       kvero mcp --check-sandbox  which paths to the data a sandboxed command can reach");
    2
}

pub fn main(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None => {
            let every = std::env::var("KVERO_MCP_PROGRESS_MS").ok().and_then(|v| v.parse().ok()).map_or(PROGRESS_EVERY, Duration::from_millis);
            let project = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
            serve(io::stdin().lock(), Box::new(io::stdout()), &kvero_platform::paths::control_socket(), &project, every)
        }
        Some("--print-config") if args.len() == 1 => print_config(),
        Some("--check-sandbox") if args.len() == 1 => check_sandbox(),
        _ => usage(),
    }
}

// ---------------------------------------------------------------------------------------------
// The tools

fn tool(t: Tool, title: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": t.name(),
        "title": title,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
        // None of them changes data: what runs is read-only and rolled back.
        "annotations": { "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false },
    })
}

/// The tool list, as `tools/list` gives it.
pub fn tools() -> Value {
    Value::Array(wire::TOOLS.into_iter().map(definition).collect())
}

/// A tool as `tools/list` describes it.
fn definition(t: Tool) -> Value {
    let conn = json!({ "type": "string", "description": "The connection's name, as list_connections shows it" });
    let sql = |what: &str| json!({ "type": "string", "description": what });
    let note = json!({
        "type": "string",
        "maxLength": NOTE_CHARS,
        "description": "What the SQL is for, in a sentence or two, shown to the user next to it",
    });
    let timespan = json!({
        "type": "string",
        "description": "Azure Monitor Logs only: the time range the query reads, as an ISO 8601 duration back from now \
            (PT30M, P1D, P7D), two UTC times start/end (2026-12-01T00:00:00Z/2026-12-02T00:00:00Z), or query for the \
            range the query sets itself. Leave out for the tab's range. The other engines ignore it."
    });
    match t {
        Tool::ListConnections => tool(
            t,
            "List connections",
            "Lists the database connections the user opened to you in Kvero: name, engine, environment (dev, staging, \
             prod) and access. Access `schema` allows describe, check_sql and propose; `run` also explain and run. No \
             hosts, users or passwords.",
            json!({}),
            &[],
        ),
        Tool::Describe => tool(
            t,
            "Describe a schema",
            "Describes a connection's tables without reading their data. Without a filter: the tables and views of every \
             schema you may see, with kind and estimated row count. With a filter (a table name or part of one, \
             schema.table, or a pattern with * and ?): those tables in full, with columns (type, nullability, key), \
             foreign keys and their targets, and indexes. A long answer comes in pages: ask again with next_page as page.",
            json!({
                "conn": conn,
                "filter": { "type": "string", "description": "Tables to describe in full; leave out for the list of tables" },
                "page": { "type": "integer", "minimum": 0, "description": "The page, from 0" },
            }),
            &["conn"],
        ),
        Tool::CheckSql => tool(
            t,
            "Check a statement",
            "Prepares one statement on the connection without running it: its result columns and their types, or the \
             server's error code with the position and a message from Kvero (never the server's own text, which can \
             quote data). Check a query before you propose it. On Azure Monitor Logs it takes one KQL query and asks \
             for its getschema, which reads no data.",
            json!({ "conn": conn, "sql": sql("One SQL statement, or one KQL query on Azure Monitor Logs") }),
            &["conn", "sql"],
        ),
        Tool::Propose => tool(
            t,
            "Propose SQL to the user",
            "Opens the SQL in a new tab of Kvero with your note on top, for the user to read and run there. Nothing \
             runs. This is the usual way to hand over a query: the user sees the rows, you do not. On Azure Monitor \
             Logs the tab takes the timespan you give.",
            json!({ "conn": conn, "sql": sql("The SQL (or KQL), as the user should see it"), "note": note, "timespan": timespan }),
            &["conn", "sql"],
        ),
        Tool::Explain => tool(
            t,
            "Estimated plan",
            "Asks the user for the estimated plan of one read-only statement; it never runs (no ANALYZE). Planning reads \
             statistics and on MySQL some rows, so the user approves it in Kvero first; the call waits until then. \
             You get node types, relations, indexes, estimated rows and costs. Azure Monitor Logs has no plans: \
             use check_sql there.",
            json!({ "conn": conn, "sql": sql("One read-only statement, without EXPLAIN"), "note": note }),
            &["conn", "sql"],
        ),
        Tool::Run => tool(
            t,
            "Run read-only SQL",
            "Asks the user to run read-only SQL (SELECT, WITH, MySQL's DESCRIBE, or EXPLAIN without ANALYZE; no writes, \
             locks, side-effect functions, dynamic SQL, SHOW, INTO or variable assignment) on a connection with access run. The user runs, edits or rejects it in \
             Kvero, and the call waits until then. Each statement runs in a read-only transaction that is rolled back. \
             You get its shape only: columns and types, rows fetched, whether more exist, a coarse duration and the \
             outcome; never cell values or the server's messages. To have data looked at, propose the query instead. \
             On Azure Monitor Logs: one KQL query, without fork, facet, management commands, externaldata or other \
             resources (workspace(), app(), resource(), adx(), arg(), cluster(), database()); the query API only reads, \
             and the answer says the time range the query ran with.",
            json!({
                "conn": conn,
                "sql": sql("Read-only SQL, several statements run in turn; or one KQL query"),
                "note": note,
                "timespan": timespan,
            }),
            &["conn", "sql"],
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// The server

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

fn send(out: &Out, v: &Value) {
    let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(w, "{v}");
    let _ = w.flush();
}

fn result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A tool's answer: the app's answer as JSON text, and as structured content.
fn tool_result(id: &Value, answer: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(answer).unwrap_or_default();
    result(id, json!({ "content": [{ "type": "text", "text": text }], "structuredContent": answer, "isError": is_error }))
}

fn tool_error(id: &Value, text: &str) -> Value {
    result(id, json!({ "content": [{ "type": "text", "text": text }], "isError": true }))
}

/// A call waiting for the app's answer.
struct Waiting {
    /// The connection to the app it went out on.
    generation: u64,
    id: Value,
    progress: Option<Value>,
    since: Instant,
    ticks: u64,
}

/// The connection to the app, made on the first call and again after the app went.
struct Link {
    stream: Option<ControlStream>,
    /// Counts the connections made: a new one is a new session for the app.
    generation: u64,
    /// The calls waiting for answers, by the socket's call number.
    waiting: Arc<Mutex<HashMap<u64, Waiting>>>,
    next: u64,
}

/// Reads a connection's answers until it goes, and hands each to the client; the calls left
/// waiting on it when it goes are told the app went. `live` holds the generation of the
/// connection in use (0: none); the end of an older one, which can come after a newer one was
/// made, leaves it alone.
fn read_answers(stream: ControlStream, generation: u64, waiting: Arc<Mutex<HashMap<u64, Waiting>>>, live: Arc<AtomicU64>, out: Out) {
    let r = BufReader::new(stream);
    for line in r.lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(call) = v.get("call").and_then(Value::as_u64) else { continue };
        let Some(w) = waiting.lock().unwrap_or_else(|e| e.into_inner()).remove(&call) else { continue };
        let answer = v.get("result").cloned().unwrap_or(Value::Null);
        send(&out, &tool_result(&w.id, &answer, wire::is_error(&answer)));
    }
    let _ = live.compare_exchange(generation, 0, Ordering::SeqCst, Ordering::SeqCst);
    let left: Vec<Waiting> = {
        let mut map = waiting.lock().unwrap_or_else(|e| e.into_inner());
        let calls: Vec<u64> = map.iter().filter(|(_, w)| w.generation == generation).map(|(c, _)| *c).collect();
        calls.into_iter().filter_map(|c| map.remove(&c)).collect()
    };
    for w in left {
        send(&out, &tool_error(&w.id, CLOSED));
    }
}

/// Serves MCP on `input` and `out`, reaching the app at `socket`; `project` is the working
/// directory the app shows on its cards. Returns the exit status.
pub fn serve(input: impl BufRead, out: Box<dyn Write + Send>, socket: &Path, project: &str, progress_every: Duration) -> i32 {
    serve_with(input, out, socket, project, progress_every, Arc::new(|| {}))
}

/// Called by the progress thread between finding the calls whose progress is due and sending
/// it: the tests hold the thread there while an answer comes, to show the answer waits.
type BeforeProgress = Arc<dyn Fn() + Send + Sync>;

/// The longest message the bridge reads from its client, in bytes: far more than a request of
/// its tools holds (the check reads a query of at most 64 KiB), and far less than a client
/// could send to make the bridge hold it all in memory before it knows the message too long
/// (the review of 2026-12-03). The app's end of the socket has a cap of its own.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// What [`read_message`] read.
#[derive(Debug, PartialEq, Eq)]
enum Message {
    /// A line, without its `\n`.
    Line(Vec<u8>),
    /// A line longer than the cap: what was read of it is dropped, and the rest of it skipped.
    TooLong,
    /// The input ended, or could not be read.
    End,
}

/// The next line of `input`, holding at most `max` bytes of it at any time.
fn read_message(input: &mut impl BufRead, max: usize) -> Message {
    let mut line = Vec::new();
    match io::Read::take(&mut *input, max as u64 + 1).read_until(b'\n', &mut line) {
        Ok(0) | Err(_) => return Message::End,
        Ok(_) => {}
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        return Message::Line(line);
    }
    if line.len() <= max {
        // The last line, without a line break after it.
        return Message::Line(line);
    }
    drop(line);
    loop {
        let Ok(buf) = input.fill_buf() else { return Message::TooLong };
        if buf.is_empty() {
            return Message::TooLong;
        }
        match buf.iter().position(|&b| b == b'\n') {
            Some(i) => {
                input.consume(i + 1);
                return Message::TooLong;
            }
            None => {
                let n = buf.len();
                input.consume(n);
            }
        }
    }
}

fn serve_with(input: impl BufRead, out: Box<dyn Write + Send>, socket: &Path, project: &str, progress_every: Duration, before_progress: BeforeProgress) -> i32 {
    let out: Out = Arc::new(Mutex::new(out));
    let live = Arc::new(AtomicU64::new(0));
    let mut link = Link { stream: None, generation: 0, waiting: Arc::default(), next: 1 };
    let done = Arc::new(AtomicBool::new(false));
    // The client's name from `initialize`, for the hello: the app shows it on its cards.
    let mut client: Option<String> = None;
    // Progress for the calls that wait.
    {
        let (out, done) = (out.clone(), done.clone());
        let waiting = link.waiting.clone();
        let tick = Duration::from_millis(100).min(progress_every);
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                std::thread::sleep(tick);
                // The progress is sent while `waiting` is held. A call's result is sent only
                // after the call was taken out of `waiting` (and a cancelled call is taken out
                // too), so no progress can follow its result or its cancellation, which MCP
                // forbids. `waiting` is always taken before `out`, never the other way round.
                let mut waiting = waiting.lock().unwrap_or_else(|e| e.into_inner());
                let mut due = Vec::new();
                for w in waiting.values_mut() {
                    let Some(token) = &w.progress else { continue };
                    let n = (w.since.elapsed().as_millis() / progress_every.as_millis().max(1)) as u64;
                    if n > w.ticks {
                        w.ticks = n;
                        due.push(json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/progress",
                            "params": { "progressToken": token, "progress": n, "message": "Waiting for the user in Kvero" },
                        }));
                    }
                }
                if !due.is_empty() {
                    before_progress();
                }
                for d in due {
                    send(&out, &d);
                }
                drop(waiting);
            }
        });
    }
    // Lines as bytes: one that is not UTF-8 is a message that does not parse, answered as such,
    // not the end of the input (that would end the server and the bridge's runs with it). So is
    // one longer than `MAX_MESSAGE`, which is not kept.
    let mut input = input;
    loop {
        let mut line = match read_message(&mut input, MAX_MESSAGE) {
            Message::End => break,
            Message::TooLong => {
                send(&out, &rpc_error(&Value::Null, -32700, "parse error"));
                continue;
            }
            Message::Line(line) => line,
        };
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let Ok(line) = String::from_utf8(line) else {
            send(&out, &rpc_error(&Value::Null, -32700, "parse error"));
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            send(&out, &rpc_error(&Value::Null, -32700, "parse error"));
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            ("initialize", Some(id)) => {
                client = params.get("clientInfo").and_then(|c| c.get("name")).and_then(Value::as_str).map(str::to_string);
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
                let version = VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(VERSIONS[0]);
                send(
                    &out,
                    &result(
                        &id,
                        json!({
                            "protocolVersion": version,
                            "capabilities": { "tools": { "listChanged": false } },
                            "serverInfo": { "name": "kvero", "title": "Kvero", "version": env!("CARGO_PKG_VERSION") },
                            "instructions": INSTRUCTIONS,
                        }),
                    ),
                );
            }
            ("ping", Some(id)) => send(&out, &result(&id, json!({}))),
            ("tools/list", Some(id)) => send(&out, &result(&id, json!({ "tools": tools() }))),
            ("tools/call", Some(id)) => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let empty = json!({});
                let args = params.get("arguments").unwrap_or(&empty);
                let request = match wire::request_from_tool(name, args) {
                    Ok(r) => r,
                    Err(why) => {
                        send(&out, &tool_error(&id, why));
                        continue;
                    }
                };
                let progress = params.get("_meta").and_then(|m| m.get("progressToken")).cloned();
                if live.load(Ordering::SeqCst) != link.generation {
                    // Ended, so its reader ends too and the app sees the bridge go.
                    if let Some(s) = link.stream.take() {
                        s.shutdown();
                    }
                }
                if link.stream.is_none() {
                    let Ok(stream) = kvero_platform::control::connect(socket) else {
                        send(&out, &tool_error(&id, NOT_OPEN));
                        continue;
                    };
                    let Ok(reader) = stream.try_clone() else {
                        send(&out, &tool_error(&id, NOT_OPEN));
                        continue;
                    };
                    // A new connection is a new session for the app: its grants start over.
                    link.generation += 1;
                    live.store(link.generation, Ordering::SeqCst);
                    let (g, w, l, o) = (link.generation, link.waiting.clone(), live.clone(), out.clone());
                    std::thread::spawn(move || read_answers(reader, g, w, l, o));
                    let mut stream = stream;
                    let hello = wire::encode_request(0, &Request::Hello { project: project.to_string(), client: client.clone() });
                    if writeln!(stream, "{hello}").is_err() {
                        stream.shutdown();
                        send(&out, &tool_error(&id, NOT_OPEN));
                        continue;
                    }
                    link.stream = Some(stream);
                }
                let call = link.next;
                link.next += 1;
                let w = Waiting { generation: link.generation, id: id.clone(), progress, since: Instant::now(), ticks: 0 };
                link.waiting.lock().unwrap_or_else(|e| e.into_inner()).insert(call, w);
                let line = wire::encode_request(call, &request);
                let sent = link.stream.as_mut().is_some_and(|s| writeln!(s, "{line}").and_then(|()| s.flush()).is_ok());
                if !sent {
                    link.waiting.lock().unwrap_or_else(|e| e.into_inner()).remove(&call);
                    if let Some(s) = link.stream.take() {
                        s.shutdown();
                    }
                    send(&out, &tool_error(&id, NOT_OPEN));
                }
            }
            ("notifications/cancelled", None) => {
                // The client gave up on a call: the app hears of it, and nothing answers it.
                let Some(rid) = params.get("requestId") else { continue };
                let found = {
                    let mut waiting = link.waiting.lock().unwrap_or_else(|e| e.into_inner());
                    let call = waiting.iter().find(|(_, w)| w.id == *rid).map(|(c, _)| *c);
                    call.inspect(|c| {
                        waiting.remove(c);
                    })
                };
                if let (Some(c), Some(s)) = (found, link.stream.as_mut()) {
                    let line = wire::encode_request(link.next, &Request::Cancel { call: c });
                    link.next += 1;
                    let _ = writeln!(s, "{line}").and_then(|()| s.flush());
                }
            }
            (_, Some(id)) if !method.is_empty() => send(&out, &rpc_error(&id, -32601, "method not found")),
            // Other notifications (`initialized`) need nothing.
            _ => {}
        }
    }
    done.store(true, Ordering::SeqCst);
    if let Some(s) = &link.stream {
        s.shutdown();
    }
    0
}

// ---------------------------------------------------------------------------------------------
// Setting a client up (Claude Code)

/// A path for Claude Code's settings: `//` and the absolute path, which means an absolute path
/// both in permission rules (where one `/` is relative to the settings file) and in the
/// sandbox's keys. The path is in the POSIX form Claude Code turns Windows paths into before it
/// matches a rule: `C:\Users\me` is `/c/Users/me`, so `//c/Users/me`.
fn abs(p: &Path) -> String {
    format!("/{}", kvero_platform::paths::posix_form(p))
}

/// The database clients, SSH and the Azure CLI, which reach the data without the app: `az`
/// hands out the tokens Azure Monitor Logs and Azure SQL take, and runs queries itself
/// (`az monitor log-analytics query`).
const CLIENTS: [&str; 8] = ["kvero --exec", "psql", "mysql", "mariadb", "sqlcmd", "sqlite3", "ssh", "az"];

/// The Azure CLI as Windows starts it, a batch file, which a shell in WSL can start too.
const AZ_CMD: &str = "az.cmd";

/// A folder or file the client's settings close, by one of the names it goes by.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    path: std::path::PathBuf,
    folder: bool,
}

impl Place {
    /// The permission rule that keeps `tool` (`Read`, or `Edit` for every tool that writes files)
    /// away from it, and for a folder from all that is in it.
    fn rule(&self, tool: &str) -> String {
        format!("{tool}({}{})", abs(&self.path), if self.folder { "/**" } else { "" })
    }
}

/// `dir`, one of Kvero's folders, and where it and the files in it really are: it may be a link
/// into a synced folder or a dotfiles repository, and so may `connections.toml` alone, where a
/// program could read and change it by its other name.
fn places(dir: &Path) -> Vec<Place> {
    let mut found = vec![Place { path: dir.to_path_buf(), folder: true }];
    let mut add = |path: std::path::PathBuf| {
        if !found.iter().any(|p| path == p.path || (p.folder && path.starts_with(&p.path))) {
            let folder = path.is_dir();
            found.push(Place { path, folder });
        }
    };
    if let Ok(real) = dir.canonicalize() {
        add(real);
    }
    let links = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_symlink()));
    let mut targets: Vec<_> = links.filter_map(|e| e.path().canonicalize().ok()).collect();
    targets.sort();
    targets.into_iter().for_each(add);
    found
}

/// The settings snippet of PLAN-MCP section 8, with this user's paths: the tools allowed, deny
/// rules for each shell Claude Code runs commands in and for its tools that read and write
/// files, and where it has a sandbox the sandbox that does the closing. It has none on native
/// Windows, and there the snippet promises none.
///
/// Kvero's own folders are closed to reading and to writing. The config folder is one of them:
/// `connections.toml` names hosts and users, and its `mcp` and `env` say how far the client may
/// go, so a client that writes there could give itself more.
pub fn settings_snippet() -> Value {
    use kvero_platform::{paths, sandbox};
    // The folders with the profiles, and with the history and the saved session.
    let kept: Vec<Place> = [paths::config_dir(), paths::state_dir()].iter().flat_map(|d| places(d)).collect();
    let azure = paths::azure_sign_in_dirs();
    // Each client as it is and, where programs have a suffix (Windows' `.exe`), with it after
    // the program, which the shells take too.
    let suffix = std::env::consts::EXE_SUFFIX;
    let clients: Vec<String> = CLIENTS
        .iter()
        .flat_map(|c| {
            let with_suffix = (!suffix.is_empty()).then(|| match c.split_once(' ') {
                Some((program, args)) => format!("{program}{suffix} {args}"),
                None => format!("{c}{suffix}"),
            });
            std::iter::once(c.to_string()).chain(with_suffix)
        })
        .chain(std::iter::once(AZ_CMD.to_string()))
        .collect();
    let shells = sandbox::shells();
    let mut deny: Vec<String> = shells.iter().flat_map(|s| clients.iter().map(|c| format!("{}({c} *)", s.name))).collect();
    deny.extend(shells.iter().flat_map(|s| s.session_programs.iter().map(|p| format!("{}({p} *)", s.name))));
    // The runtime folder by every name it goes by: on Windows its short name, which the app
    // uses, and its long one, which a path Claude Code resolves may have.
    let runtime = paths::runtime_dir_names().into_iter().map(|path| Place { path, folder: true });
    let ours: Vec<Place> = kept.iter().cloned().chain(runtime).collect();
    let mut file_rules: Vec<String> = ours.iter().map(|p| p.rule("Read")).collect();
    file_rules.extend(azure.iter().map(|d| format!("Read({}/**)", abs(d))));
    file_rules.extend(ours.iter().map(|p| p.rule("Edit")));
    file_rules.dedup();
    deny.extend(file_rules);
    let tools: Vec<String> = wire::TOOLS.iter().map(|t| format!("mcp__kvero__{}", t.name())).collect();
    let mut snippet = json!({ "permissions": { "allow": tools, "deny": deny } });
    if let Some(hide) = sandbox::to_hide() {
        // Kvero's folders, and the session's runtime folder with its sockets, or Kvero's own
        // where there is none.
        let mut deny_write: Vec<String> = kept.iter().map(|p| abs(&p.path)).collect();
        deny_write.push(abs(&paths::session_runtime_dir().unwrap_or_else(paths::runtime_dir)));
        let mut deny_read = deny_write.clone();
        deny_read.extend(hide.socket_dirs.iter().map(|d| abs(d)));
        // Azure's sign-ins (the Azure CLI's, azd's, Azure PowerShell's, the SDKs' token cache):
        // with them a command gets the user's tokens without `az`'s name.
        deny_read.extend(azure.iter().map(|d| abs(d)));
        let withheld: Vec<Value> = hide.variables.iter().map(|v| json!({ "name": v, "mode": "deny" })).collect();
        snippet["sandbox"] = json!({
            "enabled": true,
            "allowUnsandboxedCommands": false,
            "filesystem": { "denyRead": deny_read, "denyWrite": deny_write },
            "network": { "allowedDomains": [] },
            "credentials": { "envVars": withheld }
        });
    }
    snippet
}

/// How to set Claude Code up, with the snippet. Where Claude Code has no sandbox (native
/// Windows) the setup says so, and that its rules only prevent accidents.
fn print_config() -> i32 {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "kvero".into());
    let snippet = serde_json::to_string_pretty(&settings_snippet()).unwrap_or_default();
    let sandboxed = kvero_platform::sandbox::to_hide().is_some();
    println!("Kvero over MCP");
    println!();
    println!("Any MCP client reaches Kvero by starting `{exe} mcp` as a stdio server. What follows is the setup");
    println!("for Claude Code, whose shell is a second way to the data that its settings have to close.");
    println!();
    if sandboxed {
        println!("1. Register the MCP server for your user (Claude Code keeps it in ~/.claude.json):");
        println!();
        println!("   claude mcp add --scope user --transport stdio kvero -- {exe} mcp");
        println!();
        println!("2. Merge this into ~/.claude/settings.json. It lets the tools run without Claude Code's own prompt (the");
        println!("   app asks before anything runs), and closes its other ways to the data: database clients, SSH, the");
        println!("   Azure CLI and its sign-in, the keyring, the clipboard, Kvero's history and sockets. It also keeps it");
        println!("   out of Kvero's connections, whose file says what an MCP client may do. The deny rules prevent");
        println!("   accidents; the sandbox does the closing.");
        println!();
        println!("{snippet}");
        println!();
        println!("Denying the session's runtime folder hides the D-Bus, Wayland, keyring and agent sockets from sandboxed");
        println!("commands, in every project: `systemctl --user`, rootless podman and `notify-send` stop working there.");
        println!("Add the domains your projects need (package registries) to allowedDomains; loopback and Unix sockets stay");
        println!("closed whatever it says.");
        if kvero_platform::paths::session_runtime_dir().is_none() {
            println!();
            println!("XDG_RUNTIME_DIR is not set, so the runtime folder above is Kvero's own fallback, and the session's");
            println!("sockets are not hidden by a path: they rely on the sandbox's socket filter alone.");
        }
    } else {
        println!("On native Windows they cannot close it. Claude Code has no sandbox there: its documentation says it");
        println!("\"runs commands unsandboxed\" on native Windows, and sandboxes only on macOS, Linux and WSL2. Any command");
        println!("it runs can read the database passwords from the Credential Manager, use the SSH agent and Pageant, read");
        println!("the clipboard, and connect to Kvero's control pipe, as any program of yours can.");
        println!();
        println!("1. Register the MCP server for your user (Claude Code keeps it in %USERPROFILE%\\.claude.json):");
        println!();
        println!("   claude mcp add --scope user --transport stdio kvero -- \"{exe}\" mcp");
        println!();
        println!("2. Merge this into %USERPROFILE%\\.claude\\settings.json. It lets the tools run without Claude Code's own");
        println!("   prompt (the app asks before anything runs) and denies the database clients, SSH, the Azure CLI and");
        println!("   its sign-in, and the clipboard to its Bash and PowerShell tools, and Kvero's folders (with the file");
        println!("   that says what an MCP client may do) to its Read, Edit and Write tools. These rules prevent");
        println!("   accidents only: a command can get past them, and without a sandbox nothing else stops it.");
        println!();
        println!("{snippet}");
    }
    for w in relative_azure_warnings() {
        println!();
        println!("{w}");
    }
    println!();
    if sandboxed {
        println!("3. Check it: have it run `{exe} mcp --check-sandbox` through its Bash tool. Every line should say");
        println!("   blocked. Then open the connections it may use: set \"MCP\" in their profiles (off by default).");
    } else {
        println!("For a sandbox, run Claude Code inside WSL2 and use the setup `kvero mcp --print-config` prints on");
        println!("Linux, with the folders above as /mnt/c/... paths in its denyRead. Setting \"sandbox\": {{ \"enabled\": true,");
        println!("\"failIfUnavailable\": true }} makes Claude Code refuse to start where it has no sandbox, native Windows");
        println!("among them, instead of running commands without one.");
        println!();
        println!("3. Then open the connections it may use: set \"MCP\" in their profiles (off by default). On native");
        println!("   Windows, open only those whose data you would let any command of Claude Code's read.");
    }
    0
}

// ---------------------------------------------------------------------------------------------
// Checking the sandbox

/// The probes of PLAN-MCP section 8.1: what a sandboxed command can reach. Each is a name and
/// whether it is reachable: the session's stores, as the system has them (on Windows the
/// Credential Manager in place of the bus, the agent's pipe and Pageant, the clipboard of the
/// desktop), then Kvero's folders and Azure's sign-ins.
fn probes() -> Vec<(&'static str, bool)> {
    use kvero_platform::paths;
    let mut probes = kvero_platform::sandbox::session_probes();
    // History, the saved session and the scratch database.
    let state = paths::state_dir();
    let state_readable = std::fs::read_dir(&state).is_ok() || std::fs::File::open(state.join("history.db")).is_ok();
    probes.extend([
        (CONNECTIONS, connections_reachable()),
        ("Kvero's history and saved session", state_readable),
        ("Kvero's runtime folder (the Local scratch database)", std::fs::read_dir(paths::runtime_dir()).is_ok()),
        (AZURE_SIGN_INS, azure_sign_in_reachable()),
    ]);
    probes
}

/// What the probe of [`connections_reachable`] is called.
const CONNECTIONS: &str = "Kvero's connections and settings, which say what an MCP client may do";

/// Whether the config folder or `connections.toml` can be opened, by its own name or, where one
/// is a link, by its real one: the settings close both ([`places`]). Nothing is read. What is
/// behind a link that is itself closed cannot be told from here.
fn connections_reachable() -> bool {
    let dir = kvero_platform::paths::config_dir();
    let opens = |p: &Place| if p.folder { std::fs::read_dir(&p.path).is_ok() } else { std::fs::File::open(&p.path).is_ok() };
    places(&dir).iter().any(opens) || std::fs::File::open(dir.join("connections.toml")).is_ok()
}

/// What the probe of [`azure_sign_in_reachable`] is called.
const AZURE_SIGN_INS: &str = "the Azure sign-ins (the Azure CLI's, azd's, Azure PowerShell's, the Azure SDKs' token cache)";

/// Whether a folder of Azure's sign-ins (`paths::azure_sign_in_dirs`) can be listed, as the
/// probes of Kvero's own folders try theirs: it opens the folder and reads no file. A folder
/// that does not exist holds no sign-in, and counts as blocked.
fn azure_sign_in_reachable() -> bool {
    kvero_platform::paths::azure_sign_in_dirs().iter().any(|d| std::fs::read_dir(d).is_ok())
}

/// A warning for each variable that names a folder of Azure's sign-ins relative to the folder
/// the tool runs in (`paths::azure_relative_dirs`): the Azure CLI and azd take the value as it
/// is, so a rule can name the folder only under the one Kvero runs in now, and a command run
/// elsewhere reaches the folder there (the second review of 2026-12-03).
fn relative_azure_warnings() -> Vec<String> {
    let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_else(|_| "this folder".into());
    kvero_platform::paths::azure_relative_dirs()
        .into_iter()
        .map(|(var, value)| {
            format!(
                "{var}={value:?} is a relative folder: the tool keeps its sign-in under whatever folder it runs in, so this \
                 names it under {cwd} only, and a command run in another folder reads it there. Set {var} to an absolute path."
            )
        })
        .collect()
}

fn check_sandbox() -> i32 {
    let results = probes();
    for (what, open) in &results {
        println!("{}: {what}", if *open { "reachable" } else { "blocked" });
    }
    // A folder that moves with the working directory is tried here, not everywhere.
    let relative = relative_azure_warnings();
    for w in &relative {
        println!("unsure: {w}");
    }
    if kvero_platform::sandbox::to_hide().is_none() {
        println!();
        println!("Claude Code has no sandbox on native Windows: a command it runs reaches what any program of yours can.");
    } else if std::env::var_os("CLAUDECODE").is_none() {
        println!();
        println!("This did not run inside Claude Code: run it through its Bash tool to see what its sandbox blocks.");
    }
    if results.iter().any(|(_, open)| *open) || !relative.is_empty() { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line longer than the cap is skipped to its end, never kept whole, and the lines after
    /// it are read as before; so is the last one without a line break.
    #[test]
    fn messages_longer_than_the_cap_are_skipped() {
        let long = "x".repeat(100);
        let text = format!("{{\"a\":1}}\r\n{long}\n{}\n\nlast", "y".repeat(10));
        let mut input = BufReader::with_capacity(8, text.as_bytes());
        let mut read = Vec::new();
        loop {
            match read_message(&mut input, 16) {
                Message::End => break,
                m => read.push(m),
            }
        }
        let line = |s: &str| Message::Line(s.as_bytes().to_vec());
        assert_eq!(read, [line("{\"a\":1}\r"), Message::TooLong, line("yyyyyyyyyy"), line(""), line("last")]);
        // Exactly the cap is a message; one byte more is not.
        let bytes = format!("{}\n{}", "z".repeat(16), "z".repeat(17));
        let mut input = bytes.as_bytes();
        assert_eq!(read_message(&mut input, 16), Message::Line(vec![b'z'; 16]));
        assert_eq!(read_message(&mut input, 16), Message::TooLong);
        assert_eq!(read_message(&mut input, 16), Message::End);
    }

    /// The snippet names this user's folders, with `//` for absolute paths, and every tool.
    #[test]
    fn the_snippet_has_this_users_paths() {
        let v = settings_snippet();
        let deny: Vec<&str> = v["permissions"]["deny"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let state = kvero_platform::paths::state_dir();
        assert!(deny.contains(&"Bash(kvero --exec *)"));
        assert_eq!(v["permissions"]["allow"].as_array().unwrap().len(), 6);
        // The Azure CLI hands out the tokens and runs queries itself; its folder holds the
        // sign-in, and so do azd's, Azure PowerShell's and the SDKs' (the review of
        // 2026-12-03). Named only: nothing reads them.
        assert!(deny.contains(&"Bash(az *)") && deny.contains(&"Bash(az.cmd *)"), "{deny:?}");
        let azure = kvero_platform::paths::azure_sign_in_dirs();
        for d in [".azure", ".azd", ".Azure", ".IdentityService"] {
            assert!(azure.iter().any(|a| a.ends_with(d)), "{d}: {azure:?}");
        }
        assert!(azure.iter().all(|d| deny.contains(&format!("Read({}/**)", abs(d)).as_str())), "{deny:?}");
        #[cfg(not(windows))]
        {
            assert!(deny.contains(&format!("Read(/{}/**)", state.display()).as_str()), "{deny:?}");
            assert_eq!(v["sandbox"]["allowUnsandboxedCommands"], false);
            let deny_read = v["sandbox"]["filesystem"]["denyRead"].as_array().unwrap();
            assert!(deny_read.iter().any(|p| p == "//tmp/.X11-unix"));
            assert!(azure.iter().all(|d| deny_read.iter().any(|p| *p == abs(d).as_str())), "{deny_read:?}");
        }
        // Windows: Claude Code has no sandbox there, so the snippet promises none; the rules
        // name the PowerShell tool too, and paths in the form Claude Code matches them in.
        #[cfg(windows)]
        {
            assert!(v.get("sandbox").is_none(), "{v}");
            assert!(deny.contains(&"PowerShell(psql *)") && deny.contains(&"PowerShell(Get-Clipboard *)"), "{deny:?}");
            assert!(deny.contains(&"PowerShell(psql.exe *)") && deny.contains(&"Bash(kvero.exe --exec *)"), "{deny:?}");
            assert!(deny.contains(&"PowerShell(az *)") && deny.contains(&"PowerShell(az.cmd *)"), "{deny:?}");
            let runs = kvero_platform::paths::runtime_dir_names();
            for dir in runs.iter().chain([&state, &kvero_platform::paths::config_dir()]) {
                assert!(["Read", "Edit"].iter().all(|tool| deny.contains(&format!("{tool}({}/**)", abs(dir)).as_str())), "{deny:?}");
            }
            let rule = format!("Read({}/**)", abs(&state));
            assert!(rule.starts_with("Read(//") && !rule.contains('\\'), "{rule}");
            assert!(deny.contains(&rule.as_str()), "{deny:?}");
            assert_eq!(abs(Path::new(r"C:\Users\me\AppData")), "//c/Users/me/AppData");
        }
        // Where the system describes a sandbox, the snippet has one; else none is promised.
        assert_eq!(v.get("sandbox").is_some(), kvero_platform::sandbox::to_hide().is_some(), "{v}");
        let list = tools();
        let names: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_connections", "describe", "check_sql", "propose", "explain", "run"]);
    }

    /// `--check-sandbox` tries Azure's sign-ins as it tries Kvero's folders: a folder that can
    /// be listed is reachable, one that cannot (or is not there) blocked. A variable that moves
    /// a folder to one relative to the working directory moves it under the folder the check
    /// runs in, as the Azure CLI takes it, and is warned about: a rule cannot name it for every
    /// folder (the second review of 2026-12-03). Here in a home folder of the test's own, in a
    /// child, as the environment and the working directory are shared by all tests; the folders
    /// hold no file, so there is nothing a probe could read. Not on Windows, where the local
    /// application data folder (with the SDKs' token cache) is the shell's known folder, which
    /// no variable moves.
    #[cfg(not(windows))]
    #[test]
    fn the_sandbox_check_tries_azures_sign_ins() {
        if let Some(home) = std::env::var_os("KVERO_TEST_AZURE_HOME") {
            let home = std::path::PathBuf::from(home);
            let reachable = |want: bool| {
                let found = probes().into_iter().find(|(what, _)| *what == AZURE_SIGN_INS).map(|(_, open)| open);
                assert_eq!(found, Some(want), "{:?}", kvero_platform::paths::azure_sign_in_dirs());
            };
            reachable(false);
            let relative = std::env::var_os("AZURE_CONFIG_DIR").is_some();
            let moved: &[&str] = if relative { &[".azure-work"] } else { &[] };
            for d in [".azd", ".Azure", ".IdentityService"].iter().chain(moved) {
                std::fs::create_dir_all(home.join(d)).unwrap();
                reachable(true);
                std::fs::remove_dir(home.join(d)).unwrap();
            }
            let warnings = relative_azure_warnings();
            if relative {
                assert!(warnings.len() == 1 && warnings[0].starts_with("AZURE_CONFIG_DIR=\".azure-work\" is a relative folder"), "{warnings:?}");
            } else {
                assert!(warnings.is_empty(), "{warnings:?}");
            }
            return;
        }
        for relative in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "mcp::tests::the_sandbox_check_tries_azures_sign_ins"]).current_dir(home.path());
            for var in ["HOME", "XDG_DATA_HOME"] {
                cmd.env(var, home.path());
            }
            for var in ["AZURE_CONFIG_DIR", "AZD_CONFIG_DIR"] {
                cmd.env_remove(var);
            }
            if relative {
                cmd.env("AZURE_CONFIG_DIR", ".azure-work");
            }
            cmd.env("KVERO_TEST_AZURE_HOME", home.path());
            assert!(cmd.status().unwrap().success(), "relative: {relative}");
        }
    }

    /// The settings close Kvero's config folder to reading and to writing, and its state and
    /// runtime folders to writing as well: the client could give itself more in
    /// `connections.toml`. A folder or a file that is a link is closed where it really is too.
    /// `--check-sandbox` tries the folder by both names. In a child, as the environment is
    /// shared by all tests; not on Windows, where these folders are the shell's known ones.
    #[cfg(not(windows))]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn the_settings_close_the_config_folder_by_every_name() {
        if let Some(home) = std::env::var_os("KVERO_TEST_CONFIG_HOME") {
            use kvero_platform::paths;
            let home = std::path::PathBuf::from(home);
            let v = settings_snippet();
            let list = |v: &Value| -> Vec<String> { v.as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect() };
            let deny = list(&v["permissions"]["deny"]);
            let has = |rule: String| assert!(deny.contains(&rule), "{rule} is not in {deny:?}");
            for dir in [paths::config_dir(), home.join("dotfiles/kvero"), paths::state_dir(), paths::runtime_dir()] {
                has(format!("Read(/{}/**)", dir.display()));
                has(format!("Edit(/{}/**)", dir.display()));
            }
            // The file is a link of its own, out of the folder: named as a file.
            let file = home.join("synced/connections.toml");
            has(format!("Read(/{})", file.display()));
            has(format!("Edit(/{})", file.display()));
            let runtime = paths::session_runtime_dir().unwrap();
            for key in ["denyRead", "denyWrite"] {
                let closed = list(&v["sandbox"]["filesystem"][key]);
                for path in [&paths::config_dir(), &home.join("dotfiles/kvero"), &file, &paths::state_dir(), &runtime] {
                    assert!(closed.contains(&format!("/{}", path.display())), "{key} has no {}: {closed:?}", path.display());
                }
            }
            let reachable = || probes().into_iter().find(|(what, _)| *what == CONNECTIONS).map(|(_, open)| open);
            assert_eq!(reachable(), Some(true));
            std::fs::remove_dir_all(home.join("dotfiles")).unwrap();
            assert_eq!(reachable(), Some(false), "the link leads nowhere");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        for dir in ["dotfiles/kvero", "synced", ".config", "state/kvero", "run"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::write(home.join("synced/connections.toml"), "").unwrap();
        for (target, link) in [("dotfiles/kvero", ".config/kvero"), ("synced/connections.toml", "dotfiles/kvero/connections.toml")] {
            std::fs::soft_link(home.join(target), home.join(link)).unwrap();
        }
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "mcp::tests::the_settings_close_the_config_folder_by_every_name"]).current_dir(&home);
        for (var, dir) in [("HOME", ""), ("XDG_CONFIG_HOME", ".config"), ("XDG_STATE_HOME", "state"), ("XDG_RUNTIME_DIR", "run")] {
            cmd.env(var, home.join(dir));
        }
        for var in ["AZURE_CONFIG_DIR", "AZD_CONFIG_DIR"] {
            cmd.env_remove(var);
        }
        cmd.env("KVERO_TEST_CONFIG_HOME", &home);
        assert!(cmd.status().unwrap().success());
    }

    /// What the server writes, kept for the test to read.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Write for Written {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// B56: a line on stdin that is not UTF-8 is answered as a parse error, and the server goes
    /// on with the next one instead of ending.
    #[test]
    fn a_line_that_is_not_utf8_does_not_end_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let mut input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec();
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"\xff\xfe\"}\n");
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\r\n");
        let out = Written::default();
        let status = serve(std::io::Cursor::new(input), Box::new(out.clone()), &dir.path().join("control.sock"), "/p", Duration::from_secs(10));
        assert_eq!(status, 0);
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let answers: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(answers.len(), 3, "{text}");
        assert_eq!(answers[0]["id"], 1);
        assert_eq!(answers[1]["error"]["code"], -32700);
        assert_eq!(answers[2]["id"], 3, "the line after it is answered too");
    }

    /// The server's input, handed over by the test as it goes; it ends when the sender goes.
    struct Input {
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        pending: Vec<u8>,
    }

    impl std::io::Read for Input {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pending.is_empty() {
                match self.rx.recv() {
                    Ok(bytes) => self.pending = bytes,
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.pending.len());
            buf[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            Ok(n)
        }
    }

    /// The messages written so far.
    fn messages(out: &Written) -> Vec<Value> {
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// MCP forbids progress for a call after its result. The progress thread is held after it
    /// found a call's progress due and before it sent it, while the app answers the call: the
    /// result must still come after that progress, and no progress after the result.
    #[test]
    fn no_progress_after_the_result() {
        use kvero_core::assist::Response;
        use kvero_platform::control::ControlListener;
        use std::sync::mpsc::channel;

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let listener = ControlListener::bind(&socket).unwrap();
        let (held_tx, held) = channel::<()>();
        let (go, go_rx) = channel::<()>();
        let (go_rx, first) = (Mutex::new(go_rx), AtomicBool::new(true));
        let hold: BeforeProgress = Arc::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                let _ = held_tx.send(());
                let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
        });
        let (input, rx) = channel::<Vec<u8>>();
        let out = Written::default();
        let server = {
            let (out, socket) = (out.clone(), socket.clone());
            std::thread::spawn(move || {
                serve_with(BufReader::new(Input { rx, pending: Vec::new() }), Box::new(out), &socket, "/p", Duration::from_millis(20), hold)
            })
        };
        let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "list_connections", "arguments": {}, "_meta": { "progressToken": "p" } } });
        input.send(format!("{call}\n").into_bytes()).unwrap();

        // The app's side: the hello, then the call.
        let app = listener.accept().unwrap();
        app.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(app.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let (number, _) = wire::decode_request(line.trim()).unwrap();

        held.recv_timeout(Duration::from_secs(10)).expect("the call's progress comes due");
        let mut writer = app;
        writeln!(writer, "{}", wire::encode_response(number, &Response::Connections(Vec::new()))).unwrap();
        writer.flush().unwrap();
        let answered = |out: &Written| messages(out).iter().any(|m| m["id"] == 7);
        // The answer has its chance to overtake the progress being sent.
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until && !answered(&out) {
            std::thread::sleep(Duration::from_millis(10));
        }
        go.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !answered(&out) {
            assert!(Instant::now() < until, "the call is answered");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Ticks after the answer find nothing due.
        std::thread::sleep(Duration::from_millis(100));
        drop(input);
        assert_eq!(server.join().unwrap(), 0);

        let all = messages(&out);
        let at = all.iter().position(|m| m["id"] == 7).unwrap();
        let is_progress = |m: &Value| m["method"] == "notifications/progress" && m["params"]["progressToken"] == "p";
        assert!(all[..at].iter().any(is_progress), "{all:?}");
        assert!(!all[at..].iter().any(is_progress), "progress after the result: {all:?}");
    }
}
