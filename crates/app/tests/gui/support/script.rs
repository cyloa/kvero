//! The engine's part for a scripted rig, played against the commands the app sent, as the real
//! engine would: the runs of a tab start in the order they were sent, an `Open` on a tab drops
//! the runs sent to its old session, a run cancelled while it waited ends as it starts. Every
//! event a scripted test hands the app is made here (by [`Script`], [`Run`] and the rig's
//! engine methods), so the protocol's next shape changes this file and not the tests. Where a
//! test plays an order of events, it says why the engine can send it;
//! `crates/engine/tests/protocol.rs` checks the engine's side on SQLite.
//!
//! Each event carries the number of the session it comes from, as the engine's do. A tab's
//! `Open` starts a new session (a new task in the engine); the old one keeps reporting until it
//! ends with `Closed`. So the script keeps each tab's sessions, and stamps an event with the
//! session that sends it: a run's events with the session the run was sent to, a new task's
//! `NotConnected` with the newest session, `Closed` with the oldest one still there, and
//! anything else of the tab's (another state, `Connected`) with the session that works: the one
//! of the run started last and not ended, else the newest.
//!
//! A test that plays a run of its own by hand takes it with [`Rig::run_of`] and gives its events
//! through the same [`Run`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::SystemTime;

use kvero::prompts::PromptDialog;
use kvero_core::driver::{Column, ColumnKind, DbError, Engine, Stage, Summary};
use kvero_core::result::{ChunkBuilder, ResultState};
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_engine::{
    Answer, Command, Event, History, HistoryLimits, HistorySource, JobEnd, NewHistoryEntry, PromptKind, RefreshId, Refusal, RunEvent, RunId, SessionId,
    SessionInfo, TabEvent, TabId, TabState, TxState,
};
use kvero_ui::window::NamedKey;

use super::{NONE, Recorder, Rig};

/// A run the engine took and has not started yet.
pub struct Queued {
    pub run: RunId,
    /// The session it was sent to.
    pub session: SessionId,
    pub sql: String,
    pub mcp: bool,
    pub cancelled: bool,
}

/// The Local query a refresh runs when it worked: its tab, its run and its SQL.
pub type LocalQuery = (TabId, RunId, String);

/// What the engine does, as far as the tests need it.
#[derive(Default)]
pub struct Script {
    /// The commands read so far.
    pub read: usize,
    /// Per tab: the runs taken and not started yet, oldest first, as the tab's task takes them.
    pub queued: HashMap<TabId, VecDeque<Queued>>,
    /// Tabs whose session is open.
    pub connected: HashSet<TabId>,
    /// Per tab: the sessions whose task has not ended yet, oldest first.
    pub sessions: HashMap<TabId, VecDeque<SessionId>>,
    /// The runs started and not ended, in the order they started, with their session.
    pub under_way: Vec<(TabId, RunId, SessionId)>,
    /// Each refresh sent, with the Local query it runs when it worked.
    pub refreshes: Vec<(RefreshId, Option<LocalQuery>)>,
    pub next_prompt: u64,
}

impl Script {
    /// Run `run` goes to the tab's newest session, after the ones waiting there.
    fn queue(&mut self, tab: TabId, run: RunId, sql: &str, mcp: bool) {
        let session = self.sessions.get(&tab).and_then(|s| s.back().copied()).unwrap_or_else(|| panic!("tab {tab} was opened"));
        self.queued.entry(tab).or_default().push_back(Queued { run, session, sql: sql.to_string(), mcp, cancelled: false });
    }
}

/// A run the engine started, and its events.
#[derive(Clone, Debug)]
pub struct Run {
    pub tab: TabId,
    pub run: RunId,
    /// The session it runs on.
    pub session: SessionId,
    pub sql: String,
    /// Ended as it started (cancelled while it waited).
    pub ended: bool,
}

/// Columns of integers, named `names`.
pub fn int_columns(names: &[&str]) -> Arc<[Column]> {
    names.iter().map(|n| Column::new(*n, "int", ColumnKind::Integer)).collect::<Vec<_>>().into()
}

impl Run {
    /// Hands the app an event of this run.
    pub fn send(&self, r: &mut Rig, event: RunEvent) {
        r.event(Event::Tab { tab: self.tab, session: self.session, event: TabEvent::Run { run: self.run, event } });
    }

