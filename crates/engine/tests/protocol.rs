//! The engine's side of the protocol with the app, on SQLite files and Local (no Docker): the
//! orders of events the app's scripted tests play (`crates/app/tests/gui/support/script.rs`)
//! and the engine's refusals: which runs start and in which order, which are refused and how,
//! what a replaced tab's old task still says, and that refreshes run side by side.
//!
//! The test numbers what it sends, as the app does: runs, sessions and refreshes. Every event
//! about one of them carries that number back, so each event is matched by it.
//!
//! The engine starts from the harness's options (`common::options`). The rig keeps its own log
//! of events instead of the harness's waits: these tests compare where events came in that log
//! (one run's end before another's start), which a wait that takes events out cannot tell.

mod common;

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use common::{brief, event_run as run_of, options, paused};
use kvero_core::assist::check::Purpose;
use kvero_core::config::Connection;
use kvero_core::driver::{Engine as Kind, Stage, Summary};
use kvero_core::result::ResultState;
use kvero_engine::{
    Command, Delivery, Engine, Event, History, HistoryLimits, HistorySource, JobEnd, LOCAL_CONNECTION_ID, PinRequest, Refusal, RunEvent, RunId, SessionId,
    Split, TabEvent, TabId, TabState,
};

const T: Duration = Duration::from_secs(30);

/// About a second of SQLite's time, for one row.
const SLOW: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2000000) SELECT count(*) AS n FROM c";

/// A run that only a cancel ends, for a test that needs it still under way when the next command
/// comes, however long that takes on a loaded machine.
const ENDLESS: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) AS n FROM c";

/// A million rows, one per step: paged as the settings say.
const MANY: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000) SELECT x FROM c";

/// The engine and every event it sent so far.
struct Rig {
    engine: Option<Engine>,
    events: Receiver<Event>,
    /// Every event, in the order the engine sent it.
    log: Vec<Event>,
    /// Where [`Rig::wait`] starts looking, and what it returned before.
    from: usize,
    taken: Vec<usize>,
    dir: tempfile::TempDir,
    /// The number of the last run sent; they rise, as the app's do.
    next_run: RunId,
}

fn sqlite(id: &str, path: &Path) -> Connection {
    let mut c = Connection::new(Kind::Sqlite);
    c.id = id.into();
    c.name = format!("file {id}");
    c.database = Some(path.display().to_string());
    c
}

