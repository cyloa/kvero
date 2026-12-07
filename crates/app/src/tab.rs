//! A query tab: one engine session (PLAN section 6, "Sessions"), the SQL editor highlighted in
//! the tab's dialect, and the results of its last run. Engine events for the tab come in through
//! [`QueryTab::apply`]; what to run is worked out by [`QueryTab::run_text`], and what the tab is
//! doing is one answer, [`QueryTab::activity`]. How an error reads is in `errors`, and what a
//! change of the connection's profile does to the tab in `profile`; what of the text the history
//! holds is core's [`Kept`].

mod errors;
mod profile;

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use kvero_core::config::Connection;
use kvero_core::driver::{DbError, Engine, Language, MessageLevel, RunRange, Stage, Summary, TimeRange};
use kvero_core::query::{self, Kept};
use kvero_core::result::chart::{Hints, Render};
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::sql::Dialect;
use kvero_engine::{RunEvent, RunId, SessionId, SessionInfo, Split, TabEvent, TabId, TabState, TemporaryEvent, TxState};
use kvero_ui::widgets::editor::Editor;

use crate::files::{FileFormat, Seen};
use crate::fmt::duration;
use crate::highlight::highlighter;
use crate::results::chart::Before;
use crate::results::{Messages, ResultKey, ResultTabs, ResultView, StaleResult, View, result_name};
use crate::upload::Temporary;

pub use errors::{ErrorPlace, error_message, error_range, error_text, line_col, script_output};
use profile::DeferredProfile;
pub use profile::{NoRerun, ProfileMark};

/// The SQL of a run as it was sent: positions in errors point into it, and it started at
/// `offset` in the editor, whose text had `version` then (`None`: not from the editor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunText {
    pub sql: String,
    pub offset: usize,
    pub version: Option<u64>,
    /// [`Split::Single`] for the statement under the caret: the engine sends it whole instead
    /// of splitting it again (a MySQL routine in a `DELIMITER` block has `;` inside).
    pub split: Split,
}

impl RunText {
    /// SQL the application runs by itself (a COMMIT before closing): it comes from no text of
    /// the editor's, so it marks nothing there.
    pub fn internal(sql: &str) -> RunText {
        RunText { sql: sql.to_string(), offset: 0, version: None, split: Split::Batches }
    }
}

/// Whose a tab is, which decides how its session opens and what it is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    /// The user's: kept in the session, and runs with the login's rights. `proposed`: opened by
    /// an MCP client's `propose` and not looked at yet, so it is marked in the tab strip.
    User { proposed: bool },
    /// An MCP tab (PLAN-MCP section 6): its session is read-only, it runs the client's requests
    /// only, and it keeps its last results across runs.
    Mcp,
}

/// What a tab is doing, as the window shows it and decides by it: the engine's state of the
/// tab's session and the tab's own run, from its start to its end, as one answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// No session yet, or a new one not opened yet.
    NotConnected,
    /// The session connects, and no run of the tab's is under way.
    Connecting,
    /// A run of the tab's works (or connects first), since `since`.
    Running { since: Instant },
    /// A result is paused: the session waits for the user to scroll, not for the server. A
    /// pause given up (for the next run, say) shows so until its run has ended.
    Paused,
    /// Connected, and nothing runs.
    Idle,
    /// The session was lost or could not be made; the next run connects again.
    Disconnected,
}

impl Activity {
    /// A query keeps the session: it runs, or its result is paused.
    pub fn busy(self) -> bool {
        matches!(self, Activity::Running { .. } | Activity::Paused)
    }

    /// A query runs: the server works, not the user.
    pub fn running(self) -> bool {
        matches!(self, Activity::Running { .. })
    }
}

pub struct QueryTab {
    id: TabId,
    kind: TabKind,
    connection: Connection,
    pub(crate) editor: Editor,
    /// What the tab shows of its runs.
    pub(crate) output: TabOutput,
    /// The tab's engine session, as the engine last told of it.
    session: TabSession,
    /// The run whose output shows.
    run: RunState,
    /// The `.sql` file the text was opened from or saved to.
    file: Option<TabFile>,
    /// What of the editor's text the history holds, for closing an untitled tab.
    kept: Kept,
    /// The time range every run of the tab is sent with: on Azure Monitor Logs the profile's
    /// at first (`timespan`), then what the user picks ([`QueryTab::set_time_range`]); `None`
    /// on the engines that have none.
    time_range: Option<TimeRange>,
    /// Whether the tab's results open as charts, and the kind last picked for them.
    pub(crate) chart: crate::results::chart::TabChart,
    /// A run of a zoomed chart's block over its zoom (Alt+Enter), the place among the run's
    /// results of the one that was zoomed, and its chart: that result shows when it comes,
    /// as that chart ([`QueryTab::show_when_run`]).
    show_run: Option<(RunId, usize, crate::results::chart::ChartSeed)>,
}

/// What Ctrl+/ puts before a line in a tab on `engine`: its language's line comment, `//` in
/// KQL, `--` in SQL, and a blank.
fn comment_prefix(engine: Engine) -> String {
    format!("{} ", engine.language().line_comment())
}

/// The time range a tab on `c` starts with: the profile's on Azure Monitor Logs, none on the
/// engines without time ranges.
fn profile_range(c: &Connection) -> Option<TimeRange> {
    (c.engine == Engine::AzureLogs).then(|| c.timespan())
}

/// Where a result named by its key is in its tab now ([`QueryTab::find_result`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultAt {
    /// Among the tab's results, at this index for now: the index is good until the next event,
    /// as a run clears the results and an MCP tab drops its oldest.
    Live(usize),
    /// Kept dimmed while the tab's run has none of its own yet; nothing acts on it.
    Stale,
}

