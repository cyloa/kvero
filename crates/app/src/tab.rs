//! A query tab: one engine session (PLAN section 6, "Sessions"), the SQL editor highlighted in
//! the tab's dialect, and the results of its last run. Engine events for the tab come in through
//! [`QueryTab::apply`] (in `events`); what to run is worked out by [`QueryTab::run_text`], and
//! what the tab is doing is one answer, [`QueryTab::activity`]. Which of its output shows is the
//! tab's alone to change ([`QueryTab::show`]). How an error reads is in `errors`, what a change
//! of the connection's profile does to the tab in `profile`, and where its text is kept besides
//! the editor (its file, and what of it the history holds: core's [`Kept`]) in `file`. A chart's
//! comparison with the day or the week before runs on the tab's session as a run of its own, in
//! `compare`.

mod compare;
mod errors;
mod events;
mod file;
mod profile;
mod unresolved;

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use kvero_core::config::{Connection, SshProfile};
use kvero_core::driver::{Engine, RangeAsk, RunRange, Summary, TimeRange};
use kvero_core::kql::InQuery;
use kvero_core::query::{self, Kept};
use kvero_core::query_store::{self, InText};
use kvero_core::result::ResultState;
use kvero_engine::{LOCAL_CONNECTION_ID, RunId, SessionId, SessionInfo, Split, TabId, TabState, TxState};
use kvero_ui::widgets::editor::Editor;

use crate::highlight::highlighter;
use crate::results::chart::Before;
use crate::results::{Messages, ResultKey, ResultTabs, ResultView, StaleResult, View, stale_note};
use crate::store_page::StorePage;
use crate::upload::Temporary;

pub use compare::CompareEnd;
use compare::CompareRun;
pub use errors::{ErrorPlace, advice, error_message, error_range, error_text, line_col, script_output};
use events::RunHints;
use file::TabFile;
use profile::DeferredProfile;
pub use profile::{NoRerun, ProfileMark};
pub use unresolved::{Rewritten, target_words};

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
    /// A time range given for this run alone (Azure Monitor Logs), sent as it is whatever the
    /// block filters on ([`RangeAsk::Given`]): the chart's run over its zoom. `None`: the tab's
    /// range, which gives way to a block's own filter on time ([`QueryTab::range_for_run`]).
    pub range: Option<TimeRange>,
}

impl RunText {
    /// SQL the application runs by itself (a COMMIT before closing): it comes from no text of
    /// the editor's, so it marks nothing there.
    pub fn internal(sql: &str) -> RunText {
        RunText { sql: sql.to_string(), offset: 0, version: None, split: Split::Batches, range: None }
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

/// What came in while a tab did not show, which its tab in the strip says until it shows:
/// its run ended, or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    Ended,
    Failed,
}

/// The note of a result whose rest was still to be read when its tab closed, once the tab is
/// reopened: the session that would have read it is gone.
const REST_NOT_READ: &str = "the tab was closed before the rest was read";

pub struct QueryTab {
    id: TabId,
    kind: TabKind,
    connection: Connection,
    pub(crate) editor: Editor,
    /// What the tab shows of its runs. Only the tab changes which of it shows, or how many
    /// results there are ([`TabOutput`]).
    output: TabOutput,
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
    /// The name the user gave the tab, which the strip shows in place of the one it works out
    /// (the file's, the first table's); `None` until one is given.
    name: Option<String>,
    /// What the blocks of the text Run would send filter on ([`QueryTab::time_filter_here`]),
    /// as read for the editor's version, caret and selection then: read again only when one of
    /// them changed, not at every frame.
    in_query: Cell<Option<(InQueryAt, Option<InQuery>)>>,
    /// The range over a Query Store that stands in the statement Run would send
    /// ([`QueryTab::store_range_here`]), kept as `in_query` is.
    store_range: Cell<Option<(InQueryAt, Option<InText>)>>,
    /// Whether the tab's results open as charts, and the kind last picked for them.
    pub(crate) chart: crate::results::chart::TabChart,
    /// A run of a zoomed chart's block over its zoom (Alt+Enter), the place among the run's
    /// results of the one that was zoomed, and its chart: that result shows when it comes,
    /// as that chart ([`QueryTab::show_when_run`]).
    show_run: Option<(RunId, usize, crate::results::chart::ChartSeed)>,
    /// A chart's comparison with the day or the week before, while it runs ([`compare`]).
    compare: Option<CompareRun>,
    /// How the last comparison ended, until the caller has said it.
    compare_end: Option<CompareEnd>,
    /// Kept at the left of the strip, out of the way of closing several tabs.
    pinned: bool,
    /// What came in since the tab last showed.
    news: Option<News>,
    /// The tab is a Query Store's page ([`crate::store_page`]), not an editor: the editor stays
    /// empty and hidden, and the page's statements run on the tab's session as runs of its own,
    /// whose events go to the page and not to the tab's results.
    page: Option<Box<StorePage>>,
}

/// What a closed tab showed of its runs (results, messages, charts, which of them showed),
/// kept in memory for a while to come back with the tab ([`QueryTab::take_output`]), and the
/// news of a run that ended while it did not show, as it was not seen yet.
pub struct KeptOutput {
    output: TabOutput,
    news: Option<News>,
    /// The editor's text version when the tab closed: the places of the results' statements
    /// that were good for that version are good for the text the tab closed with. The editor
    /// of the reopened tab counts its versions anew, so they mean nothing to it.
    version: u64,
    /// Where the results came from: where the tab's session connected, and the SSH profiles
    /// it went through. Reopened after the profile changed where it connects, they are marked
    /// as from before ([`QueryTab::mark_results_from_before`]).
    from: (Connection, Vec<SshProfile>),
}

impl KeptOutput {
    /// The memory its results' rows take.
    pub fn bytes(&self) -> u64 {
        self.output.results.iter().map(|r| r.set.bytes()).sum()
    }