impl Rig {
    /// The engine on two SQLite files, `a` and `b`, with `row_page` rows to a page.
    fn start(row_page: u32) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let mut connections = Vec::new();
        for id in ["a", "b"] {
            let path = dir.path().join(format!("{id}.sqlite"));
            rusqlite::Connection::open(&path).unwrap().execute_batch("PRAGMA user_version = 1;").unwrap();
            connections.push(sqlite(id, &path));
        }
        let mut o = options(dir.path(), connections, Vec::new());
        o.settings.row_page = row_page;
        let (engine, events) = Engine::start(o).expect("the engine starts");
        Rig { engine: Some(engine), events, log: Vec::new(), from: 0, taken: Vec::new(), dir, next_run: 0 }
    }

    fn send(&self, c: Command) {
        self.engine.as_ref().expect("running").send(c);
    }

    /// Opens tab `tab` on `connection` as session `session`.
    fn open(&self, tab: TabId, session: SessionId, connection: &str) {
        self.send(Command::Open { tab, session, connection: connection.into(), connect: false });
    }

    /// Sends `sql` to run in `tab`; the run's number.
    fn run(&mut self, tab: TabId, sql: &str) -> RunId {
        self.next_run += 1;
        let run = self.next_run;
        self.send(Command::Run { tab, run, sql: sql.into(), delivery: Delivery::Grid, split: Split::Batches, range: None });
        run
    }

    /// Sends the client's `sql` to run in MCP tab `tab`; the run's number.
    fn mcp(&mut self, tab: TabId, sql: &str) -> RunId {
        self.next_run += 1;
        let run = self.next_run;
        self.send(Command::McpRun { tab, run, sql: sql.into(), purpose: Purpose::Run, source: HistorySource::McpGranted, range: None });
        run
    }

    /// Waits for an event `f` accepts, from the last [`Rig::mark`] on, that no wait returned
    /// before (it may have come while waiting for another); its place in the log.
    fn wait(&mut self, what: &str, mut f: impl FnMut(&Event) -> bool) -> usize {
        if let Some(i) = (self.from..self.log.len()).find(|i| !self.taken.contains(i) && f(&self.log[*i])) {
            self.taken.push(i);
            return i;
        }
        let deadline = Instant::now() + T;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(Event::Prompt { kind, .. }) => panic!("nothing should be asked: {kind:?}"),
                Ok(e) => {
                    let hit = f(&e);
                    self.log.push(e);
                    if hit {
                        self.taken.push(self.log.len() - 1);
                        return self.log.len() - 1;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    panic!("timed out waiting for {what}; since: {:#?}", self.log[self.from..].iter().map(brief).collect::<Vec<_>>())
                }
                Err(RecvTimeoutError::Disconnected) => panic!("the engine is gone"),
            }
        }
    }

    /// From here on [`Rig::wait`] looks only at events that come after this; the place.
    fn mark(&mut self) -> usize {
        self.from = self.log.len();
        self.from
    }

    /// Takes in what else comes within `d`.
    fn settle(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match self.events.recv_timeout(left) {
                Ok(e) => self.log.push(e),
                Err(_) => break,
            }
        }
    }

    /// The place of the first event from `from` on that `f` accepts.
    fn find(&self, from: usize, f: impl Fn(&Event) -> bool) -> Option<usize> {
        self.log.iter().skip(from).position(f).map(|i| from + i)
    }

    /// The run that the first result naming `column` belongs to.
    fn run_of_column(&self, column: &str) -> RunId {
        self.log
            .iter()
            .find_map(|e| match e.run() {
                Some((_, run, RunEvent::Columns { columns, .. })) if columns.iter().any(|c| c.name == column) => Some(run),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a result with column {column}"))
    }

    /// The summary of the end at `at`, and whether its SQL was recorded.
    fn summary_at(&self, at: usize) -> (&Summary, bool) {
        match self.log[at].run() {
            Some((_, _, RunEvent::Done { summary, recorded })) => (summary, *recorded),
            _ => panic!("not the end of a run: {}", brief(&self.log[at])),
        }
    }

    /// Waits until run `run` of `tab` (of [`SLOW`] or [`ENDLESS`]) steps through its statement:
    /// SQLite prepared it and said its columns.
    fn slow_started(&mut self, tab: TabId, run: RunId) {
        self.wait("the slow run's start", |e| started(e, tab, run));
        self.wait("the slow run's columns", |e| matches!(e.run(), Some((t, r, RunEvent::Columns { .. })) if t == tab && r == run));
    }

    fn history(&self) -> Vec<(String, HistorySource)> {
        let h = History::open(&self.dir.path().join("state").join("history.db"), HistoryLimits::default()).unwrap();
        h.search("", None, 100).unwrap().into_iter().map(|e| (e.sql, e.source)).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(e) = self.engine.take() {
            e.shutdown();
        }
    }
}

fn started(e: &Event, tab: TabId, run: RunId) -> bool {
    matches!(e.run(), Some((t, r, RunEvent::Started)) if t == tab && r == run)
}

fn run_done(e: &Event, tab: TabId, run: RunId) -> bool {
    matches!(e.run(), Some((t, r, RunEvent::Done { .. })) if t == tab && r == run)
}

/// The state `e` says session `session` of `tab` is in now.
fn state_of(e: &Event, tab: TabId, session: SessionId) -> Option<TabState> {
    match e {
        Event::Tab { tab: t, session: s, event: TabEvent::State(state) } if *t == tab && *s == session => Some(*state),
        _ => None,
    }
}

/// The session an event of a tab comes from.
fn session_of(e: &Event) -> Option<SessionId> {
    match e {
        Event::Tab { session, .. } => Some(*session),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------

/// Runs sent to a tab back to back, before its task took any: each is either refused, by its
/// number, or runs; those that run start in the order sent, and each ends before the next
/// starts. Their results come under their own number.
#[test]
fn runs_of_a_tab_start_in_the_order_sent_one_after_the_other() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let names = ["first", "second", "third"];
    let runs: Vec<RunId> = names.iter().map(|name| r.run(1, &format!("SELECT 1 AS {name}"))).collect();
    let mut ended = 0;
    while ended < 3 {
        r.wait("three runs to end or be refused", |e| matches!(e.run(), Some((1, _, RunEvent::Done { .. }))) || matches!(e, Event::RunRefused { tab: 1, .. }));
        ended += 1;
    }
    let starts: Vec<RunId> = r
        .log
        .iter()
        .filter_map(|e| match e.run() {
            Some((1, run, RunEvent::Started)) => Some(run),
            _ => None,
        })
        .collect();
    let refused: Vec<RunId> = r
        .log
        .iter()
        .filter_map(|e| match e {
            Event::RunRefused { tab: 1, run, .. } => Some(*run),
            _ => None,
        })
        .collect();
    // Each run sent either started or was refused, never both.
    let mut all: Vec<RunId> = starts.iter().chain(&refused).copied().collect();
    all.sort();
    assert_eq!(all, runs, "started {starts:?}, refused {refused:?}");
    // In the order sent, and each result under its own run.
    assert!(starts.windows(2).all(|w| w[0] < w[1]), "{starts:?}");
    for (name, run) in names.iter().zip(&runs).filter(|(_, run)| starts.contains(run)) {
        assert_eq!(r.run_of_column(name), *run, "{name}");
    }
    // One after the other: nothing of a run comes after the next one started.
    let mut current = None;
    for e in &r.log {
        if let Some((1, run)) = run_of(e) {
            if matches!(e.run(), Some((_, _, RunEvent::Started))) {
                assert!(current.is_none(), "a run started before the one before it ended");
                current = Some(run);
            } else {
                assert_eq!(current, Some(run), "{}", brief(e));
            }
            if matches!(e.run(), Some((_, _, RunEvent::Done { .. }))) {
                current = None;
            }
        }
    }
}

/// A run sent while the tab runs one is refused as busy, by its number: a refusal, which no
/// other event of the tab can be taken for. The running one goes on. The refused SQL is not in
/// the history, and the refused run never starts.
#[test]
fn a_run_sent_while_one_runs_is_refused_as_busy_by_its_number() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let slow = r.run(1, SLOW);
    r.slow_started(1, slow);
    let late = r.run(1, "SELECT 'refused' AS s");
    let at = r.wait("the refusal", |e| matches!(e, Event::RunRefused { tab: 1, .. }));
    let Event::RunRefused { run, why, .. } = &r.log[at] else { unreachable!() };
    assert_eq!((*run, *why), (late, Refusal::Busy));
    assert_eq!((why.error().stage, why.error().message), (Stage::Query, "a query is still running in this tab; cancel it first".to_string()));
    let done = r.wait("the slow run's end", |e| run_done(e, 1, slow));
    let (summary, recorded) = r.summary_at(done);
    assert!(summary.error.is_none() && !summary.cancelled && recorded);
    assert!(!r.log.iter().any(|e| started(e, 1, late)), "the refused run never starts");
    let h = r.history();
    assert!(h.iter().any(|(sql, _)| sql == SLOW) && !h.iter().any(|(sql, _)| sql.contains("refused")), "{h:?}");
}

/// A run sent while the tab's result is paused gives that result up: the paused run's last
/// events (its result cut off, its statement and itself ended cancelled, recorded as run) come
/// before the new run starts. A cancel then, before the new run started, ends it as it starts,
/// with nothing recorded.
#[test]
fn a_run_sent_while_a_result_is_paused_ends_that_run_first() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let paused_run = r.run(1, MANY);
    r.wait("the pause", |e| paused(e, 1));
    let mark = r.mark();
    let next = r.run(1, "SELECT 2 AS two");
    let done = r.wait("the paused run's end", |e| run_done(e, 1, paused_run));
    let start = r.wait("the next run's start", |e| started(e, 1, next));
    assert!(done < start);
    let (summary, recorded) = r.summary_at(done);
    assert!(summary.cancelled && summary.error.is_none() && recorded, "{summary:?} recorded {recorded}");
    let last_state = r.log[mark..done].iter().rev().find_map(|e| match e.run() {
        Some((_, run, RunEvent::ResultState { state, .. })) if run == paused_run => Some(*state),
        _ => None,
    });
    assert_eq!(last_state, Some(ResultState::Truncated));
    assert!(
        r.log[mark..done].iter().any(|e| matches!(e.run(), Some((_, run, RunEvent::StatementDone { summary, .. })) if run == paused_run && summary.cancelled))
    );
    r.wait("the next run's end", |e| run_done(e, 1, next));

    // Paused again; a run sent and cancelled before it started.
    r.mark();
    let again = r.run(1, MANY);
    r.wait("the pause", |e| paused(e, 1));
    let never = r.run(1, "SELECT 'never' AS s");
    r.send(Command::Cancel { tab: 1 });
    for run in [again, never] {
        r.wait("the run's start", |e| started(e, 1, run));
        r.wait("its end", |e| run_done(e, 1, run));
    }
    let start = r.find(0, |e| started(e, 1, never)).unwrap();
    let end = r.find(start, |e| run_done(e, 1, never)).unwrap();
    assert_eq!(end, start + 1, "it ends as it starts: {:?}", r.log[start..=end].iter().map(brief).collect::<Vec<_>>());
    let (summary, recorded) = r.summary_at(end);
    assert!(summary.cancelled && !recorded);
    assert!(!r.history().iter().any(|(sql, _)| sql.contains("never")));
}