    /// As [`Run::send`], without a frame after it.
    pub fn send_undrawn(&self, r: &mut Rig, event: RunEvent) {
        r.event_undrawn(Event::Tab { tab: self.tab, session: self.session, event: TabEvent::Run { run: self.run, event } });
    }

    /// The run starts.
    pub fn started(&self, r: &mut Rig) {
        self.send(r, RunEvent::Started);
    }

    /// The tab's state, from the session this run is on.
    pub fn state(&self, r: &mut Rig, state: TabState) {
        r.event(Event::Tab { tab: self.tab, session: self.session, event: TabEvent::State(state) });
    }

    /// The tab's transaction state, from the session this run is on.
    pub fn tx(&self, r: &mut Rig, state: TxState) {
        r.event(Event::Tab { tab: self.tab, session: self.session, event: TabEvent::Transaction(state) });
    }

    pub fn statement(&self, r: &mut Rig, index: usize, range: Range<usize>) {
        self.send(r, RunEvent::StatementStarted { index, range });
    }

    pub fn columns(&self, r: &mut Rig, set: u32, names: &[&str]) {
        self.send(r, RunEvent::Columns { set, columns: int_columns(names) });
    }

    /// Rows of one integer column.
    pub fn rows(&self, r: &mut Rig, set: u32, values: &[i64]) {
        let mut b = ChunkBuilder::new(1);
        for v in values {
            b.push_i64(*v);
            b.end_row();
        }
        self.send(r, RunEvent::Rows { set, chunk: Arc::new(b.take().unwrap()) });
    }

    pub fn result(&self, r: &mut Rig, set: u32, state: ResultState) {
        self.send(r, RunEvent::ResultState { set, state, note: None });
    }

    /// The result waits for `FetchMore`: the tab pauses, then the result.
    pub fn pause(&self, r: &mut Rig, set: u32) {
        self.state(r, TabState::Paused);
        self.result(r, set, ResultState::Paused);
    }

    /// The engine's answer to `FetchMore`: the tab runs again, the result loads.
    pub fn fetched(&self, r: &mut Rig, set: u32) {
        self.state(r, TabState::Running);
        self.result(r, set, ResultState::Loading);
    }

    pub fn statement_done(&self, r: &mut Rig, index: usize, summary: Summary) {
        self.send(r, RunEvent::StatementDone { index, summary });
    }

    /// The engine refuses the client's SQL before it reaches the server (an MCP run).
    pub fn mcp_refused(&self, r: &mut Rig, reason: &'static str) {
        self.send(r, RunEvent::McpRefused(reason));
    }

    /// One statement over the whole SQL, with one complete result of `values` in `column`.
    pub fn select(&self, r: &mut Rig, column: &str, values: &[i64]) {
        self.statement(r, 0, 0..self.sql.len());
        self.columns(r, 0, &[column]);
        self.rows(r, 0, values);
        self.result(r, 0, ResultState::Complete);
        self.statement_done(r, 0, Summary { result_sets: 1, rows: values.len() as u64, ..Summary::default() });
    }

    /// The run's start and one statement over the whole SQL with one result of one row in
    /// column `n`, which stays paused unless `done`; then, if `done`, the run's end alone,
    /// recorded in the history.
    pub fn one_row(&self, r: &mut Rig, done: bool) {
        self.started(r);
        self.statement(r, 0, 0..self.sql.len());
        self.columns(r, 0, &["n"]);
        self.rows(r, 0, &[1]);
        self.result(r, 0, if done { ResultState::Complete } else { ResultState::Paused });
        self.statement_done(r, 0, Summary { result_sets: 1, ..Summary::default() });
        if done {
            self.run_done(r, Summary { result_sets: 1, rows: 1, ..Summary::default() }, true);
        }
    }