/// What a tab shows of its runs: the results, the messages, which of them shows, and the totals
/// of the last run that finished. A switch to another connection starts it afresh.
#[derive(Default)]
pub struct TabOutput {
    pub results: Vec<ResultView>,
    /// The result that showed when the run under way started, kept dimmed until the run has
    /// one of its own or ends without one. Never one of `results`: nothing acts on it.
    pub stale: Option<StaleResult>,
    pub messages: Messages,
    pub view: View,
    pub result_tabs: ResultTabs,
    pub summary: Option<Summary>,
    /// The charts of the results of the run before, by their statement's text, while the run
    /// under way has not given its own: a result of the same statement takes its one to compare
    /// its chart with ("Compare with the run before"). Their points only, not the results.
    before: Vec<(String, Before)>,
}

impl TabOutput {
    /// A run of a user's tab starts: the result that shows stays on screen, stale, until the run
    /// gives one of its own ([`StaleResult`]), and the others go. When none shows, one kept from
    /// a run before that has not given one yet stays; otherwise the messages show.
    fn run_started(&mut self) {
        let shown = match self.view {
            View::Result(i) if i < self.results.len() => Some(i),
            _ => None,
        };
        // The result that stays on screen keeps its chart; those that go leave theirs.
        self.before = self.results.iter_mut().enumerate().filter_map(|(i, r)| Some((r.sql.clone(), r.chart.for_next_run(Some(i) != shown)?))).collect();
        if let Some(i) = shown {
            self.stale = Some(StaleResult::new(self.results.swap_remove(i)));
        }
        self.results.clear();
        self.view = if self.stale.is_some() { View::Stale } else { View::Messages };
    }

    /// The run's first result set came, or the run ended without one: the stale result goes,
    /// and the messages show in its place.
    fn drop_stale(&mut self) {
        self.stale = None;
        if self.view == View::Stale {
            self.view = View::Messages;
        }
    }
}

/// A tab's engine session: its number, which its last `Open` gave (events of an older session,
/// one the tab's switch or a profile change replaced, are not about this one), and what the
/// engine said of it. A new session starts it afresh ([`QueryTab::session_replaced`]).
struct TabSession {
    number: SessionId,
    state: TabState,
    info: Option<SessionInfo>,
    tx: TxState,
    /// Runs sent to the session and not started yet, by their number.
    sent: HashMap<RunId, RunText>,
    /// A run in this session changed what a fresh session would not have: settings (`SET`) or
    /// temporary tables. A full export, which runs on a session of its own, says so.
    changed: bool,
    /// A change of the connection's profile that waits for the session to be free
    /// ([`QueryTab::defer_profile`]).
    deferred: Option<DeferredProfile>,
    /// The temporary tables uploads made in the session (PLAN-UPLOAD section 7). A new engine
    /// session (another connection) has none; a server session the engine replaced leaves
    /// them marked gone, for "Upload again".
    temporary: Vec<Temporary>,
}

impl TabSession {
    fn new(number: SessionId) -> TabSession {
        TabSession {
            number,
            state: TabState::NotConnected,
            info: None,
            tx: TxState::Idle,
            sent: HashMap::new(),
            changed: false,
            deferred: None,
            temporary: Vec::new(),
        }
    }

    /// The server session went: the tables it held went with it.
    fn tables_gone(&mut self) {
        for t in &mut self.temporary {
            t.gone = true;
        }
    }
}

/// The run whose output a tab shows, from its start: what placing its results needs while it
/// runs, and what is asked of it after it ended. A run that starts begins it afresh
/// ([`RunState::start`]), and a tab that switches connection has none.
#[derive(Default)]
struct RunState {
    /// Its number.
    id: Option<RunId>,
    /// Since when it is under way, from its start to its end.
    since: Option<Instant>,
    /// The session's last word on what it does for the run was a pause, and it has not fetched
    /// on since. The engine shows a pause it gave up (for the next run, at the paused timeout,
    /// for a cancel) until the run's work is over, then says the session is idle before the
    /// run's end comes: the tab shows the pause until that end too, not the run's clock.
    paused: bool,
    /// A FetchMore was sent and its page has not come yet.
    fetch_pending: bool,
    /// "Load the rest": every page of the paused result is fetched, not only near the end.
    load_all: bool,
    /// Its SQL as it was sent.
    text: Option<RunText>,
    /// The batch being executed: its range in the run's SQL.
    statement: Option<Range<usize>>,
    /// Where the run's results start in the tab's: an MCP tab keeps earlier ones.
    set_base: usize,
    /// How many results the tab had when the batch started: the batch's own come after.
    batch_first_set: usize,
    /// The time range the engine sent the run with, the relative one made absolute at its
    /// start (Azure Monitor Logs); each of its results keeps it.
    range: Option<RunRange>,
    /// The chart hints of the statements the run's results can come from, by their places in
    /// the run's text ([`RunHints`]): read in one pass at the first result ([`RunState::hint`]),
    /// dropped at the run's end.
    hints: Option<RunHints>,
}

impl RunState {
    /// Run `id` started, sent with `text`; its results come after the first `set_base` of the
    /// tab's. Nothing of the run before it is left.
    fn start(id: RunId, text: Option<RunText>, set_base: usize, now: Instant) -> RunState {
        RunState { id: Some(id), since: Some(now), text, set_base, batch_first_set: set_base, ..RunState::default() }
    }

    /// The session says it is in `state` while the run is under way.
    fn session_is(&mut self, state: TabState) {
        match state {
            TabState::Paused => self.paused = true,
            TabState::Connecting | TabState::Running => self.paused = false,
            TabState::NotConnected | TabState::Idle | TabState::Disconnected | TabState::Closed => {}
        }
    }

    /// The run ended: no page of it comes any more.
    fn ended(&mut self) {
        self.since = None;
        self.paused = false;
        self.fetch_pending = false;
        self.hints = None;
    }