    /// Where the results came from: the place the tab's session connected to, and the SSH
    /// profiles it went through.
    pub fn from(&self) -> (&Connection, &[SshProfile]) {
        (&self.from.0, &self.from.1)
    }
}

/// Where the editor stood when [`QueryTab::time_filter_here`] read it: its text's version,
/// the caret and the selection, as offsets.
type InQueryAt = (u64, usize, Option<(usize, usize)>);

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
///
/// It is the tab's alone, which keeps two rules: `view` is [`View::Stale`] only while `stale`
/// holds a result, and [`View::Result`] names one of `results`. Outside the tab a view is asked
/// for with [`QueryTab::show`], and the results are reached by the tab's accessors, none of
/// which adds or takes away a result.
#[derive(Default)]
struct TabOutput {
    results: Vec<ResultView>,
    /// The result that showed when the run under way started, kept dimmed until the run has
    /// one of its own or ends without one. Never one of `results`: nothing acts on it.
    stale: Option<StaleResult>,
    messages: Messages,
    view: View,
    result_tabs: ResultTabs,
    summary: Option<Summary>,
    /// The charts of the results of the run before, by their statement's text, while the run
    /// under way has not given its own: a result of the same statement takes its one to compare
    /// its chart with ("Compare with the run before"). Their points only, not the results.
    before: Vec<(String, Before)>,
}

/// What the tab shows of its runs, borrowed apart to be drawn ([`QueryTab::output_parts`]):
/// each part can be drawn and scrolled, but which of them shows, and how many results there
/// are, stay the tab's to change.
pub struct OutputParts<'a> {
    pub results: &'a mut [ResultView],
    pub stale: Option<&'a mut StaleResult>,
    pub messages: &'a mut Messages,
    pub result_tabs: &'a mut ResultTabs,
    pub view: View,
}

/// Why an action finds no result of the tab's to act on ([`QueryTab::subject`],
/// [`QueryTab::current_index`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoResult {
    /// The result it would be is the one kept, stale, while a run that replaces it has none
    /// of its own yet ([`StaleResult`]): nothing acts on that one.
    Stale,
    /// There is none: nothing ran yet, the run gave none, or the messages show.
    None,
}

impl NoResult {
    /// What the status bar says when `what` (export, pin, copy, chart) finds no result: that a
    /// run replaces the stale one ([`stale_note`]), or else `none`, which says what to do first.
    pub fn note(self, what: &str, none: &str) -> String {
        match self {
            NoResult::Stale => stale_note(what),
            NoResult::None => none.to_string(),
        }
    }
}

impl TabOutput {
    /// Where among the results the one that shows is, or why none shows.
    fn current_index(&self) -> Result<usize, NoResult> {
        match self.view {
            View::Result(i) if i < self.results.len() => Ok(i),
            View::Stale => Err(NoResult::Stale),
            View::Result(_) | View::Messages => Err(NoResult::None),
        }
    }