/// A cancel ends the run under way as cancelled (in the history, as it ran); nothing of it
/// comes after its end, and the tab runs the next one.
#[test]
fn a_cancelled_run_sends_nothing_after_its_end() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let run = r.run(1, SLOW);
    r.slow_started(1, run);
    r.send(Command::Cancel { tab: 1 });
    let done = r.wait("the cancelled end", |e| run_done(e, 1, run));
    let (summary, recorded) = r.summary_at(done);
    assert!(summary.cancelled && recorded, "it ran, so the history has it: {summary:?}");
    let next = r.run(1, "SELECT 2 AS two");
    r.wait("the next end", |e| run_done(e, 1, next));
    r.settle(Duration::from_millis(200));
    assert!(r.log[done + 1..].iter().all(|e| run_of(e).is_none_or(|(_, x)| x != run)), "{:?}", r.log[done + 1..].iter().map(brief).collect::<Vec<_>>());
}

/// A cancel never ends a run with an error, whenever it comes: also while SQLite still parses
/// the statement (a long `IN` list makes that take a while). One run uncancelled measures how
/// long the statement takes to prepare; then cancels are sent at ever later points of that time,
/// so that some land in the parse.
#[test]
fn a_cancel_while_the_statement_is_prepared_ends_the_run_cancelled() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let list: Vec<String> = (0..50_000).map(|i| i.to_string()).collect();
    let long = format!("SELECT x FROM (SELECT 1 AS x) WHERE x IN ({})", list.join(", "));
    let statement_of = |r: &mut Rig| {
        r.mark();
        let run = r.run(1, &long);
        r.wait("the start", |e| started(e, 1, run));
        r.wait("the statement", |e| matches!(e.run(), Some((1, x, RunEvent::StatementStarted { .. })) if x == run));
        run
    };
    let run = statement_of(&mut r);
    let started = std::time::Instant::now();
    r.wait("the columns", |e| matches!(e.run(), Some((1, x, RunEvent::Columns { .. })) if x == run));
    let prepared = started.elapsed();
    r.wait("the end", |e| run_done(e, 1, run));
    // Most of that time is SQLite's parse: ten cancels spread over it, the last a little past it.
    for step in 1..=10 {
        let delay = prepared * step / 9;
        let run = statement_of(&mut r);
        std::thread::sleep(delay);
        r.send(Command::Cancel { tab: 1 });
        let done = r.wait("the end", |e| run_done(e, 1, run));
        let (summary, _) = r.summary_at(done);
        assert!(summary.error.is_none(), "a cancel {delay:?} after the start, of {prepared:?} to prepare: {summary:?}");
    }
}