    /// The chart hint of the statement at `range` of the run's text. A SQL statement asks for
    /// its chart in a comment, as KQL's `render` does: in its text, or on the comment lines
    /// right after it; those right after the statement before are that one's. At the first
    /// result the hints of every statement the run can give a result for are read in one pass
    /// ([`read_hints`]), and only they are kept; a range the run did not foresee is read on its
    /// own. None for KQL, whose `render` the service reads.
    fn hint(&mut self, engine: Engine, editor: &Editor, range: Range<usize>) -> Option<Arc<Render>> {
        engine.sql_dialect()?;
        let c = self.text.as_ref()?;
        let kept = self.hints.get_or_insert_with(|| read_hints(engine, c, editor, foreseen(engine, c)));
        match kept.get(&(range.start, range.end)) {
            Some(hint) => hint.clone(),
            None => read_hints(engine, c, editor, [range.clone()]).remove(&(range.start, range.end)).flatten(),
        }
    }
}

/// The chart hints of a run's statements, by where each is in the run's text (start, end).
type RunHints = HashMap<(usize, usize), Option<Arc<Render>>>;

/// Where in run text `c` the statements stand that the run's results can come from, as the
/// engine runs it: each batch it sends (the statement Ctrl+Enter ran, or what "run all" or a
/// selection splits into), and each statement of a T-SQL batch that holds several plain reads,
/// which a result takes once the batch is done ([`QueryTab::narrow_batch_results`]). Elsewhere
/// a batch is one statement.
fn foreseen(engine: Engine, c: &RunText) -> Vec<Range<usize>> {
    let batches = match &c.split {
        Split::Single { batches } => batches.clone(),
        Split::Batches => query::batches(engine, &c.sql),
    };
    let several = engine.sql_dialect() == Some(Dialect::Mssql);
    let mut ranges = Vec::new();
    for b in batches {
        let text = c.sql.get(b.sql.clone()).filter(|_| several && b.command.is_none());
        if let Some(parts) = text.and_then(|t| query::statements_if_all_read(engine, t)).filter(|p| p.len() > 1) {
            ranges.extend(parts.into_iter().map(|p| b.sql.start + p.start..b.sql.start + p.end));
        }
        ranges.push(b.sql);
    }
    ranges
}

/// The chart hints of the statements at `ranges` of run text `c`, read where "Write the chart
/// into the query" writes them for its results: for the statement Ctrl+Enter ran, in the
/// editor's text around it while that is still the text the run was sent from (the comment
/// lines after the statement, which the run's text leaves out, are the statement's); else in
/// the run's own text, which "run all" and a selection send whole. The text is cut once for all
/// of them ([`Hints`]), and the cut, many times the text's size, is dropped on return.
fn read_hints(engine: Engine, c: &RunText, editor: &Editor, ranges: impl IntoIterator<Item = Range<usize>>) -> RunHints {
    let around = matches!(c.split, Split::Single { .. }) && c.version == Some(editor.field().version());
    let editor = around.then(|| editor.text()).filter(|t| t.get(c.offset..c.offset + c.sql.len()) == Some(c.sql.as_str()));
    let (text, offset) = match &editor {
        Some(t) => (t.as_str(), c.offset),
        None => (c.sql.as_str(), 0),
    };
    let Some(hints) = Hints::new(engine, text) else { return RunHints::new() };
    ranges.into_iter().map(|r| ((r.start, r.end), hints.read(offset + r.start..offset + r.end).map(Arc::new))).collect()
}

/// The `.sql` file a tab's text was opened from or saved to, as the tab last read or wrote it.
/// It is set whole each time ([`QueryTab::set_file`], [`QueryTab::set_file_modified`]).
struct TabFile {
    path: PathBuf,
    /// How the file holds its text (a byte order mark, CRLF): saving writes it so again.
    format: FileFormat,
    /// The version of the file the tab last read or wrote, to tell whether someone else changed
    /// it since.
    seen: Seen,
    /// The editor's text version when the file was last read or written; `None` when the text
    /// has not been in the file since (a restored session with unsaved changes).
    saved_version: Option<u64>,
}

/// The results an MCP tab keeps: the last ten.
const MCP_RESULTS: usize = 10;

impl QueryTab {
    pub fn new(id: TabId, kind: TabKind, connection: Connection) -> QueryTab {
        let mut editor = Editor::new();
        editor.set_highlighter(Some(highlighter(connection.engine)));
        editor.set_comment_prefix(&comment_prefix(connection.engine));
        QueryTab {
            id,
            kind,
            time_range: profile_range(&connection),
            connection,
            editor,
            output: TabOutput::default(),
            session: TabSession::new(0),
            run: RunState::default(),
            file: None,
            kept: Kept::default(),
            chart: Default::default(),
            show_run: None,
        }
    }

    /// The time range the tab's runs are sent with; `None` where the engine has none.
    pub fn time_range(&self) -> Option<TimeRange> {
        self.time_range
    }

    /// The user picked `range` for the tab's runs from now on (the time range picker). On an
    /// engine without time ranges it does nothing.
    pub fn set_time_range(&mut self, range: TimeRange) {
        if self.time_range.is_some() {
            self.time_range = Some(range);
        }
    }