    /// Shows `view`, if it is there to show: a result the tab has, the stale result while it is
    /// kept, or the messages. Whether it shows now.
    fn show(&mut self, view: View) -> bool {
        let there = match view {
            View::Result(i) => i < self.results.len(),
            View::Stale => self.stale.is_some(),
            View::Messages => true,
        };
        if there {
            self.view = view;
        }
        there
    }

    /// A run of a user's tab starts: the result that shows stays on screen, stale, until the run
    /// gives one of its own ([`StaleResult`]), and the others go. When none shows, one kept from
    /// a run before that has not given one yet stays; otherwise the messages show.
    fn run_started(&mut self) {
        let shown = self.current_index().ok();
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
    /// The last of the run's result sets that paused: a pause of it again is a page the user
    /// asked for.
    paused_set: Option<u32>,
    /// "Load the rest": every page of the paused result is fetched, not only near the end.
    load_all: bool,
    /// The memory its results may take, in MB: the setting as the run started, which a change of
    /// it since does not reach.
    memory_budget_mb: u64,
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
    /// A KQL semantic error it ended with, which names no place: kept to be placed and
    /// explained ([`unresolved`]).
    unresolved: Option<unresolved::Unresolved>,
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
}

impl QueryTab {
    pub fn new(id: TabId, kind: TabKind, connection: Connection) -> QueryTab {
        let mut editor = Editor::new();
        editor.set_highlighter(Some(highlighter(connection.engine)));
        editor.set_comment_prefix(&comment_prefix(connection.engine));
        QueryTab {
            id,
            kind,
            time_range: profile_range(&connection),
            in_query: Cell::new(None),
            store_range: Cell::new(None),
            connection,
            editor,
            output: TabOutput::default(),
            session: TabSession::new(0),
            run: RunState::default(),
            file: None,
            kept: Kept::default(),
            name: None,
            chart: Default::default(),
            show_run: None,
            compare: None,
            compare_end: None,
            pinned: false,
            news: None,
            page: None,
        }
    }

    /// The tab becomes the page `page`, on the tab's connection.
    pub fn set_page(&mut self, mut page: StorePage) {
        page.key_by(self.connection.database.as_deref());
        self.page = Some(Box::new(page));
    }

    /// The page the tab is, if it is one.
    pub fn page(&self) -> Option<&StorePage> {
        self.page.as_deref()
    }

    pub fn page_mut(&mut self) -> Option<&mut StorePage> {
        self.page.as_deref_mut()
    }

    /// Whether run `run` is one of the page's.
    pub fn is_page_run(&self, run: RunId) -> bool {
        self.page.as_ref().is_some_and(|p| p.owns(run))
    }

    /// Whether the tab is pinned at the left of the strip.
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Pins the tab, or unpins it. Only the tab set calls it, which keeps pinned tabs first.
    pub(crate) fn set_pinned(&mut self, on: bool) {
        self.pinned = on && !self.is_mcp();
    }

    /// What came in since the tab last showed, if anything.
    pub fn news(&self) -> Option<News> {
        self.news
    }

    /// Whether result `set` of the run going on pauses for the first time, its first rows
    /// waiting to be seen; a pause after that is a page the user asked for.
    pub fn first_pause(&mut self, set: u32) -> bool {
        let first = self.run.paused_set.is_none_or(|s| s < set);
        if first {
            self.run.paused_set = Some(set);
        }
        first
    }

    /// The tab's run ended, or failed, while another tab showed: the strip says so until the
    /// tab shows. A failure stays news over a later run that ended well.
    pub fn ran_unseen(&mut self, failed: bool) {
        self.news = Some(if failed || self.news == Some(News::Failed) { News::Failed } else { News::Ended });
    }

    /// What the tab shows of its runs, taken out to come back with it once it is reopened;
    /// `None` while a query runs (rows are still coming), and when there is nothing to show.
    /// `ssh` are the SSH profiles as they are now, which the session went through unless a
    /// change of the profile waits for it.
    pub fn take_output(&mut self, ssh: &[SshProfile]) -> Option<KeptOutput> {
        if self.activity().running() || (self.output.results.is_empty() && self.output.messages.lines.is_empty()) {
            return None;
        }
        // While a change waits, `connection` still holds where the session connects.
        let from = (self.connection.clone(), self.session_ssh().unwrap_or(ssh).to_vec());
        Some(KeptOutput { output: std::mem::take(&mut self.output), news: self.news, version: self.editor.field().version(), from })
    }