    /// The run's end alone, as `summary` says. A run `recorded` is in the rig's history file
    /// first, as the engine writes it there, with the time range it was sent with where it
    /// said one: the app asks the file whether it still holds a tab's runs before it closes the
    /// tab without asking.
    pub fn run_done(&self, r: &mut Rig, summary: Summary, recorded: bool) {
        r.script.under_way.retain(|(t, x, _)| (*t, *x) != (self.tab, self.run));
        if recorded {
            let tab = r.app.tabs().iter().find(|t| t.id() == self.tab);
            let (connection, dialect) = tab.map_or((String::new(), Engine::Sqlite), |t| (t.connection().id.clone(), t.connection().engine));
            let range = tab.and_then(|t| t.run_range().or_else(|| t.results().iter().rev().find_map(|x| x.range)));
            let mut h = History::open(&super::history_path(r.dir.path()), HistoryLimits::default()).unwrap();
            let entry = NewHistoryEntry {
                time: SystemTime::now(),
                connection,
                dialect,
                sql: self.sql.clone(),
                duration: summary.elapsed,
                rows: summary.rows,
                error: summary.error.as_ref().map(ToString::to_string),
                source: HistorySource::User,
                range,
            };
            h.record(&entry).unwrap();
        }
        self.send(r, RunEvent::Done { summary, recorded });
    }

    /// The run ends as the engine ends it: the transaction state if it changed, the tab idle,
    /// then the run's end, recorded in the history.
    pub fn end(&self, r: &mut Rig, summary: Summary, tx: Option<TxState>) {
        if let Some(tx) = tx {
            self.tx(r, tx);
        }
        self.state(r, TabState::Idle);
        self.run_done(r, summary, true);
    }

    pub fn done(&self, r: &mut Rig) {
        self.end(r, Summary::default(), None);
    }

    pub fn failed(&self, r: &mut Rig, error: DbError) {
        self.end(r, Summary { error: Some(error), ..Summary::default() }, None);
    }

    /// Cut off by a cancel (or given up for the next run, from a pause): the result is
    /// truncated, the statement and the run end cancelled. It ran, so the history has it.
    pub fn cancelled(&self, r: &mut Rig, sets: &[u32]) {
        for s in sets {
            self.result(r, *s, ResultState::Truncated);
        }
        self.statement_done(r, 0, Summary { cancelled: true, ..Summary::default() });
        self.state(r, TabState::Idle);
        self.run_done(r, Summary { cancelled: true, ..Summary::default() }, true);
    }
}

impl Rig {
    // What the app sent -----------------------------------------------------------------------

    /// How many commands sent so far `f` accepts.
    pub fn count(&self, f: impl Fn(&Command) -> bool) -> usize {
        self.rec.0.lock().unwrap().iter().filter(|c| f(c)).count()
    }