/// `Open` on a tab that exists (the app's switch to another connection) gives the tab a new
/// task under a new session number. The new task says so first; the old one stops its run (one
/// that only a stop ends), whose end still comes, and then ends with `Closed`. Every event of the old task carries the
/// old session's number, and every one of the new task the new one's, so nothing the old task
/// says can be taken for the new session's, whenever it comes. A run sent right after the
/// `Open` runs on the new session.
#[test]
fn an_open_on_a_tab_replaces_it_and_the_old_task_ends_after() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    let old = r.run(1, ENDLESS);
    r.slow_started(1, old);
    let mark = r.mark();
    r.open(1, 2, LOCAL_CONNECTION_ID);
    let new = r.run(1, "SELECT 2 AS two");
    let opened = r.wait("the new task", |e| state_of(e, 1, 2) == Some(TabState::NotConnected));
    r.wait("the new run's end", |e| run_done(e, 1, new));
    r.wait("the old run's end", |e| run_done(e, 1, old));
    let closed = r.wait("the old task's end", |e| matches!(e, Event::Tab { tab: 1, event: TabEvent::State(TabState::Closed), .. }));
    r.settle(Duration::from_millis(200));
    let old_done = r.find(mark, |e| run_done(e, 1, old)).unwrap();
    assert!(opened < old_done && old_done < closed, "{:?}", r.log[mark..].iter().map(brief).collect::<Vec<_>>());
    let (summary, _) = r.summary_at(old_done);
    assert!(summary.cancelled || summary.error.is_some(), "the old run was stopped: {summary:?}");
    assert_eq!(state_of(&r.log[closed], 1, 1), Some(TabState::Closed), "the old task ends under its own session");
    assert_eq!(r.log[mark..].iter().filter(|e| matches!(e, Event::Tab { tab: 1, event: TabEvent::State(TabState::Closed), .. })).count(), 1);
    let new_done = r.find(mark, |e| run_done(e, 1, new)).unwrap();
    let (summary, _) = r.summary_at(new_done);
    assert!(summary.error.is_none() && !summary.cancelled, "{summary:?}");
    // Each run's events come under the session it was sent to, and so does every state.
    for e in &r.log[mark..] {
        match run_of(e) {
            Some((1, run)) if run == old => assert_eq!(session_of(e), Some(1), "{}", brief(e)),
            Some((1, run)) if run == new => assert_eq!(session_of(e), Some(2), "{}", brief(e)),
            _ => {}
        }
    }
    let new_states: Vec<TabState> = r.log[mark..].iter().filter_map(|e| state_of(e, 1, 2)).collect();
    assert_eq!(new_states.first(), Some(&TabState::NotConnected), "{new_states:?}");
    assert!(!new_states.contains(&TabState::Closed), "{new_states:?}");
    // Whether the old task's last words (its run's end, and its `Idle` before that) come before
    // or after the new run's start is up to the two tasks. On this machine they come after it:
    // NotConnected, the new run's start, the new Connecting, the old run's StatementDone, the
    // old task's Idle, the old run's end, Closed, then the new session's Connected. The app's
    // `the_old_sessions_last_state_after_the_new_run_started_is_not_shown` plays that order.
}

