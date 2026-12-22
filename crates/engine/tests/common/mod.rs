//! Shared by the engine's integration tests: an engine harness that collects events, the
//! Docker rig with the engine's connections to it, and the scenarios every engine goes through
//! alike (`scenarios.rs`).
//!
//! The rig is the one every crate's tests share (`kvero_testkit::Rig`): an sshd in front of
//! PostgreSQL, SQL Server, MySQL and MariaDB servers, by the project's Docker rules. Its
//! containers are named `kvero-test-engine-…`, publish their ports on 127.0.0.1 with ports
//! Docker picks, and are removed on drop. The servers listen in the sshd's network namespace on
//! shifted ports (PostgreSQL 5433, 5434, …; SQL Server 1435; MySQL 3307; MariaDB 3308; the two
//! without TLS 3309 and 3310).

#![allow(dead_code)]

mod scenarios;
pub mod ssh_server;
pub mod upload;

// Not every test file runs a scenario.
#[allow(unused_imports)]
pub use scenarios::*;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use kvero_core::config::azure::fingerprint;
use kvero_core::config::{Connection, SshAuth, SshProfile, TlsMode};
use kvero_core::driver::{DbError, Engine as Kind, Message, QueryStats, RunRange, Stage, Summary};
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_core::secrets::{Secret, SecretKey, Secrets};
use kvero_engine::{Answer, Command, Delivery, Engine, EngineOptions, Event, HostKeyDecision, JobEnd, PromptKind, RunEvent, RunId, SessionInfo, Split, TabId};

// ---------------------------------------------------------------------------------------------
// Engine harness

/// What a run produced.
#[derive(Debug, Default)]
pub struct Outcome {
    pub sets: Vec<ResultSet>,
    pub messages: Vec<Message>,
    pub statements: Vec<Summary>,
    pub summary: Summary,
    pub notes: Vec<String>,
    pub states: Vec<ResultState>,
    /// The time range the run was sent with (Azure Monitor Logs).
    pub range: Option<RunRange>,
    /// What the server said each statement cost, with the result sets it covers (Azure
    /// Monitor Logs). A render is put on its set.
    pub stats: Vec<(std::ops::Range<u32>, Arc<QueryStats>)>,
}

impl Outcome {
    /// The cell of a result set as `write_plain` text, `NULL` for NULL.
    pub fn text(&self, set: usize, row: u64, col: usize) -> String {
        let cell = self.sets[set].cell(row, col).expect("cell exists");
        if cell.is_null() {
            return "NULL".into();
        }
        let mut s = String::new();
        kvero_core::value::write_plain(cell, &mut s);
        s
    }

    pub fn rows(&self, set: usize) -> Vec<Vec<String>> {
        let rs = &self.sets[set];
        (0..rs.rows()).map(|r| (0..rs.columns().len()).map(|c| self.text(set, r, c)).collect()).collect()
    }
}

pub type Answerer = Box<dyn Fn(&PromptKind) -> Answer + Send>;

pub struct Harness {
    pub engine: Option<Engine>,
    pub events: Receiver<Event>,
    pub answer: Answerer,
    /// Every prompt that was asked, by kind.
    pub asked: Vec<String>,
    /// Events seen while waiting for something else.
    pub seen: Vec<Event>,
    pub scratch: PathBuf,
    /// The last run collected per tab.
    pub last_run: std::collections::HashMap<TabId, u64>,
    /// The number the harness gave the last run it sent; they rise, as the app's do.
    pub next_run: RunId,
    /// Where each connection it started with goes, by its id: what an approved run is held to.
    pub targets: std::collections::HashMap<String, u64>,
}

/// An event in one line, without row data.
pub fn brief(e: &Event) -> String {
    match e.run() {
        Some((tab, run, RunEvent::Rows { set, chunk })) => format!("Rows tab {tab} run {run} set {set}: {} rows", chunk.rows()),
        Some((tab, run, RunEvent::Columns { set, columns })) => {
            format!("Columns tab {tab} run {run} set {set}: {:?}", columns.iter().map(|c| &c.name).collect::<Vec<_>>())
        }
        _ => format!("{e:?}"),
    }
}

/// The tab and run an event belongs to.
pub fn event_run(e: &Event) -> Option<(TabId, u64)> {
    e.run().map(|(tab, run, _)| (tab, run))
}

/// Whether `e` is the end of a run of `tab`.
pub fn run_done(e: &Event, tab: TabId) -> bool {
    matches!(e.run(), Some((t, _, RunEvent::Done { .. })) if t == tab)
}

/// The summary of a run's end.
pub fn done_summary(e: Event) -> Summary {
    match e {
        Event::Tab { event: kvero_engine::TabEvent::Run { event: RunEvent::Done { summary, .. }, .. }, .. } => summary,
        e => panic!("not the end of a run: {e:?}"),
    }
}