    /// The absolute time range of the run under way, once the engine has said it.
    pub fn run_range(&self) -> Option<RunRange> {
        self.run.range.filter(|_| self.run.since.is_some())
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    /// Whose the tab is.
    pub fn kind(&self) -> TabKind {
        self.kind
    }

    /// Whether this is an MCP tab ([`TabKind::Mcp`]).
    pub fn is_mcp(&self) -> bool {
        self.kind == TabKind::Mcp
    }

    /// Whether an MCP client proposed this tab and the user has not looked at it yet.
    pub fn is_proposed(&self) -> bool {
        self.kind == TabKind::User { proposed: true }
    }

    /// The user looked at the tab: a proposed one is no longer marked.
    pub fn seen(&mut self) {
        if let TabKind::User { proposed } = &mut self.kind {
            *proposed = false;
        }
    }

    /// The connection the tab works on, as its profile is now (but where a change of the profile
    /// waits for the session, [`QueryTab::defer_profile`]).
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    /// The results of the tab's runs, in the order they came.
    pub fn results(&self) -> &[ResultView] {
        &self.output.results
    }

    pub fn messages(&self) -> &Messages {
        &self.output.messages
    }

    /// Which of the results, or the messages, shows.
    pub fn view(&self) -> View {
        self.output.view
    }

    /// Whether the tab's results open as charts, and the kind last picked for them.
    pub fn chart(&self) -> crate::results::chart::TabChart {
        self.chart.clone()
    }

    /// The user shows result `set` as `pane` (F4, the result strip's switch, Esc on the chart):
    /// it shows so, if it does not already, and the tab's results to come open the same way
    /// ([`QueryTab::chart_chosen`]). Whether its chart began to show.
    pub fn show_chart(&mut self, set: usize, pane: crate::layout::ChartPane) -> bool {
        let Some(r) = self.output.results.get_mut(set) else { return false };
        let was = r.chart.shown();
        if r.chart.pane() != pane {
            r.chart.show_pane(pane);
        }
        self.chart_chosen(set);
        !was && pane != crate::layout::ChartPane::None
    }

    /// The user chose how result `set` shows, by its switches ([`QueryTab::show_chart`]) or by
    /// picking for its chart, which shows it: the tab's results to come open as it shows now,
    /// as charts or as grids, and where the chart shows, over their grids or in their place.
    /// The one place that keeps the tab's [`crate::results::chart::TabChart::on`] and `split` in
    /// step with what shows.
    pub fn chart_chosen(&mut self, set: usize) {
        use crate::layout::ChartPane;
        let Some(pane) = self.output.results.get(set).map(|r| r.chart.pane()) else { return };
        self.chart.on = pane != ChartPane::None;
        if pane != ChartPane::None {
            self.chart.split = pane == ChartPane::Split;
        }
    }

    /// The result of the run before, kept dimmed while the run under way has none yet. It can
    /// only be drawn: whenever it is there, the tab has no results of its own.
    pub fn stale(&self) -> Option<&StaleResult> {
        self.output.stale.as_ref()
    }

    /// Whether the results can take the keyboard: the tab has a result to move through, or a
    /// message to select and copy, or a run is under way whose results come there. The one rule
    /// for it, which F6, a tab switch and the end of a run all go by. Counting the run keeps
    /// the focus on the results a run was started from while they are empty, so keys typed
    /// then do not land in the editor.
    pub fn results_focusable(&self) -> bool {
        !self.output.results.is_empty() || !self.output.messages.lines.is_empty() || self.activity().running()
    }

    pub fn result_tabs(&self) -> &ResultTabs {
        &self.output.result_tabs
    }

    /// The totals of the last run that finished.
    pub fn summary(&self) -> Option<&Summary> {
        self.output.summary.as_ref()
    }

    /// What the tab is doing.
    pub fn activity(&self) -> Activity {
        match (self.run.since, self.session.state) {
            // The engine's word: a paused result keeps the session until something else runs.
            (_, TabState::Paused) => Activity::Paused,
            // A pause given up: the session is idle (or lost) before the run's end comes, and
            // nothing works for the run any more.
            (Some(_), _) if self.run.paused => Activity::Paused,
            (Some(since), _) => Activity::Running { since },
            (None, TabState::NotConnected) => Activity::NotConnected,
            (None, TabState::Connecting) => Activity::Connecting,
            (None, TabState::Idle | TabState::Running) => Activity::Idle,
            (None, TabState::Disconnected | TabState::Closed) => Activity::Disconnected,
        }
    }

    /// The session's state as the engine last said it: whether it is connected, whatever runs.
    pub fn session_state(&self) -> TabState {
        self.session.state
    }

    /// The session's transaction.
    pub fn tx(&self) -> TxState {
        self.session.tx
    }

    /// What the session connected to, once it did.
    pub fn info(&self) -> Option<&SessionInfo> {
        self.session.info.as_ref()
    }

    /// A run in this session changed what a fresh session would not have ([`TabSession`]).
    pub fn session_changed(&self) -> bool {
        self.session.changed
    }

    /// The temporary tables uploads made in the session, the last made last.
    pub fn temporary(&self) -> &[Temporary] {
        &self.session.temporary
    }

    /// An upload made `t` in the session: in place of one of its name (a table gone, uploaded
    /// again).
    pub fn add_temporary(&mut self, t: Temporary) {
        self.session.temporary.retain(|o| !o.name.eq_ignore_ascii_case(&t.name));
        self.session.temporary.push(t);
        self.session.changed = true;
    }

    /// Takes away the table named `name` (a gone one the user no longer wants listed).
    pub fn forget_temporary(&mut self, name: &str) {
        self.session.temporary.retain(|t| t.name != name);
    }

    /// Whether the session may not be given up for another as the profile changes: a run of the
    /// tab's is under way, one was sent and has not started, or a transaction is open.
    pub fn holds_session(&self) -> bool {
        self.run.since.is_some() || !self.session.sent.is_empty() || self.session.tx != TxState::Idle
    }

    /// The number of the run that shows, from its start.
    pub fn run_id(&self) -> Option<RunId> {
        self.run.id
    }

    /// A page of the paused result was asked for and has not come yet.
    pub fn fetch_pending(&self) -> bool {
        self.run.fetch_pending
    }

    /// "Load the rest" was chosen: every page of the paused result is fetched.
    pub fn loading_rest(&self) -> bool {
        self.run.load_all
    }

    /// "Load the rest": every page of the paused result is fetched from now on.
    pub fn load_rest(&mut self) {
        self.run.load_all = true;
    }

    /// Whether to fetch the next page of the paused result now: the grid came near its end, or
    /// the rest is to load. It is then taken as asked for, until the page comes.
    pub fn take_fetch(&mut self) -> bool {
        if self.session.state != TabState::Paused || self.run.fetch_pending {
            return false;
        }
        let loading_all = self.run.load_all && self.output.results.iter().any(|r| r.set.state() == ResultState::Paused);
        if loading_all || self.current_result().is_some_and(|r| r.wants_more()) {
            self.run.fetch_pending = true;
            return true;
        }
        false
    }

    /// Whether closing the tab could lose text: it differs from its file, or it has no file and
    /// holds more than white space. Whether the history holds an untitled tab's text only the
    /// history file can say ([`QueryTab::history_holds_text`]): what the tab ran may have been
    /// pruned from it since, the text may have changed, or a run may have been only a part of
    /// it.
    pub fn would_lose_text(&self) -> bool {
        self.modified() || (self.file.is_none() && !self.editor.text().trim().is_empty())
    }

    /// What an untitled tab knows of its text from its own runs: the hashes the history file
    /// holds them by when they cover all of the text as it is now, else `None`. Only a hint: the
    /// file may have pruned them since.
    pub fn held_by_own_runs(&self) -> Option<Vec<u64>> {
        let held = self.file.is_none() && self.kept.holds(self.engine(), &self.editor.text(), self.editor.field().version());
        held.then(|| self.kept.runs())
    }

    /// The hashes the history file is asked about when an untitled tab closes
    /// ([`QueryTab::history_holds_text`]): of the editor's texts, and of the tab's own runs.
    pub fn wanted_hashes(&self) -> Vec<u64> {
        self.kept.wanted(&self.editor.text())
    }

    /// Whether an untitled tab's text is all in the history as it is now, counting `found`,
    /// the hashes of [`QueryTab::wanted_hashes`] the history file holds texts by, and
    /// `recorded`, the SQL of entries the file holds without such hashes. Of the tab's own runs
    /// only those count that the file still holds by `found`. The tab knows nothing of runs
    /// before the app was started again, or of text that came from the history itself.
    pub fn history_holds_text<'a>(&self, found: impl IntoIterator<Item = u64>, recorded: impl IntoIterator<Item = &'a str>) -> bool {
        if self.file.is_some() {
            return false;
        }
        let mut kept = self.kept.with_found(found);
        for sql in recorded {
            kept.add_text(self.engine(), sql);
        }
        kept.holds(self.engine(), &self.editor.text(), self.editor.field().version())
    }