/// `Open` on an unknown connection fails the open, an event that cannot be taken for a run's
/// refusal; the tab is gone in the engine then, so a run sent to it is refused as having no tab.
#[test]
fn an_open_on_an_unknown_connection_fails_the_open_and_its_runs_are_refused() {
    let mut r = Rig::start(100);
    r.open(1, 1, "a");
    r.open(1, 2, "nope");
    let at = r.wait("the failed open", |e| matches!(e, Event::Tab { tab: 1, event: TabEvent::OpenFailed(_), .. }));
    let Event::Tab { session, event: TabEvent::OpenFailed(error), .. } = &r.log[at] else { unreachable!() };
    assert_eq!((*session, error.stage, error.message.as_str()), (2, Stage::Driver, "no connection with id \"nope\""));
    let run = r.run(1, "SELECT 1");
    let at = r.wait("the refusal", |e| matches!(e, Event::RunRefused { tab: 1, .. }));
    assert!(matches!(r.log[at], Event::RunRefused { run: x, why: Refusal::NoTab, .. } if x == run), "{:?}", r.log[at]);
    assert_eq!(Refusal::NoTab.error().message, "no such tab");
    assert!(!r.log.iter().any(|e| matches!(e.run(), Some((_, _, RunEvent::Started)))));
}

/// An MCP run sent while the MCP tab fetches more of its paused result is refused as busy, by
/// its number, and nothing else says so; sent again once the result paused again, it gives that
/// result up and runs.
#[test]
fn an_mcp_run_on_a_tab_that_fetches_on_is_refused_as_busy() {
    let mut r = Rig::start(50_000);
    r.send(Command::OpenMcp { tab: 1, session: 1, connection: "a".into() });
    let first = r.mcp(1, MANY);
    r.wait("the pause", |e| paused(e, 1));
    let mark = r.mark();
    r.send(Command::FetchMore { tab: 1 });
    let busy = r.mcp(1, "SELECT 2 AS two");
    let at = r.wait("the refusal", |e| matches!(e, Event::RunRefused { tab: 1, .. }));
    assert!(matches!(r.log[at], Event::RunRefused { run, why: Refusal::Busy, .. } if run == busy), "{:?}", r.log[at]);
    assert!(!r.log[mark..].iter().any(|e| matches!(e, Event::Error(_)) || started(e, 1, busy)), "only the refusal says it");
    r.wait("the next pause", |e| paused(e, 1));
    let next = r.mcp(1, "SELECT 2 AS two");
    r.wait("the first run's end", |e| run_done(e, 1, first));
    let done = r.wait("its end", |e| run_done(e, 1, next));
    let (summary, _) = r.summary_at(done);
    assert!(summary.error.is_none() && !summary.cancelled, "{summary:?}");
    assert_eq!(r.run_of_column("two"), next);
}