/// Whether `e` says a result of `tab` paused.
pub fn paused(e: &Event, tab: TabId) -> bool {
    matches!(e.run(), Some((t, _, RunEvent::ResultState { state: ResultState::Paused, .. })) if t == tab)
}

/// Whether `e` says `tab`'s session is now in `state`.
pub fn tab_state(e: &Event, tab: TabId, state: kvero_engine::TabState) -> bool {
    matches!(e, Event::Tab { tab: t, event: kvero_engine::TabEvent::State(s), .. } if *t == tab && *s == state)
}

/// Whether `e` says `tab`'s transaction state is now `state`.
pub fn tx_state(e: &Event, tab: TabId, state: kvero_engine::TxState) -> bool {
    matches!(e, Event::Tab { tab: t, event: kvero_engine::TabEvent::Transaction(s), .. } if *t == tab && *s == state)
}

impl Harness {
    /// Starts an engine that may run the Azure CLI of its settings, the test's fake one, as if
    /// the user had let it before.
    pub fn start(opts: EngineOptions, answer: Answerer) -> Harness {
        if let (Some(cli), Some(record)) = (&opts.settings.azure_cli, &opts.trusted_scripts)
            && Path::new(cli).exists()
        {
            kvero_engine::testing::allow_azure_cli(record, cli);
        }
        Harness::start_asking(opts, answer)
    }

    /// [`Harness::start`] where the user has not let the Azure CLI of the settings run yet.
    pub fn start_asking(mut opts: EngineOptions, answer: Answerer) -> Harness {
        let scratch = opts.scratch_dir.clone();
        // Settings given whole keep the user's own `az` out all the same.
        if opts.settings.azure_cli.is_none() {
            opts.settings.azure_cli = Some(kvero_engine::testing::no_azure_cli(&scratch));
        }
        let targets = opts.connections.iter().map(|c| (c.id.clone(), fingerprint(c, &opts.ssh))).collect();
        let (engine, events) = Engine::start(opts).expect("engine starts");
        Harness { engine: Some(engine), events, answer, asked: Vec::new(), seen: Vec::new(), scratch, last_run: Default::default(), next_run: 0, targets }
    }

    pub fn send(&self, c: Command) {
        self.engine.as_ref().expect("running").send(c);
    }

    /// A number for a run the test sends itself (an MCP run, a refresh's Local query).
    pub fn run_id(&mut self) -> RunId {
        self.next_run += 1;
        self.next_run
    }