    /// Shows `kept`, what a closed tab showed, in this tab, which reopened it on a new session,
    /// with its news, if it was not seen. A result whose rest was still to be read stays as far
    /// as it came, and says so: the session that would have read the rest is gone.
    ///
    /// `closed_text` is the text the tab closed with. Where the editor holds it again, a
    /// result's place in it that was good when the tab closed is good now; any other is looked
    /// for among the text's own statements, and the result has none where it is not found. A
    /// place is never taken on trust by its version alone: the new editor counts its versions
    /// from the start, so an old version can name other text.
    pub fn adopt_output(&mut self, kept: KeptOutput, closed_text: &str) {
        let KeptOutput { output: mut out, news, version, .. } = kept;
        self.news = news;
        out.drop_stale();
        let (engine, text, now) = (self.engine(), self.editor.text(), self.editor.field().version());
        let same = text == closed_text;
        for r in &mut out.results {
            if matches!(r.set.state(), ResultState::Paused | ResultState::Loading) {
                r.set.set_state(ResultState::Truncated);
                r.note = Some(REST_NOT_READ.to_string());
            }
            r.source = r.source.take().and_then(|(at, v)| {
                let at = if same && v == version { Some(at) } else { query::find_statement(engine, &text, &r.sql, Some(at)) };
                at.map(|at| (at, now))
            });
        }
        self.output = out;
    }