/// The MCP client gives up on a run that waits for its tab: the engine ends it as it starts,
/// with nothing reaching the server or the history.
#[test]
fn an_mcp_run_cancelled_while_it_waited_ends_as_it_starts() {
    let mut r = Rig::start(100);
    r.send(Command::OpenMcp { tab: 1, session: 1, connection: "a".into() });
    r.mcp(1, MANY);
    r.wait("the pause", |e| paused(e, 1));
    let gone = r.mcp(1, "SELECT 'gone' AS s");
    r.send(Command::CancelMcp { tab: 1, run: gone });
    let start = r.wait("its start", |e| started(e, 1, gone));
    let end = r.wait("its end", |e| run_done(e, 1, gone));
    assert_eq!(end, start + 1, "it ends as it starts: {:?}", r.log[start..=end].iter().map(brief).collect::<Vec<_>>());
    let (summary, recorded) = r.summary_at(end);
    assert!(summary.cancelled && !recorded);
    assert!(!r.history().iter().any(|(sql, _)| sql.contains("gone")));
}

/// An earlier statement of an MCP run whose result the engine stopped at its first page, so that
/// the next one can run, ran: neither it nor the run ends cancelled (the run did, up to Q4, and
/// the tab said "Cancelled."). Its result says why it ended there.
#[test]
fn an_mcp_run_whose_first_result_stopped_at_its_page_is_not_cancelled() {
    let mut r = Rig::start(100);
    r.send(Command::OpenMcp { tab: 1, session: 1, connection: "a".into() });
    let few = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 50) SELECT x AS few FROM c";
    let run = r.mcp(1, &format!("{MANY}; {few}"));
    let done = r.wait("its end", |e| run_done(e, 1, run));
    let (summary, _) = r.summary_at(done);
    assert!(summary.error.is_none() && !summary.cancelled, "{summary:?}");
    assert!(summary.result_sets == 2 && summary.rows >= 150, "{summary:?}");
    let statements: Vec<&Summary> = r.log[..done]
        .iter()
        .filter_map(|e| match e.run() {
            Some((1, x, RunEvent::StatementDone { summary, .. })) if x == run => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(statements.len(), 2);
    assert!(statements.iter().all(|s| !s.cancelled && s.error.is_none()), "{statements:?}");
    let first = r.log[..done].iter().find_map(|e| match e.run() {
        Some((1, x, RunEvent::ResultState { set: 0, state, note })) if x == run => Some((*state, note.clone())),
        _ => None,
    });
    assert_eq!(first, Some((ResultState::Truncated, Some("stopped at the first page, for the next statement".to_string()))));
}

/// Two refreshes under way run side by side: one sent later can end first. Each `RefreshDone`
/// names its refresh, and comes after its own pin's end.
#[test]
fn a_refresh_sent_later_can_end_first() {
    let mut r = Rig::start(100);
    let pin = |name: &str, sql: &str| PinRequest { name: name.into(), connection: "a".into(), sql: sql.into(), trim_trailing_spaces: false, range: None };
    for (name, sql) in [("slow", SLOW), ("fast", "SELECT 1 AS n")] {
        r.send(Command::Pin { pin: pin(name, sql), tab: None });
        r.wait("the pin", |e| matches!(e, Event::PinDone { name: n, end: JobEnd::Done(_) } if n == name));
    }
    let mark = r.mark();
    r.send(Command::RefreshPins { refresh: 1, names: vec!["slow".into()], then: None });
    r.send(Command::RefreshPins { refresh: 2, names: vec!["fast".into()], then: None });
    let second = r.wait("the second refresh's end", |e| matches!(e, Event::RefreshDone { refresh: 2, end: JobEnd::Done(()) }));
    let first = r.wait("the first refresh's end", |e| matches!(e, Event::RefreshDone { refresh: 1, end: JobEnd::Done(()) }));
    let fast = r.find(mark, |e| matches!(e, Event::PinDone { name, .. } if name == "fast")).unwrap();
    let slow = r.find(mark, |e| matches!(e, Event::PinDone { name, .. } if name == "slow")).unwrap();
    assert!(fast < second && second < slow && slow < first, "the refresh sent second ended first: {:?}", r.log[mark..].iter().map(brief).collect::<Vec<_>>());
}