    /// Sends `sql` to run in `tab` for the grid, cut into batches; the run's number.
    pub fn send_run(&mut self, tab: TabId, sql: impl Into<String>) -> RunId {
        let run = self.run_id();
        self.send(Command::Run { tab, run, sql: sql.into(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
        run
    }

    /// The next event, answering prompts on the way.
    pub fn next(&mut self, timeout: Duration) -> Option<Event> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(Event::Prompt { prompt, kind }) => {
                    self.asked.push(match &kind {
                        PromptKind::HostKey(_) => "host key".to_string(),
                        PromptKind::SshPassword { .. } => "ssh password".to_string(),
                        PromptKind::KeyPassphrase { .. } => "passphrase".to_string(),
                        PromptKind::KeyboardInteractive(_) => "keyboard-interactive".to_string(),
                        PromptKind::DatabasePassword { connection, retry, .. } => {
                            format!("database password {} retry={retry}", connection.as_deref().unwrap_or("(none)"))
                        }
                        PromptKind::LegacyTls { connection, .. } => format!("legacy tls {}", connection.as_deref().unwrap_or("(none)")),
                        PromptKind::EntraToken { connection, again, .. } => format!("entra token {} again={again}", connection.as_deref().unwrap_or("(none)")),
                        PromptKind::RunScript { name, script, .. } => format!("run script {script} for {name}"),
                        PromptKind::RunAzureCli { program } => format!("run azure cli {program}"),
                        PromptKind::HandOver { name, auth, place, .. } => format!("{} login of {name} at {}", auth.key(), place.target.address()),
                    });
                    let a = (self.answer)(&kind);
                    self.send(Command::Answer { prompt, answer: a });
                }
                Ok(e) => return Some(e),
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Waits for an event `f` accepts (also one already seen), keeping the others in `seen`.
    pub fn wait_for(&mut self, timeout: Duration, mut f: impl FnMut(&Event) -> bool) -> Event {
        if let Some(i) = self.seen.iter().position(&mut f) {
            return self.seen.remove(i);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next(left) {
                Some(e) if f(&e) => return e,
                Some(e) => self.seen.push(e),
                None => panic!("timed out; last seen: {:#?}", self.seen.iter().rev().take(30).map(brief).collect::<Vec<_>>()),
            }
        }
    }

    pub fn open(&mut self, tab: TabId, connection: &str) {
        self.send(Command::Open { tab, session: 0, connection: connection.to_string(), connect: false });
    }

    /// Runs `sql` in `tab` and collects everything until the run is done. With `fetch_all`, a
    /// paused result is fetched on.
    pub fn run(&mut self, tab: TabId, sql: &str, fetch_all: bool) -> Outcome {
        self.send_run(tab, sql);
        self.collect(tab, fetch_all, Duration::from_secs(60))
    }

    /// Collects the events of the next run in `tab` (the first one not collected before) until
    /// its end.
    pub fn collect(&mut self, tab: TabId, fetch_all: bool, timeout: Duration) -> Outcome {
        let after = self.last_run.get(&tab).copied().unwrap_or(0);
        let started = self.wait_for(timeout, |e| matches!(e.run(), Some((t, run, RunEvent::Started)) if t == tab && run > after));
        let (_, run, _) = started.run().expect("a run's start");
        self.last_run.insert(tab, run);
        let mut o = Outcome::default();
        let deadline = Instant::now() + timeout;
        // Events of this run that arrived while waiting for something else.
        let mut pending: Vec<Event> = Vec::new();
        let mut i = 0;
        while i < self.seen.len() {
            if event_run(&self.seen[i]) == Some((tab, run)) {
                pending.push(self.seen.remove(i));
            } else {
                i += 1;
            }
        }
        let mut pending = pending.into_iter();
        loop {
            let e = match pending.next() {
                Some(e) => e,
                None => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match self.next(left) {
                        Some(e) => e,
                        None => panic!(
                            "run {run} in tab {tab} timed out with {} sets, {:?} rows, states {:?}; last seen: {:#?}",
                            o.sets.len(),
                            o.sets.iter().map(|s| s.rows()).collect::<Vec<_>>(),
                            o.states,
                            self.seen.iter().rev().take(30).map(brief).collect::<Vec<_>>()
                        ),
                    }
                }
            };
            // An MCP run's plans and refusal stay for the caller, who builds the client's answer
            // from them.
            if event_run(&e) != Some((tab, run)) || matches!(e.run(), Some((_, _, RunEvent::Explained(_) | RunEvent::McpRefused(_)))) {
                self.seen.push(e);
                continue;
            }
            let Event::Tab { event: kvero_engine::TabEvent::Run { event, .. }, .. } = e else { unreachable!() };
            match event {
                RunEvent::Columns { columns, .. } => o.sets.push(ResultSet::new(columns.to_vec())),
                RunEvent::Rows { chunk, .. } => o.sets.last_mut().expect("columns first").push_shared(chunk),
                RunEvent::ResultState { state, note, .. } => {
                    o.states.push(state);
                    if let Some(n) = note {
                        o.notes.push(n);
                    }
                    if let Some(s) = o.sets.last_mut() {
                        s.set_state(state);
                    }
                    if state == ResultState::Paused && fetch_all {
                        self.send(Command::FetchMore { tab });
                    }
                }
                RunEvent::Message(message) => o.messages.push(message),
                RunEvent::Range(range) => o.range = Some(range),
                RunEvent::Render { set, render } => o.sets[set as usize].set_render(Some(render)),
                RunEvent::Statistics { sets, stats } => o.stats.push((sets, stats)),
                RunEvent::StatementDone { summary, .. } => o.statements.push(summary),
                RunEvent::Done { summary, .. } => {
                    o.summary = summary;
                    return o;
                }
                _ => {}
            }
        }
    }

    /// The default settings, for a `SetConfig`, with the Azure CLI that is not there that the
    /// harness started with: the user's own `az` stays out after the change too.
    pub fn default_settings(&self) -> kvero_core::config::Settings {
        kvero_core::config::Settings { azure_cli: Some(kvero_engine::testing::no_azure_cli(&self.scratch)), ..Default::default() }
    }

    /// Stops the engine and checks it says so.
    pub fn stop(&mut self) {
        if let Some(e) = self.engine.take() {
            e.shutdown();
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The resident memory of the test process (engine included), in bytes.
pub fn rss() -> u64 {
    kvero_platform::memory::rss().expect("VmRSS can be read")
}

/// Rows of `tab` among the events seen so far.
pub fn seen_rows(h: &Harness, tab: TabId) -> u64 {
    h.seen
        .iter()
        .filter_map(|e| match e.run() {
            Some((t, _, RunEvent::Rows { chunk, .. })) if t == tab => Some(chunk.rows() as u64),
            _ => None,
        })
        .sum()
}

/// How many rows arrive within `wait`, of any tab; the events are kept in `seen`.
pub fn rows_for(h: &mut Harness, wait: Duration) -> u64 {
    let mut n = 0;
    let deadline = Instant::now() + wait;
    while let Some(e) = h.next(deadline.saturating_duration_since(Instant::now())) {
        if let Some((_, _, RunEvent::Rows { chunk, .. })) = e.run() {
            n += chunk.rows() as u64;
        }
        h.seen.push(e);
    }
    n
}

/// A number for names that must not repeat within a test run.
pub fn rand_suffix() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

/// Secrets that hold the database password of each `(connection id, password)`, so no prompt is
/// needed for them.
pub fn stored(ids: &[(&str, &str)]) -> Arc<Secrets> {
    let s = Arc::new(Secrets::session_only("tests"));
    for (id, pw) in ids {
        s.set(&SecretKey::database(id), Secret::new(*pw), false).unwrap();
    }
    s
}

/// An engine with `conns` and the rig's SSH profile, its files in a folder of its own in the
/// rig's, answering prompts with [`answers`]`(password)`.
pub fn engine(rig: &Rig, conns: Vec<Connection>, password: &'static str, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
    engine_in(rig.dir.path(), conns, vec![rig.ssh_profile()], password, tweak)
}

/// [`engine`] in a folder of its own in `dir`, with the SSH profiles `ssh`.
pub fn engine_in(dir: &Path, conns: Vec<Connection>, ssh: Vec<SshProfile>, password: &'static str, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
    let dir = dir.join(format!("engine-{}", rand_suffix()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut o = options(&dir, conns, ssh);
    tweak(&mut o);
    Harness::start(o, answers(password))
}

/// Runs the staged connection test `id` of `conn`; returns the stages it passed and its end.
pub fn test_steps(h: &mut Harness, id: u64, conn: Connection, rig: &Rig) -> (Vec<Stage>, Result<SessionInfo, DbError>) {
    h.seen.clear();
    h.send(Command::Test { test: id, connection: Box::new(conn), ssh: vec![rig.ssh_profile()], scripts: Vec::new(), password: None });
    let done = h.wait_for(Duration::from_secs(60), |e| matches!(e, Event::TestDone { test, .. } if *test == id));
    let steps = h
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::TestStep { test, passed } if *test == id => Some(*passed),
            _ => None,
        })
        .collect();
    let Event::TestDone { result, .. } = done else { unreachable!() };
    (steps, result)
}

/// Tab A (`tab_a`) pauses on `big`, a result of several hundred MiB, through SSH; tab B
/// (`tab_b`) on the same connection, so behind the same SSH session, runs `quick` again and again
/// for `busy`, each run answered promptly; the schema session of `conn` loads; the process does
/// not grow by more than a few MiB (nothing of the paused result is read ahead into memory); then
/// A fetches one more page and is cancelled, and works again. `quick` returns one row whose first
/// cell is `want`. The test must run [`alone`], as the memory is the whole process's.
pub fn paused_result_holds_nothing_up(h: &mut Harness, conn: &str, big: &str, quick: &str, want: &str, busy: Duration) {
    const T: Duration = Duration::from_secs(30);
    let (tab_a, tab_b) = (101, 102);
    h.open(tab_a, conn);
    h.open(tab_b, conn);
    assert_eq!(h.run(tab_b, quick, false).text(0, 0, 0), want);
    assert_eq!(h.run(tab_a, quick, false).text(0, 0, 0), want);
    let before = rss();

    h.seen.clear();
    h.send_run(tab_a, big);
    h.wait_for(T, |e| paused(e, tab_a));
    let first = seen_rows(h, tab_a);
    assert!((1000..=1536).contains(&first), "the first page is about 1,000 rows, got {first}");

    // Tab B keeps working while A's channel is not read.
    let started = Instant::now();
    let (mut runs, mut slowest, mut peak) = (0u32, Duration::ZERO, before);
    while started.elapsed() < busy {
        let t0 = Instant::now();
        let o = h.run(tab_b, quick, false);
        let took = t0.elapsed();
        assert!(o.summary.error.is_none(), "run {runs} in tab B: {:?}", o.summary.error);
        assert_eq!(o.text(0, 0, 0), want);
        assert!(took < Duration::from_secs(2), "run {runs} in tab B took {took:?}");
        slowest = slowest.max(took);
        peak = peak.max(rss());
        runs += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    let t0 = Instant::now();
    h.send(Command::LoadSchema { connection: conn.into(), request: SchemaRequest::Databases });
    let e = h.wait_for(T, |e| matches!(e, Event::Schema { .. }));
    assert!(matches!(e, Event::Schema { result: Ok(_), .. }), "{e:?}");
    let schema = t0.elapsed();
    assert!(schema < Duration::from_secs(5), "the schema took {schema:?}");
    peak = peak.max(rss());
    let grown = peak.saturating_sub(before);
    eprintln!(
        "{conn}: {runs} runs in tab B over {:?}, slowest {slowest:?}; schema {schema:?}; RSS {} MiB before, \
         peak {} MiB (+{} KiB) while A was paused",
        started.elapsed(),
        before >> 20,
        peak >> 20,
        grown >> 10
    );
    assert!(runs >= 10, "only {runs} runs in tab B");
    assert!(grown < 24 << 20, "RSS grew by {} KiB while a result was paused", grown >> 10);
    assert_eq!(seen_rows(h, tab_a), first, "no rows of A arrived while it was paused");

    // A goes on by one page, and is cancelled.
    h.seen.clear();
    h.send(Command::FetchMore { tab: tab_a });
    h.wait_for(T, |e| paused(e, tab_a));
    let more = seen_rows(h, tab_a);
    assert!((1000..=1536).contains(&more), "one more page, got {more}");
    let t0 = Instant::now();
    h.send(Command::Cancel { tab: tab_a });
    let summary = done_summary(h.wait_for(T, |e| run_done(e, tab_a)));
    assert!(summary.cancelled && summary.error.is_none(), "{summary:?}");
    assert!(t0.elapsed() < Duration::from_secs(10), "cancelling the paused result took {:?}", t0.elapsed());
    assert_eq!(h.run(tab_a, quick, false).text(0, 0, 0), want);
    assert_eq!(h.run(tab_b, quick, false).text(0, 0, 0), want);
}

/// Loads `request` of the schema of `connection` and waits for that part, which must load.
pub fn schema(h: &mut Harness, connection: &str, request: SchemaRequest) -> SchemaPart {
    h.send(Command::LoadSchema { connection: connection.into(), request: request.clone() });
    let e = h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::Schema { connection: c, request: r, .. } if c == connection && *r == request));
    let Event::Schema { result, .. } = e else { unreachable!() };
    result.unwrap()
}

/// The warning a run gives when it had to open a new session because the old one was lost.
pub fn reconnect_warning(o: &Outcome) -> Option<&Message> {
    o.messages.iter().find(|m| m.level == kvero_core::driver::MessageLevel::Warning && m.text.contains("uses a new session"))
}

// ---------------------------------------------------------------------------------------------
// The round trip through Local

/// What a job that is expected to be done gave; a job that ended otherwise fails the test.
pub fn done<T: std::fmt::Debug>(end: JobEnd<T>) -> T {
    match end {
        JobEnd::Done(t) => t,
        other => panic!("the job did not end done: {other:?}"),
    }
}

/// Pins `sql` of `connection` as `name` and returns how the pin ended.
pub fn pin(h: &mut Harness, name: &str, connection: &str, sql: &str, trim: bool) -> JobEnd<u64> {
    h.send(Command::Pin {
        pin: kvero_engine::PinRequest { name: name.into(), connection: connection.into(), sql: sql.into(), trim_trailing_spaces: trim, range: None },
        tab: None,
    });
    let e = h.wait_for(Duration::from_secs(60), |e| matches!(e, Event::PinDone { name: n, .. } if n == name));
    let Event::PinDone { end, .. } = e else { unreachable!() };
    end
}

/// Pins `sql` of `connection` as `name` on `tab`'s session (the tab shows that connection and
/// is idle, also inside a transaction) and returns how the pin ended.
pub fn pin_on_tab(h: &mut Harness, name: &str, connection: &str, sql: &str, tab: TabId) -> JobEnd<u64> {
    h.send(Command::Pin {
        pin: kvero_engine::PinRequest { name: name.into(), connection: connection.into(), sql: sql.into(), trim_trailing_spaces: false, range: None },
        tab: Some(tab),
    });
    let e = h.wait_for(Duration::from_secs(60), |e| matches!(e, Event::PinDone { name: n, .. } if n == name));
    let Event::PinDone { end, .. } = e else { unreachable!() };
    end
}

/// What the schema session told of the columns of result set `set` of run `run` of `tab`
/// ([`kvero_engine::TabEvent::FromSchema`]), waiting for it.
pub fn from_schema_of(h: &mut Harness, tab: TabId, run: RunId, set: u32) -> Vec<kvero_core::driver::FromSchema> {
    let e = h.wait_for(
        Duration::from_secs(30),
        |e| matches!(e, Event::Tab { tab: t, event: kvero_engine::TabEvent::FromSchema { run: r, set: s, .. }, .. } if *t == tab && *r == run && *s == set),
    );
    let Event::Tab { event: kvero_engine::TabEvent::FromSchema { columns, .. }, .. } = e else { unreachable!() };
    columns
}

/// The orders the schema session told for result set `set` of run `run` of `tab`, waiting for
/// them ([`from_schema_of`]).
pub fn orders_of(h: &mut Harness, tab: TabId, run: RunId, set: u32) -> Vec<Option<kvero_core::collate::Order>> {
    from_schema_of(h, tab, run, set).into_iter().map(|f| f.order).collect()
}

/// Whether the schema session told anything of any result of run `run` of `tab` so far.
pub fn told_orders(h: &Harness, tab: TabId, run: RunId) -> bool {
    h.seen.iter().any(|e| matches!(e, Event::Tab { tab: t, event: kvero_engine::TabEvent::FromSchema { run: r, .. }, .. } if *t == tab && *r == run))
}

/// The pinned tables as the engine last listed them.
pub fn pins(h: &Harness) -> Vec<kvero_engine::PinInfo> {
    h.seen.iter().rev().find_map(|e| if let Event::Pins(p) = e { Some(p.clone()) } else { None }).unwrap_or_default()
}

/// One column type on its way through Local: a source table with a unique `id` and a column `v`
/// of the type, holding the values worth testing.
pub struct Trip<'a> {
    pub table: &'a str,
    /// Literals in the SQL of both sides that `v` is compared with (`<`, `=`, `>`).
    pub probes: &'a [&'a str],
    /// Whether `ORDER BY v` must agree.
    pub order: bool,
    /// Whether the order is asked of every row, not only of those where `v IS NOT NULL`.
    pub every_row: bool,
    /// Whether equal values must agree (a self-join on `v`, `count(DISTINCT v)`).
    pub equal: bool,
    /// Whether `v` reads the same on both sides.
    pub same: fn(&str, &str) -> bool,
    /// Whether `v` must end up exact text in Local ([`kvero_engine::PinInfo::exact_columns`]).
    pub exact: bool,
    /// Questions (as [`round_trip`] writes them, with `{t}`) whose server answer is known to be
    /// wrong, so they are not asked.
    pub skip: &'a [&'a str],
}

impl<'a> Trip<'a> {
    pub fn new(table: &'a str, same: fn(&str, &str) -> bool) -> Trip<'a> {
        Trip { table, probes: &[], order: true, every_row: false, equal: true, same, exact: false, skip: &[] }
    }

    pub fn probes(mut self, probes: &'a [&'a str]) -> Self {
        self.probes = probes;
        self
    }