    /// The text has changed since it was read from or written to its file.
    pub fn modified(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.saved_version != Some(self.editor.field().version()))
    }

    /// The `.sql` file the text was opened from or saved to.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    /// How the tab's file holds its text, which a save writes again (also to another file).
    pub fn file_format(&self) -> Option<&FileFormat> {
        self.file.as_ref().map(|f| &f.format)
    }

    /// The version of the tab's file the tab last read or wrote.
    pub fn file_seen(&self) -> Option<Seen> {
        self.file.as_ref().map(|f| f.seen)
    }

    /// The text is now what `file` holds, in `format`: the tab just read or wrote `seen`.
    pub fn set_file(&mut self, file: &Path, format: FileFormat, seen: Seen) {
        let version = self.editor.field().version();
        self.file = Some(TabFile { path: file.to_path_buf(), format, seen, saved_version: Some(version) });
    }

    /// The tab remembers `file`, which holds its text in `format`, but its text differs from it
    /// (restored unsaved changes); `seen` is the file as the tab last knew it.
    pub fn set_file_modified(&mut self, file: PathBuf, seen: Seen, format: FileFormat) {
        self.file = Some(TabFile { path: file, format, seen, saved_version: None });
    }

    /// Whether the tab's file changed on disk since the tab read or wrote it (or is gone): its
    /// stamp, or else its bytes ([`Seen::changed`]).
    pub fn file_changed_on_disk(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.seen.changed(&f.path))
    }

    /// The tab as a question names it: the connection, after the file's name when there is one.
    pub fn title(&self) -> String {
        if self.is_mcp() {
            return format!("MCP · {}", self.connection.name);
        }
        match self.file().and_then(Path::file_name) {
            Some(name) => format!("{} · {}", name.to_string_lossy(), self.connection.name),
            None => self.connection.name.clone(),
        }
    }

    /// The connection's engine, which also says the language (and SQL dialect) the editor's
    /// text is read as.
    pub fn engine(&self) -> Engine {
        self.connection.engine
    }

    /// The tab now works on `c` (the switcher, or the profile was edited); the editor follows
    /// its dialect, and its language's line comment.
    pub fn set_connection(&mut self, c: Connection) {
        let relex = c.engine != self.engine();
        if c.id != self.connection.id {
            // A change of the old connection's profile waiting for the old session goes with
            // it: it is not this connection's.
            self.session_replaced();
        }
        // Another connection, or one of another engine, starts from its profile's range; an
        // edit of the same profile keeps what the user picked.
        if c.id != self.connection.id || relex {
            self.time_range = profile_range(&c);
        }
        self.connection = c;
        if relex {
            self.editor.set_highlighter(Some(highlighter(self.engine())));
            self.editor.set_comment_prefix(&comment_prefix(self.engine()));
        }
    }

    /// The user chose another connection for the tab (`c`): its session is replaced, and what
    /// the old one showed goes with it. The caller sends the `Open` with [`QueryTab::session`].
    pub fn switch_to(&mut self, c: Connection) {
        self.set_connection(c);
        self.output = TabOutput::default();
        self.run = RunState::default();
    }

    /// The tab gets a new engine session (another connection, or the profile now connects
    /// elsewhere), under a new number: the caller sends the `Open` with [`QueryTab::session`].
    /// Runs sent to the old one and not started never start, and what the old one still says
    /// carries its own number, so it is not taken for the new one's. A change of the profile
    /// that waited for the old one is over: the new one connects as the connection is now.
    pub fn session_replaced(&mut self) {
        self.session = TabSession::new(self.session.number + 1);
    }

    /// The number of the tab's engine session: the `Open` that made it carried it, and so do
    /// the session's events.
    pub fn session(&self) -> SessionId {
        self.session.number
    }

    /// The engine refused run `run`: it never starts, so its text goes. Whether the tab was
    /// waiting for it (it was sent to the session the tab has now).
    pub fn refused(&mut self, run: RunId) -> bool {
        self.session.sent.remove(&run).is_some()
    }

    /// What Ctrl+Enter runs (the selection, else the statement under the cursor) or, with
    /// `all`, the whole text; `None` when there is nothing. In KQL the statement under the
    /// cursor is its block, sent whole, and Run all and a selection send each block in turn
    /// ([`query::run_at`], [`query::batches`]).
    pub fn run_text(&self, all: bool) -> Option<RunText> {
        let field = self.editor.field();
        let text = field.text();
        let version = field.version();
        let (sql, offset, split) = if all {
            (text, 0, Split::Batches)
        } else if let Some((a, b)) = field.selection() {
            let (a, b) = (field.offset_of(a), field.offset_of(b));
            (text[a..b].to_string(), a, Split::Batches)
        } else {
            let cursor = field.offset_of(field.cursor());
            let found = query::run_at(self.engine(), &text, cursor);
            // The mysql client's commands in it, found with the whole text in view, and what
            // they do before it (`\u db`); or the command line under the caret. The run's text
            // spans all of them, so the history keeps the `\u db` with the statement and a run
            // of the entry again does what this one does.
            let start = found.iter().map(|b| b.sql.start).min()?;
            let end = found.iter().map(|b| b.sql.end).max()?;
            let batches = found.iter().map(|b| b.from(start)).collect();
            (text[start..end].to_string(), start, Split::Single { batches })
        };
        (!sql.trim().is_empty()).then_some(RunText { sql, offset, version: Some(version), split })
    }

    /// Run `run` was sent with `text` (or a refresh that worked runs this tab's query as it).
    pub fn sent(&mut self, run: RunId, text: RunText) {
        if query::changes_session(self.engine(), &text.sql) {
            self.session.changed = true;
        }
        self.session.sent.insert(run, text);
    }

    /// Whether a query keeps the session busy: running, or a paused result.
    pub fn busy(&self) -> bool {
        self.activity().busy()
    }

    /// The result that shows, to act on. A stale one ([`QueryTab::stale`]) is not.
    pub fn current_result(&self) -> Option<&ResultView> {
        match self.output.view {
            View::Result(i) => self.output.results.get(i),
            View::Stale | View::Messages => None,
        }
    }

    /// Where the result named `key` is now, live or stale; none once it is gone (a run since
    /// replaced it). The one way to find again a result something was opened for.
    pub fn find_result(&self, key: ResultKey) -> Option<ResultAt> {
        if let Some(i) = self.output.results.iter().position(|r| r.key() == key) {
            return Some(ResultAt::Live(i));
        }
        self.output.stale.as_ref().filter(|s| s.key() == key).map(|_| ResultAt::Stale)
    }

    /// The key of the result that shows, live or stale ([`ResultKey`]); none
    /// while the messages show.
    pub fn shown_result_key(&self) -> Option<ResultKey> {
        match self.output.view {
            View::Result(_) => self.current_result().map(ResultView::key),
            View::Stale => self.output.stale.as_ref().map(StaleResult::key),
            View::Messages => None,
        }
    }

    /// The result an action on the tab is about (pin, export, upload, the status bar): the one
    /// that shows, else the last, as when the messages show.
    pub fn shown_or_last_result(&self) -> Option<&ResultView> {
        self.current_result().or(self.output.results.last())
    }

    pub fn current_result_mut(&mut self) -> Option<&mut ResultView> {
        match self.output.view {
            View::Result(i) => self.output.results.get_mut(i),
            View::Stale | View::Messages => None,
        }
    }

    /// The SQL of the current run.
    pub fn run_sql(&self) -> Option<&str> {
        self.run.text.as_ref().map(|r| r.sql.as_str())
    }

    /// Run `run` runs a zoomed chart's block again over the zoom (Alt+Enter): its result
    /// `nth` is the one that was zoomed, and shows when it comes, as the chart `seed` came from.
    pub fn show_when_run(&mut self, run: RunId, nth: usize, seed: crate::results::chart::ChartSeed) {
        self.show_run = Some((run, nth, seed));
    }

    /// An engine event of this tab's session. Whether anything shows differently.
    pub fn apply(&mut self, ev: &TabEvent, now: Instant) -> bool {
        match ev {
            TabEvent::State(state) => {
                self.session.state = *state;
                if self.run.since.is_some() {
                    self.run.session_is(*state);
                }
                if *state == TabState::Disconnected {
                    self.session.tx = TxState::Idle;
                    // The next run opens a fresh session: what this one was given is gone.
                    self.session.changed = false;
                    self.session.tables_gone();
                }
            }
            TabEvent::SessionReplaced => self.session.tables_gone(),
            // Tables the user's own DROP or DISCARD took away go from the list; one dropped
            // from the list goes too. An error changes nothing here: the caller says it.
            TabEvent::Temporary(TemporaryEvent::Still { asked, there: Ok(there) }) => {
                let before = self.session.temporary.len();
                self.session.temporary.retain(|t| t.gone || !asked.contains(&t.name) || there.iter().any(|n| n.eq_ignore_ascii_case(&t.name)));
                return self.session.temporary.len() != before;
            }
            TabEvent::Temporary(TemporaryEvent::Dropped { name, result: Ok(()) }) => self.forget_temporary(name),
            // The session that held them is gone, and they with it.
            TabEvent::Temporary(TemporaryEvent::Still { asked, there: Err(e) }) if e.stage == Stage::Disconnected => {
                let mut changed = false;
                for t in self.session.temporary.iter_mut().filter(|t| !t.gone && asked.contains(&t.name)) {
                    t.gone = true;
                    changed = true;
                }
                return changed;
            }
            TabEvent::Temporary(_) => return false,
            TabEvent::Connected(info) => self.session.info = Some(info.clone()),
            TabEvent::Transaction(state) => self.session.tx = *state,
            TabEvent::OpenFailed(e) => self.command_failed(e),
            TabEvent::Run { run, event } => return self.apply_run(*run, event, now),
            // Also of an earlier run whose result an MCP tab still shows.
            TabEvent::FromSchema { run, set, columns } => {
                let Some(r) = self.output.results.iter_mut().find(|r| r.origin == Some((*run, *set))) else { return false };
                return r.use_from_schema(columns);
            }
        }
        true
    }

    /// An event of run `run` of this tab's session. Whether anything shows differently.
    fn apply_run(&mut self, run: RunId, ev: &RunEvent, now: Instant) -> bool {
        let engine = self.engine();
        let out = &mut self.output;
        match ev {
            RunEvent::Started => {
                let text = self.session.sent.remove(&run);
                self.show_run = self.show_run.take().filter(|s| s.0 == run);
                if self.kind == TabKind::Mcp {
                    // The user may still be reading what the client got the shape of: the
                    // results stay as they are, live, and none of them is stale.
                    let over = out.results.len().saturating_sub(MCP_RESULTS - 1);
                    out.results.drain(..over);
                    out.view = View::Messages;
                } else {
                    out.run_started();
                }
                self.run = RunState::start(run, text, out.results.len(), now);
                out.messages.clear();
                self.editor.clear_error();
            }
            // An MCP tab's earlier result, stopped by the run after it, says so.
            RunEvent::ResultState { set, state, note } if self.kind == TabKind::Mcp && self.run.id != Some(run) => {
                let Some(r) = out.results.iter_mut().find(|r| r.origin == Some((run, *set))) else { return false };
                r.set.set_state(*state);
                if note.is_some() {
                    r.note = note.clone();
                }
            }
            // Otherwise only the run that shows changes the tab.
            _ if self.run.id != Some(run) => return false,
            RunEvent::StatementStarted { range, .. } => {
                self.run.statement = Some(range.clone());
                self.run.batch_first_set = out.results.len();
            }
            RunEvent::Range(range) => self.run.range = Some(*range),
            RunEvent::Render { set, render } => {
                let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) else { return false };
                r.set.set_render(Some(render.clone()));
            }
            RunEvent::Statistics { sets, stats } => {
                for set in sets.clone() {
                    if let Some(r) = out.results.get_mut(self.run.set_base + set as usize) {
                        r.stats = Some(stats.clone());
                    }
                }
            }
            RunEvent::Columns { set, columns } => {
                let new = self.run.set_base + *set as usize == out.results.len();
                let statement = self.run.statement.clone().or_else(|| self.run.text.as_ref().map(|c| 0..c.sql.len()));
                let render = statement.filter(|_| new).and_then(|r| self.run.hint(engine, &self.editor, r));
                let run = &self.run;
                let sql = match (&run.text, &run.statement) {
                    (Some(c), Some(r)) => c.sql.get(r.clone()).unwrap_or(&c.sql).trim().to_string(),
                    (Some(c), None) => c.sql.trim().to_string(),
                    _ => String::new(),
                };
                if new {
                    let name = result_name(engine, &sql, out.results.len(), &out.results);
                    let source = run.text.as_ref().and_then(|c| {
                        // The statement's lines in the editor, without the blank ones around it.
                        let version = c.version?;
                        let r = run.statement.clone().unwrap_or(0..c.sql.len());
                        let text = c.sql.get(r.clone()).unwrap_or("");
                        let start = r.start + (text.len() - text.trim_start().len());
                        let end = (r.start + text.trim_end().len()).max(start);
                        Some((c.offset + start..c.offset + end, version))
                    });
                    // Run again, the batch gives its first result set: a later one is not what a
                    // re-run would give (unless StatementDone can tell which statement made it).
                    let rerun = (out.results.len() == run.batch_first_set).then(|| sql.clone());
                    let mut rs = ResultSet::new(columns.to_vec());
                    rs.set_render(render);
                    let mut view = ResultView::new(rs, sql);
                    if let Some(i) = out.before.iter().position(|(s, _)| *s == view.sql) {
                        view.chart.set_before(out.before.remove(i).1);
                    }
                    view.origin = run.id.map(|r| (r, *set));
                    view.range = run.range;
                    view.name = name;
                    view.source = source;
                    view.rerun = rerun;
                    // The session still works where the profile pointed before it changed.
                    if self.session.deferred.is_some() {
                        view.profile = ProfileMark::Waiting;
                    }
                    out.results.push(view);
                    // The run has a result of its own: the one from the run before goes.
                    out.drop_stale();
                }
                if out.results.len() == run.set_base + 1 {
                    out.view = View::Result(run.set_base);
                }
                // The result a zoomed chart's block was run again for shows, as that chart.
                if let Some((id, nth, seed)) = self.show_run.clone()
                    && run.id == Some(id)
                    && out.results.len() == run.set_base + nth + 1
                    && let Some(r) = out.results.last_mut()
                {
                    r.chart.show_as(seed);
                    out.view = View::Result(run.set_base + nth);
                    self.show_run = None;
                }
            }
            RunEvent::Rows { set, chunk } => {
                if let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) {
                    r.set.push_shared(chunk.clone());
                }
            }
            RunEvent::ResultState { set, state, note } => {
                if let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) {
                    r.set.set_state(*state);
                    if note.is_some() {
                        r.note = note.clone();
                    }
                }
                if *state != ResultState::Loading {
                    self.run.fetch_pending = false;
                }
            }
            RunEvent::Message(message) => out.messages.push(message.level, message.text.clone()),
            RunEvent::StatementDone { summary, .. } => self.narrow_batch_results(summary.result_sets),
            RunEvent::Done { summary, recorded } => {
                // Ended without a result set (an error, a cancel, a statement with no rows):
                // the result from the run before goes, and the messages say how it ended.
                out.drop_stale();
                out.before.clear();
                self.run.ended();
                if *recorded && let Some(c) = &self.run.text {
                    // Where the run was sent from in the text as it is now, if it is still the
                    // text it was sent from.
                    let version = self.editor.field().version();
                    self.kept.add(engine, &c.sql, (c.version == Some(version)).then_some((c.offset, version)));
                }
                let sql = self.run.text.as_ref().map_or("", |c| c.sql.as_str()).to_string();
                if let Some(e) = &summary.error {
                    out.messages.push_line(error_message(e, &sql, engine));
                    out.messages.extend(script_output(e));
                    out.view = View::Messages;
                    self.mark_error(e);
                } else if summary.cancelled {
                    out.messages.push(MessageLevel::Warning, "Cancelled.");
                } else {
                    let mut s = format!("Finished in {}", duration(summary.elapsed));
                    if summary.result_sets > 0 {
                        s.push_str(&format!(", {} result set{}", summary.result_sets, if summary.result_sets == 1 { "" } else { "s" }));
                    }
                    s.push('.');
                    out.messages.push(MessageLevel::Info, s);
                }
                self.output.summary = Some(summary.clone());
            }
            // The client's answer is built from these; the grid shows the plan's rows.
            RunEvent::Explained(_) | RunEvent::McpRefused(_) => return false,
        }
        true
    }

    /// An SQL Server batch holds several statements, and its result sets came from them. When
    /// every statement is a plain read and there are as many result sets as statements, each
    /// statement made one, so each result takes its own statement's SQL (what a pin or a full
    /// export runs again), name and place in the editor, and the chart hint written for it there
    /// ("Write the chart into the query" writes it for that statement). Otherwise the results
    /// keep the batch, which a re-run repeats whole, and its hint; only the batch's first result
    /// set is what a re-run gives. The statements are the script's, which in T-SQL need no `;`
    /// between them; elsewhere a batch is one statement, so its results always keep it.
    fn narrow_batch_results(&mut self, sets: u32) {
        let first = self.run.batch_first_set;
        let results = &mut self.output.results;
        let made = results.len().saturating_sub(first);
        if made < 2 || made != sets as usize {
            return;
        }
        let (Some(cur), Some(range)) = (&self.run.text, &self.run.statement) else { return };
        let Some(batch) = cur.sql.get(range.clone()).map(str::to_string) else { return };
        let (offset, version, start) = (cur.offset, cur.version, range.start);
        let dialect = self.connection.engine;
        // A KQL block's results keep the block: its statements need the `let`s before them.
        let Some(parts) = query::statements_if_all_read(dialect, &batch) else { return };
        if parts.len() != made {
            return;
        }
        for (k, p) in parts.into_iter().enumerate() {
            let sql = batch[p.clone()].to_string();
            let i = first + k;
            results[i].name = result_name(dialect, &sql, i, &results[..i]);
            results[i].source = version.map(|v| (offset + start + p.start..offset + start + p.end, v));
            results[i].rerun = Some(sql.clone());
            results[i].sql = sql;
            let render = self.run.hint(dialect, &self.editor, start + p.start..start + p.end);
            results[i].set_render(render);
        }
    }

    /// Marks the error in the editor, unless the text changed since the run was sent. An error
    /// of SQL without a place marks the statement it came from; one of KQL marks nothing, since
    /// the server names no place for what it could not resolve (PLAN-APPINSIGHTS section 3)
    /// and Messages says what it was.
    fn mark_error(&mut self, e: &DbError) {
        let Some(cur) = &self.run.text else { return };
        if Some(self.editor.field().version()) != cur.version {
            return;
        }
        if e.position.is_none() && self.engine().language() == Language::Kql {
            return;
        }
        if let Some(r) = error_range(&cur.sql, e.position, self.run.statement.clone()) {
            let (a, b) = (cur.offset + r.start, cur.offset + r.end);
            self.editor.set_error(a..b, &e.message);
        }
    }

    /// Marks in the editor the statement the result that shows came from, while the text is
    /// still the one the run was sent from.
    pub fn sync_source_mark(&mut self) {
        let version = self.editor.field().version();
        let mark = self.current_result().and_then(|r| r.source.clone()).filter(|(_, v)| *v == version).map(|(r, _)| r);
        self.editor.set_source_mark(mark);
    }

    /// A command for the tab failed (the session could not open, a run was refused).
    pub fn command_failed(&mut self, e: &DbError) {
        self.output.messages.push_line(error_message(e, "", self.engine()));
        self.output.messages.extend(script_output(e));
        if self.output.results.is_empty() {
            self.output.view = View::Messages;
        }
    }
}

#[cfg(test)]
mod tests;