    /// The SQL of every `Run` sent to the tab, in order.
    pub fn sent_runs(&self, tab: TabId) -> Vec<String> {
        let cmds = self.rec.0.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                Command::Run { tab: t, sql, .. } if *t == tab => Some(sql.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many sessions the app opened on the tab.
    pub fn opens(&self, tab: TabId) -> usize {
        self.count(|c| matches!(c, Command::Open { tab: t, .. } | Command::OpenMcp { tab: t, .. } if *t == tab))
    }

    pub fn closed(&self, tab: TabId) -> bool {
        self.count(|c| matches!(c, Command::Close { tab: t } if *t == tab)) > 0
    }

    pub fn schema_loads(&self, connection: &str) -> usize {
        self.count(|c| matches!(c, Command::LoadSchema { connection: id, .. } if id == connection))
    }

    /// The app's answer to prompt `prompt`, if it sent one.
    pub fn answer_sent(&self, prompt: u64) -> Option<Answer> {
        self.rec.0.lock().unwrap().iter().find_map(|c| match c {
            Command::Answer { prompt: p, answer } if *p == prompt => Some(answer.clone()),
            _ => None,
        })
    }

    // What the app shows of a tab ------------------------------------------------------------

    /// The active tab's id.
    pub fn tab_id(&self) -> TabId {
        self.tab().id()
    }

    pub fn has_tab(&self, tab: TabId) -> bool {
        self.tabs().iter().any(|t| t.id() == tab)
    }

    /// The SQL each result of the tab says it came from.
    pub fn results(&self, tab: TabId) -> Vec<String> {
        self.tab_of(tab).results().iter().map(|r| r.sql.clone()).collect()
    }

    /// The rows each result of the tab holds.
    pub fn rows(&self, tab: TabId) -> Vec<u64> {
        self.tab_of(tab).results().iter().map(|r| r.set.rows()).collect()
    }

    pub fn messages(&self, tab: TabId) -> Vec<String> {
        self.tab_of(tab).messages().lines.iter().map(|l| l.text.clone()).collect()
    }

    /// Switches the active tab to the connection the switcher finds for `name`.
    pub fn switch_to(&mut self, name: &str) {
        self.chord("p", kvero_ui::window::ModifiersState::CONTROL);
        self.type_text(name);
        self.key(NamedKey::Enter, NONE);
    }

    /// Ctrl+W on the active tab asks before closing it because of its text; the question is
    /// closed again.
    pub fn ctrl_w_asks(&mut self) -> bool {
        self.chord("w", kvero_ui::window::ModifiersState::CONTROL);
        let asks = super::asks_to_close(self);
        if asks {
            self.key(NamedKey::Escape, NONE);
        }
        asks
    }

    // The engine's part ----------------------------------------------------------------------

    /// Reads the commands sent since the last look, as the engine takes them in.
    pub fn sync(&mut self) {
        let cmds = self.rec.0.lock().unwrap();
        let s = &mut self.script;
        for c in &cmds[s.read..] {
            match c {
                Command::Run { tab, run, sql, .. } => s.queue(*tab, *run, sql, false),
                Command::McpRun { tab, run, sql, .. } => s.queue(*tab, *run, sql, true),
                // A new task for the tab: what the old one had not started never starts. The
                // old task ends after it, under its own session.
                Command::Open { tab, session, .. } | Command::OpenMcp { tab, session, .. } => {
                    s.queued.remove(tab);
                    s.connected.remove(tab);
                    s.sessions.entry(*tab).or_default().push_back(*session);
                }
                Command::Close { tab } => {
                    s.queued.remove(tab);
                    s.connected.remove(tab);
                }
                // Runs that wait end as they start.
                Command::Cancel { tab } => {
                    for q in s.queued.entry(*tab).or_default().iter_mut() {
                        q.cancelled = true;
                    }
                }
                Command::CancelMcp { tab, run } => {
                    for q in s.queued.entry(*tab).or_default().iter_mut().filter(|q| q.run == *run) {
                        q.cancelled = true;
                    }
                }
                Command::RefreshPins { refresh, then, .. } => s.refreshes.push((*refresh, then.clone())),
                _ => {}
            }
        }
        s.read = cmds.len();
    }

    /// The tab's task takes its next run: it starts, its session opens if it is not open, and
    /// it runs. One cancelled while it waited ends as it starts, with nothing recorded.
    pub fn start(&mut self, tab: TabId) -> Run {
        let run = self.begin(tab);
        if run.ended {
            return run;
        }
        if !self.script.connected.contains(&tab) {
            run.state(self, TabState::Connecting);
            self.login_ok(tab);
        }
        run.state(self, TabState::Running);
        run
    }

    /// As [`Rig::start`], up to the run's start: the test opens the session (an SSH login).
    pub fn begin(&mut self, tab: TabId) -> Run {
        self.sync();
        let q = self.script.queued.get_mut(&tab).and_then(VecDeque::pop_front).unwrap_or_else(|| panic!("no run sent to tab {tab} waits to start"));
        let run = Run { tab, run: q.run, session: q.session, sql: q.sql, ended: q.cancelled };
        self.script.under_way.push((tab, run.run, run.session));
        run.send(self, RunEvent::Started);
        if q.cancelled {
            run.run_done(self, Summary { cancelled: true, ..Summary::default() }, false);
        }
        run
    }

    /// Run `run` of tab `tab`, to play by hand, on the session the tab has now: one the app
    /// sent (a `Run`, or the Local query of a refresh) with its SQL, or one the test makes up
    /// with none. Nothing of it is played yet.
    pub fn run_of(&self, tab: TabId, run: RunId) -> Run {
        let sql = self.rec.0.lock().unwrap().iter().find_map(|c| match c {
            Command::Run { tab: t, run: x, sql, .. } if (*t, *x) == (tab, run) => Some(sql.clone()),
            Command::RefreshPins { then: Some((t, x, sql)), .. } if (*t, *x) == (tab, run) => Some(sql.clone()),
            _ => None,
        });
        Run { tab, run, session: self.session_of(tab), sql: sql.unwrap_or_default(), ended: false }
    }

    /// The run the app sent to tab `tab` last (a `Run`, or the Local query of a refresh), as
    /// [`Rig::run_of`].
    pub fn last_run(&self, tab: TabId) -> Run {
        self.run_of(tab, last_run(&self.rec, tab))
    }

    /// The session tab `tab` has now, whose events the app takes.
    pub fn session_of(&self, tab: TabId) -> SessionId {
        self.tabs().iter().find(|t| t.id() == tab).map_or(0, |t| t.session())
    }

    /// An event of the session tab `tab` has now, as the engine sends it.
    pub fn tab_event(&mut self, tab: TabId, event: TabEvent) {
        let session = self.session_of(tab);
        self.event(Event::Tab { tab, session, event });
    }

    /// The tab's session is open: `Connected`, then idle (it runs once [`Rig::tab_state`] says so).
    pub fn login_ok(&mut self, tab: TabId) {
        let engine = self.tab_of(tab).connection().engine;
        self.script.connected.insert(tab);
        let session = self.working_session(tab);
        let info = SessionInfo { engine, server_version: None, database: None, schema: None, tls: false, legacy_tls: false, signed_in: None };
        self.event(Event::Tab { tab, session, event: TabEvent::Connected(info) });
        self.tab_state(tab, TabState::Idle);
    }

    /// The tab's session could not be opened, and the run that wanted it ends with `error`.
    pub fn login_failed(&mut self, run: &Run, error: DbError) {
        run.state(self, TabState::Disconnected);
        let summary = Summary { error: Some(error), ..Summary::default() };
        run.run_done(self, summary, true);
    }

    /// The engine refuses the run sent to the tab last, for the reason that reads `why`: the
    /// tab is busy, or the engine has no such tab.
    pub fn refuse(&mut self, tab: TabId, why: &str) {
        self.sync();
        let q = self.script.queued.get_mut(&tab).and_then(VecDeque::pop_back).unwrap_or_else(|| panic!("no run sent to tab {tab} to refuse"));
        let why = [Refusal::Busy, Refusal::NoTab, Refusal::McpTab, Refusal::NotMcpTab]
            .into_iter()
            .find(|r| r.error().message == why)
            .unwrap_or_else(|| panic!("no refusal of the engine's says {why:?}"));
        self.event(Event::RunRefused { tab, run: q.run, why });
    }

    /// The engine refuses the MCP run sent to the tab last because the tab still runs
    /// something (its paused result was fetched on).
    pub fn refuse_mcp_busy(&mut self, tab: TabId) {
        self.sync();
        let q = self.script.queued.get_mut(&tab).and_then(VecDeque::pop_back).unwrap_or_else(|| panic!("no MCP run sent to tab {tab}"));
        assert!(q.mcp, "only an MCP run is refused as busy");
        self.event(Event::RunRefused { tab, run: q.run, why: Refusal::Busy });
    }

    /// The engine could not carry out an `Open` of the tab (it has no such connection). It has
    /// no tab of that number then: runs sent to it after the `Open` are refused.
    pub fn open_failed(&mut self, tab: TabId, why: &str) {
        self.sync();
        let session = self.newest_session(tab);
        self.event(Event::Tab { tab, session, event: TabEvent::OpenFailed(DbError::new(Stage::Driver, why)) });
    }

    /// The tab's state, from the session that sends it (see the module's doc).
    pub fn tab_state(&mut self, tab: TabId, state: TabState) {
        self.sync();
        let session = match state {
            TabState::NotConnected => self.newest_session(tab),
            TabState::Closed => self.script.sessions.get_mut(&tab).and_then(VecDeque::pop_front).unwrap_or_else(|| panic!("tab {tab} has a task to end")),
            _ => self.working_session(tab),
        };
        self.event(Event::Tab { tab, session, event: TabEvent::State(state) });
    }

    /// The session the tab's last `Open` made.
    fn newest_session(&self, tab: TabId) -> SessionId {
        self.script.sessions.get(&tab).and_then(|s| s.back().copied()).unwrap_or_else(|| panic!("tab {tab} was opened"))
    }

    /// The session that works: the one of the tab's run started last and not ended, else the
    /// newest.
    fn working_session(&self, tab: TabId) -> SessionId {
        let running = self.script.under_way.iter().rev().find(|(t, ..)| *t == tab).map(|(.., s)| *s);
        running.unwrap_or_else(|| self.newest_session(tab))
    }

    /// Answers the last `LoadSchema` of `connection` with an empty table list: its tree is
    /// loaded.
    pub fn schema_loaded(&mut self, connection: &str) {
        let request = self
            .rec
            .0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|c| match c {
                Command::LoadSchema { connection: id, request } if id == connection => Some(request.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the schema of {connection} was asked for"));
        let part = SchemaPart::Tables(vec![]);
        self.event(Event::Schema { connection: connection.into(), request, result: Ok(part) });
    }

    /// The levels of `connection`'s schema the app asked for, in the order it asked.
    pub fn schema_requests(&self, connection: &str) -> Vec<SchemaRequest> {
        let rec = self.rec.0.lock().unwrap();
        rec.iter()
            .filter_map(|c| match c {
                Command::LoadSchema { connection: id, request } if id == connection => Some(request.clone()),
                _ => None,
            })
            .collect()
    }

    /// The engine answers `request` of `connection`'s schema with `part`, with no frame after
    /// it: as it does when many levels come at once, between two frames.
    pub fn schema_part(&mut self, connection: &str, request: SchemaRequest, part: SchemaPart) {
        self.event_undrawn(Event::Schema { connection: connection.into(), request, result: Ok(part) });
    }

    /// The refresh sent `k`-th (from 0) ended. One that worked runs its Local query in its tab
    /// next, as the engine does.
    pub fn refresh_done(&mut self, k: usize, result: Result<(), DbError>) {
        self.sync();
        let (refresh, then) = self.script.refreshes.get(k).cloned().unwrap_or_else(|| panic!("refresh {k} was sent"));
        let ok = result.is_ok();
        let end = match result {
            Ok(()) => JobEnd::Done(()),
            Err(e) => JobEnd::Failed(e),
        };
        self.event(Event::RefreshDone { refresh, end });
        if ok && let Some((tab, run, sql)) = then {
            self.script.queue(tab, run, &sql, false);
        }
    }

    /// The engine asks the user; the question shows. On a rig with `.keyring()` it offers
    /// "Remember" where the question allows it. The prompt's id.
    pub fn ask(&mut self, kind: PromptKind) -> u64 {
        self.script.next_prompt += 1;
        let prompt = self.script.next_prompt;
        self.event(Event::Prompt { prompt, kind });
        assert!(self.top::<PromptDialog>().is_some_and(|p| p.prompt == prompt), "the question shows");
        prompt
    }

    /// Types `secret` into the question that shows, ticks "Remember" if `remember`, and sends it.
    pub fn answer_secret(&mut self, secret: &str, remember: bool) {
        assert!(self.top::<PromptDialog>().is_some(), "a question shows");
        self.type_text(secret);
        if remember {
            self.key(NamedKey::Tab, NONE);
            self.key(NamedKey::Space, NONE);
        }
        self.key(NamedKey::Enter, NONE);
        assert!(self.top::<PromptDialog>().is_none(), "the question was answered");
    }

    /// The title of the question that shows: what it asks, and for whom.
    pub fn question(&self) -> String {
        self.modal::<PromptDialog>().title().to_string()
    }
}

/// The run the app sent to tab `tab` last: a `Run`, or the Local query of a refresh.
pub fn last_run(rec: &Recorder, tab: TabId) -> RunId {
    rec.0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::Run { tab: t, run, .. } if *t == tab => Some(*run),
            Command::RefreshPins { then: Some((t, run, _)), .. } if *t == tab => Some(*run),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a run was sent to tab {tab}"))
}

/// The refresh the app sent last.
pub fn last_refresh(rec: &Recorder) -> u64 {
    rec.0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::RefreshPins { refresh, .. } => Some(*refresh),
            _ => None,
        })
        .expect("a refresh was sent")
}

/// The commands sent so far whose debug form starts with `kind`, in that form.
pub fn commands(rec: &Recorder, kind: &str) -> Vec<String> {
    rec.0.lock().unwrap().iter().map(|c| format!("{c:?}")).filter(|c| c.starts_with(kind)).collect()
}