    pub fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    /// Text the server sorts by its collation, where SQLite sorts bytes.
    pub fn unordered(mut self) -> Self {
        self.order = false;
        self
    }

    /// Values the server compares by rules that find different values equal, where SQLite
    /// compares their text or bytes: text without case, accents or trailing spaces (PLAN section
    /// 9, known limits), binary padded with zero bytes.
    pub fn collated(mut self) -> Self {
        self.order = false;
        self.equal = false;
        self
    }

    /// A type the server has no order or equality for (`json`, `xml`): only the values are
    /// compared.
    pub fn values_only(mut self) -> Self {
        self.order = false;
        self.equal = false;
        self
    }

    /// A composite type, whose `IS NOT NULL` is true only where every field is (PostgreSQL):
    /// the order is asked of every row, and the table has no NULL row, as SQLite sorts NULL
    /// first and PostgreSQL last.
    pub fn composite(mut self) -> Self {
        self.every_row = true;
        self
    }

    pub fn skip(mut self, questions: &'a [&'a str]) -> Self {
        self.skip = questions;
        self
    }
}

/// Numbers read the same when they are the same number: exactly, in plain notation (`10.50` is
/// `10.5`); through doubles where one side writes an exponent.
pub fn same_number(a: &str, b: &str) -> bool {
    if a.contains(['e', 'E']) || b.contains(['e', 'E']) {
        return matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(x), Ok(y)) if x == y);
    }
    kvero_core::local::local_exact_text(a) == kvero_core::local::local_exact_text(b)
}