    /// The name the user gave the tab, if any.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Gives the tab the name `name` (on one line, without the spaces around it); an empty one
    /// takes the name away, and the strip works one out again.
    pub fn set_name(&mut self, name: Option<&str>) {
        self.name = name.map(|n| n.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|n| !n.is_empty());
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

    /// The time range a run of the tab asks for ([`RangeAsk`]): `given` for this run alone
    /// ([`RunText::range`]), sent as it is, else the tab's, which the engine sends with each block
    /// unless the block filters on its own time ([`RangeAsk::for_block`]). `None` on the engines
    /// without time ranges. Every run of the tab's text takes its range from here.
    pub fn range_for_run(&self, given: Option<TimeRange>) -> Option<RangeAsk> {
        let chosen = self.time_range?;
        Some(given.map_or(RangeAsk::Tab(chosen), RangeAsk::Given))
    }

    /// What the blocks of the text Run would send now (the block under the caret, or the
    /// selection, of one block or more) filter on, where the tab's range gives way to them
    /// ([`kvero_core::kql::time_filters`]), each block read for itself as the engine sends it:
    /// a run whose every block does goes "set in query", and the bar over the editor says why.
    /// `None` on a tab without a range or with "set in query" chosen, which has nothing to give
    /// way, and where no block filters on its own time.
    pub fn time_filter_here(&self) -> Option<InQuery> {
        if self.time_range.is_none_or(|r| r == TimeRange::Query) {
            return None;
        }
        let at = self.in_query_at();
        if let Some((was, column)) = self.in_query.get()
            && was == at
        {
            return column;
        }
        let found = self.run_text(false).and_then(|r| {
            let batches = match r.split {
                Split::Single { batches } => batches,
                Split::Batches => query::batches(self.engine(), &r.sql),
            };
            kvero_core::kql::time_filters(batches.iter().filter_map(|b| b.sent(&r.sql)))
        });
        self.in_query.set(Some((at, found)));
        found
    }

    /// Where the editor stands now, for what is read off the text Run would send.
    fn in_query_at(&self) -> InQueryAt {
        let field = self.editor.field();
        (field.version(), field.offset_of(field.cursor()), field.selection().map(|(a, b)| (field.offset_of(a), field.offset_of(b))))
    }

    /// The time range that stands in the statement under the caret (or in the selection), where
    /// it reads SQL Server's Query Store ([`query_store::range_of`]): what the bar over the
    /// editor shows, and its list changes in the text. `None` on an MCP tab, whose text is the
    /// agent's, and where the statement has none.
    pub fn store_range_here(&self) -> Option<InText> {
        if self.engine() != Engine::Mssql || self.is_mcp() {
            return None;
        }
        let at = self.in_query_at();
        if let Some((was, range)) = self.store_range.get()
            && was == at
        {
            return range;
        }
        // Reading the statements of a long script takes a while: most name no such view.
        let text = self.editor.field().text().to_ascii_lowercase();
        let found = text.contains("query_store_").then(|| self.run_text(false)).flatten();
        let found = found.filter(|r| query_store::reads(&r.sql).is_some()).and_then(|r| query_store::range_of(&r.sql));
        self.store_range.set(Some((at, found)));
        found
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

    /// The user looked at the tab: a proposed one is no longer marked, nor is what came in.
    pub fn seen(&mut self) {
        if let TabKind::User { proposed } = &mut self.kind {
            *proposed = false;
        }
        self.news = None;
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

    /// The results, each to act on (take in a view made on a thread, give up the keyboard):
    /// none is added or taken away here.
    pub fn results_mut(&mut self) -> std::slice::IterMut<'_, ResultView> {
        self.output.results.iter_mut()
    }

    /// Result `i` of the tab's, to act on: an index that [`QueryTab::find_result`] or
    /// [`QueryTab::current_index`] gave since the last event.
    pub fn result_mut(&mut self, i: usize) -> Option<&mut ResultView> {
        self.output.results.get_mut(i)
    }

    pub fn messages(&self) -> &Messages {
        &self.output.messages
    }

    /// The messages, to scroll, select and copy them.
    pub fn messages_mut(&mut self) -> &mut Messages {
        &mut self.output.messages
    }

    /// Which of the results, or the messages, shows.
    pub fn view(&self) -> View {
        self.output.view
    }

    /// The user asks for `view` (a click on the result strip, which is as the last frame drew
    /// it): it shows, unless it is a result the tab no longer has, or the stale result once it
    /// went. Whether it shows now. The one way to choose what shows from outside the tab.
    pub fn show(&mut self, view: View) -> bool {
        self.output.show(view)
    }

    /// Where among [`QueryTab::results`] the result that shows is; why none does otherwise:
    /// the stale result shows, or the messages.
    pub fn current_index(&self) -> Result<usize, NoResult> {
        self.output.current_index()
    }

    /// What the tab shows of its runs, borrowed apart to be drawn ([`OutputParts`]).
    pub fn output_parts(&mut self) -> OutputParts<'_> {
        let out = &mut self.output;
        OutputParts { results: &mut out.results, stale: out.stale.as_mut(), messages: &mut out.messages, result_tabs: &mut out.result_tabs, view: out.view }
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

    /// The stale result, to take back the keyboard its filter had when the run started.
    pub fn stale_mut(&mut self) -> Option<&mut StaleResult> {
        self.output.stale.as_mut()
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

    /// The result strip, whose controls light under the pointer.
    pub fn result_tabs_mut(&mut self) -> &mut ResultTabs {
        &mut self.output.result_tabs
    }

    /// The totals of the last run that finished.
    pub fn summary(&self) -> Option<&Summary> {
        self.output.summary.as_ref()
    }

    /// What the tab is doing.
    pub fn activity(&self) -> Activity {
        // A chart's comparison runs: its pages are fetched as they come, so it runs until it
        // ends, and Esc cancels it as any run.
        if self.run.since.is_none()
            && let Some(since) = self.compare_since().or_else(|| self.page.as_ref().and_then(|p| p.running_since()))
        {
            return Activity::Running { since };
        }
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

    /// Whether the tab has a session on its connection, which is what a filled dot says; Local
    /// needs none.
    pub fn live(&self) -> bool {
        self.connection().id == LOCAL_CONNECTION_ID || matches!(self.session.state, TabState::Idle | TabState::Running | TabState::Paused)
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
        self.run.since.is_some()
            || !self.session.sent.is_empty()
            || self.session.tx != TxState::Idle
            || self.page.as_ref().is_some_and(|p| p.running_since().is_some())
    }

    /// The number of the run that shows, from its start.
    pub fn run_id(&self) -> Option<RunId> {
        self.run.id
    }

    /// Whether a transaction is open, or may be: a run sent or a paused one may have opened one
    /// that the engine has not told of yet.
    pub fn may_have_transaction(&self) -> bool {
        self.tx() != TxState::Idle || self.busy() || self.run_waits()
    }

    /// Whether a run was sent to the session and has neither started nor been refused yet.
    pub fn run_waits(&self) -> bool {
        !self.session.sent.is_empty()
    }

    /// A page of the paused result was asked for and has not come yet.
    pub fn fetch_pending(&self) -> bool {
        self.run.fetch_pending
    }

    /// The memory the run's results may take, in MB, as the run that starts now has it.
    pub fn set_memory_budget_mb(&mut self, mb: u64) {
        self.run.memory_budget_mb = mb;
    }

    pub fn memory_budget_mb(&self) -> u64 {
        self.run.memory_budget_mb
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
        // A comparison's pages are its own ([`QueryTab::take_compare_fetch`]).
        if self.session.state != TabState::Paused || self.run.fetch_pending || self.compare_since().is_some() {
            return false;
        }
        let loading_all = self.run.load_all && self.output.results.iter().any(|r| r.set.state() == ResultState::Paused);
        if loading_all || self.current_result().is_some_and(|r| r.wants_more()) {
            self.run.fetch_pending = true;
            return true;
        }
        false
    }

    /// The tab by the name the user gave it, else its file's or "MCP", and its connection, as
    /// sentences name tabs ("orders (ERP prod)"); an untitled tab by its connection alone. The
    /// state's `tab_label` also names an untitled tab by the table its text reads.
    pub fn title(&self) -> String {
        let name = match (&self.name, self.is_mcp(), self.file().and_then(Path::file_name)) {
            (Some(name), ..) => name.clone(),
            (None, _, _) if let Some(p) = &self.page => p.title(),
            (None, true, _) => "MCP".to_string(),
            (None, false, Some(file)) => file.to_string_lossy().into_owned(),
            (None, false, None) => return self.connection.name.clone(),
        };
        format!("{name} ({})", self.connection.name)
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
        if let Some(p) = &mut self.page {
            p.key_by(self.connection.database.as_deref());
        }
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
        self.compare = None;
    }

    /// The tab gets a new engine session (another connection, or the profile now connects
    /// elsewhere), under a new number: the caller sends the `Open` with [`QueryTab::session`].
    /// Runs sent to the old one and not started never start, and what the old one still says
    /// carries its own number, so it is not taken for the new one's. A change of the profile
    /// that waited for the old one is over: the new one connects as the connection is now.
    pub fn session_replaced(&mut self) {
        self.session = TabSession::new(self.session.number + 1);
        // A comparison ran on the old one, whose end is not the tab's to hear; so did a page's
        // statement, which is asked again on the new one.
        self.compare = None;
        if let Some(p) = &mut self.page {
            p.session_replaced();
        }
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
        (!sql.trim().is_empty()).then_some(RunText { sql, offset, version: Some(version), split, range: None })
    }

    /// Run `run` was sent with `text`.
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
        self.shown().ok()
    }

    /// [`QueryTab::current_result`], for an action that says why it does nothing: the stale
    /// result shows, or the messages.
    pub fn shown(&self) -> Result<&ResultView, NoResult> {
        self.current_index().map(|i| &self.output.results[i])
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

    /// [`QueryTab::shown_or_last_result`], for an action that says why it does nothing: a run
    /// replaces the result it would be about, kept stale meanwhile, or there is none.
    pub fn subject(&self) -> Result<&ResultView, NoResult> {
        match self.shown_or_last_result() {
            Some(r) => Ok(r),
            None if self.output.stale.is_some() => Err(NoResult::Stale),
            None => Err(NoResult::None),
        }
    }

    pub fn current_result_mut(&mut self) -> Option<&mut ResultView> {
        let i = self.current_index().ok()?;
        self.output.results.get_mut(i)
    }

    /// The SQL of the current run.
    pub fn run_sql(&self) -> Option<&str> {
        self.run.text.as_ref().map(|r| r.sql.as_str())
    }

    /// Marks in the editor the statement the result that shows came from, while the text is
    /// still the one the run was sent from.
    pub fn sync_source_mark(&mut self) {
        let version = self.editor.field().version();
        let mark = self.current_result().and_then(|r| r.source.clone()).filter(|(_, v)| *v == version).map(|(r, _)| r);
        self.editor.set_source_mark(mark);
    }

    /// Run `run` runs a zoomed chart's block again over the zoom (Alt+Enter): its result
    /// `nth` is the one that was zoomed, and shows when it comes, as the chart `seed` came from.
    pub fn show_when_run(&mut self, run: RunId, nth: usize, seed: crate::results::chart::ChartSeed) {
        self.show_run = Some((run, nth, seed));
    }
}

#[cfg(test)]
mod tests;