pub fn same_text(a: &str, b: &str) -> bool {
    a == b
}

/// Booleans as a server writes them (`true`, `t`, `1`) and as Local stores them (`1`).
pub fn same_bool(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> &str {
        match s {
            "true" | "t" | "1" | "TRUE" => "1",
            "false" | "f" | "0" | "FALSE" => "0",
            other => other,
        }
    }
    norm(a) == norm(b)
}

/// Uuids, which Local lower-cases.
pub fn same_lowercase(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The rows one side answers with, or its error.
type Reply = Result<Vec<Vec<String>>, String>;

/// Pins each trip's table from `connection` into Local and asks both sides the same questions: the
/// values; the order of `v`; which rows are below, equal to and above each probe; which rows
/// have equal values; how many distinct values there are. The server's answer is the expected
/// one, so no test states its own. Returns what differs, one line each, for every trip.
pub fn round_trip(h: &mut Harness, connection: &str, source_tab: TabId, local_tab: TabId, trips: &[Trip<'_>]) -> Vec<String> {
    let mut problems = Vec::new();
    for trip in trips {
        let t = trip.table;
        let pinned = format!("rt_{}", t.rsplit('.').next().unwrap_or(t));
        let end = pin(h, &pinned, connection, &format!("SELECT id, v FROM {t}"), false);
        if !end.is_done() {
            problems.push(format!("{t}: pinning failed: {end:?}"));
            continue;
        }
        let exact = pins(h).into_iter().find(|p| p.name == pinned).map(|p| p.exact_columns).unwrap_or_default();
        let want_exact: Vec<String> = if trip.exact { vec!["v".into()] } else { Vec::new() };
        if exact != want_exact {
            problems.push(format!("{t}: exact text columns {exact:?}, expected {want_exact:?}"));
        }
        let mut ask = |sql: &str| -> (Reply, Reply) {
            let mut on = |tab: TabId, table: &str| {
                let o = h.run(tab, &sql.replace("{t}", table), true);
                match o.summary.error {
                    Some(e) => Err(e.to_string()),
                    None => Ok(o.sets.first().map(|_| o.rows(0)).unwrap_or_default()),
                }
            };
            (on(source_tab, t), on(local_tab, &pinned))
        };
        let (src, local) = ask("SELECT id, v FROM {t} ORDER BY id");
        match (src, local) {
            (Ok(src), Ok(local)) if src.len() == local.len() => {
                for (s, l) in src.iter().zip(&local) {
                    if s[0] != l[0] || !(s[1] == l[1] || (trip.same)(&s[1], &l[1])) {
                        problems.push(format!("{t}: row {} is {:?} on the server, {:?} in Local", s[0], s[1], l[1]));
                    }
                }
            }
            (src, local) => problems.push(format!("{t}: values {src:?} on the server, {local:?} in Local")),
        }
        let mut questions = Vec::new();
        if trip.equal {
            questions.push("SELECT a.id, b.id FROM {t} a JOIN {t} b ON a.v = b.v ORDER BY a.id, b.id".to_string());
            questions.push("SELECT count(DISTINCT v) FROM {t}".to_string());
        }
        if trip.order && trip.every_row {
            questions.push("SELECT id FROM {t} ORDER BY v, id".into());
        } else if trip.order {
            questions.push("SELECT id FROM {t} WHERE v IS NOT NULL ORDER BY v, id".into());
        }
        for p in trip.probes {
            for op in ["<", "=", ">"] {
                questions.push(format!("SELECT id FROM {{t}} WHERE v {op} {p} ORDER BY id"));
            }
        }
        for q in questions.into_iter().filter(|q| !trip.skip.contains(&q.as_str())) {
            let (src, local) = ask(&q);
            if src != local {
                problems.push(format!("{t}: {q}\n    server: {src:?}\n    Local:  {local:?}"));
            }
        }
    }
    problems
}

/// Engine options for a test: [`EngineOptions::isolated`] in `dir`, with `connections` and the
/// SSH profiles `ssh`.
pub fn options(dir: &Path, connections: Vec<Connection>, ssh: Vec<SshProfile>) -> EngineOptions {
    let mut o = EngineOptions::isolated(dir);
    o.connections = connections;
    o.ssh = ssh;
    o
}

/// A connection to the SQLite file at `path`, as `id`.
pub fn sqlite_connection(id: &str, path: &Path) -> Connection {
    let mut c = Connection::new(Kind::Sqlite);
    c.id = id.into();
    c.name = format!("file {id}");
    c.database = Some(path.display().to_string());
    c
}

/// Holds the history file's write lock. The engine records each run at its end, on the core
/// thread, and waits there for the lock as long as the history's busy timeout (2 s): commands
/// sent meanwhile are then taken up together, in the order sent, before any tab works on one.
pub fn hold_history(dir: &Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(dir.join("state").join("history.db")).unwrap();
    c.execute_batch("BEGIN EXCLUSIVE").unwrap();
    c
}

/// Runs a statement in `tab` and returns once it is done, when the core thread goes on to
/// record it and waits for the lock [`hold_history`] holds.
pub fn hold_core(h: &mut Harness, tab: TabId) {
    h.send_run(tab, "SELECT 1");
    h.wait_for(Duration::from_secs(20), |e| matches!(e.run(), Some((t, _, RunEvent::StatementDone { .. })) if t == tab));
}

/// Answers host keys with "trust once", database passwords and pasted Entra ID tokens with
/// `password`, lets every script before connecting and the Azure CLI of the settings run, and
/// every login go where it goes.
pub fn answers(password: &'static str) -> Answerer {
    Box::new(move |k| match k {
        PromptKind::HostKey(_) => Answer::HostKey(HostKeyDecision::AcceptOnce),
        PromptKind::RunScript { .. } | PromptKind::RunAzureCli { .. } | PromptKind::HandOver { .. } => Answer::Allow { remember: false },
        PromptKind::DatabasePassword { .. } | PromptKind::EntraToken { .. } => {
            Answer::Secret { secret: kvero_core::secrets::Secret::new(password), remember: false }
        }
        _ => Answer::Cancel,
    })
}

// ---------------------------------------------------------------------------------------------
// Docker rig

// What the tests name of the rig; not every test file names all of it.
#[allow(unused_imports)]
pub use kvero_testkit::{MSSQL_PASSWORD, MY_DB, MY_PASSWORD, MY_USER, Other, PG_DB, PG_PASSWORD, PG_USER, PgTls};

/// Tests that measure the memory of the process run alone: every rig holds this lock shared,
/// [`alone`] takes it exclusively, so such a test waits for the others in the process to end and
/// no other test starts while it runs.
static PROCESS: RwLock<()> = RwLock::new(());

thread_local! {
    static ALONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes the calling test the only one in the process until the guard is dropped (see
/// [`PROCESS`]); take it before starting the rig.
pub fn alone() -> RwLockWriteGuard<'static, ()> {
    let g = PROCESS.write().unwrap_or_else(|p| p.into_inner());
    ALONE.with(|a| a.set(true));
    g
}

/// The shared rig (`kvero_testkit::Rig`, an sshd with the servers behind it) with the engine's
/// connections and SSH profile to reach them.
pub struct Rig {
    /// First, so the containers are gone before another test may run [`alone`].
    servers: kvero_testkit::Rig,
    /// Shared hold on [`PROCESS`], unless the test runs [`alone`].
    _process: Option<RwLockReadGuard<'static, ()>>,
}

impl std::ops::Deref for Rig {
    type Target = kvero_testkit::Rig;

    fn deref(&self) -> &kvero_testkit::Rig {
        &self.servers
    }
}

impl Rig {
    /// An sshd and one PostgreSQL server per entry of `pgs`, on ports 5433, 5434, …
    pub fn start(pgs: &[PgTls]) -> Rig {
        Rig::start_with(pgs, &[])
    }

    /// An sshd, PostgreSQL servers as in [`Rig::start`], and the `others`.
    pub fn start_with(pgs: &[PgTls], others: &[Other]) -> Rig {
        let process = (!ALONE.with(|a| a.get())).then(|| PROCESS.read().unwrap_or_else(|p| p.into_inner()));
        Rig { servers: kvero_testkit::Rig::start("engine", pgs, others), _process: process }
    }

    /// A connection to the server of kind `o` through the sshd, as `localhost:<port>` there.
    pub fn other_connection(&self, id: &str, o: Other) -> Connection {
        let s = self.other(o);
        let (engine, user, db) = match o {
            Other::Mssql | Other::MssqlLegacy => (Kind::Mssql, "sa", None),
            _ => (Kind::Mysql, MY_USER, Some(MY_DB)),
        };
        let mut c = Connection::new(engine);
        c.id = id.into();
        c.name = format!("{} {id}", o.label());
        c.ssh = Some("jump".into());
        c.host = Some("localhost".into());
        c.port = Some(s.port);
        c.database = db.map(str::to_string);
        c.user = Some(user.into());
        c.tls = Some(TlsMode::Prefer);
        c
    }

    /// [`Rig::other_connection`] without SSH, through the published port.
    pub fn other_direct(&self, id: &str, o: Other) -> Connection {
        let mut c = self.other_connection(id, o);
        c.ssh = None;
        c.host = Some("127.0.0.1".into());
        c.port = Some(self.other(o).published);
        c
    }

    pub fn ssh_profile(&self) -> SshProfile {
        SshProfile {
            name: "jump".into(),
            host: "127.0.0.1".into(),
            user: Some("tester".into()),
            port: Some(self.ssh_port),
            auth: SshAuth::Key,
            key: Some(self.key.display().to_string()),
            jump: None,
            via: Default::default(),
            before: None,
        }
    }

    /// A connection to server `pg` through the sshd, as `localhost:<port>` seen from there.
    pub fn connection(&self, id: &str, pg: usize) -> Connection {
        let mut c = Connection::new(Kind::Postgres);
        c.id = id.into();
        c.name = format!("PG {id}");
        c.ssh = Some("jump".into());
        c.host = Some("localhost".into());
        c.port = Some(self.pgs[pg].port);
        c.database = Some(PG_DB.into());
        c.user = Some(PG_USER.into());
        c.tls = Some(TlsMode::Prefer);
        c
    }

    /// A connection to server `pg` without SSH, through its published port.
    pub fn direct(&self, id: &str, pg: usize) -> Connection {
        let mut c = self.connection(id, pg);
        c.ssh = None;
        c.host = Some("127.0.0.1".into());
        c.port = Some(self.pgs[pg].published);
        c
    }
}
