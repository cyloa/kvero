//! The page of a Query Store (PLAN-QUERY-STORE.md section 15): a tab with no editor, for one
//! database of one connection, that puts the path to a slow query on one screen. Its load over the
//! range, stacked by query; the slowest queries in the hours picked on it; and the query chosen
//! there, with its history, its plans, what it waited for, who runs it and its text. Each part is one of the
//! presets' statements, run on the tab's session one after another ([`StorePage::send_next`]):
//! a new question for a part drops its statement while it waits and cancels it while it runs, and
//! what the part showed stays until the answer comes. What the page shows is drawn in `draw`, laid
//! out in `layout`, and its lists are a table of their own (`table`), which shows a share as a
//! bar and a mark in its colour as the grid cannot.

mod draw;
mod layout;
mod query;
mod table;
/// The hours of a pick on the load from `a` to `b` (seconds since 1970, in either order), in a
/// range `span`: as the chart says them, and at least a column long where it has a `single` one,
/// whose length it cannot tell.
fn picked(a: i64, b: i64, span: Span, single: bool) -> Window {
    let (from, to) = (a.min(b), a.max(b));
    Window::new(from, if single { to.max(from + column_secs(span)) } else { to })
}

/// How long a column of the load over `span` is, in seconds, where the chart cannot tell: an
/// interval of the store's is taken for the hour it is unless somebody changed it.
fn column_secs(span: Span) -> i64 {
    page::column_hours(span).map_or(3_600, |h| i64::from(h) * 3_600)
}

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::driver::{Column, Engine, ErrorCode, Summary};
use kvero_core::query_store::page::{self, Measure, PageAsk, Window};
use kvero_core::query_store::{Mode, OneQuery, Script, Server, Span, Status, Unit, explain_refusal};
use kvero_core::result::chart::{Hints, Render, TICKS_PER_SECOND, UNIX_EPOCH_TICKS};
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::value::write_plain;
use kvero_engine::RunId;
use kvero_ui::widgets::chart::XScale;

use crate::results::chart::TabChart;
use crate::results::{ResultKey, ResultOrigin, ResultView};
use crate::tab::ProfileMark;
use crate::viewer::CellViewer;

pub use draw::window_label;
pub use layout::{PageHit, PageLayout, PageTable, WhoAsk};
pub(crate) use query::{who_question, who_refused};
pub use table::{Col, Rows, TableState, row_h};

/// How long a choice of query rests before its parts are asked for: arrowing down the list
/// asks once, at the end.
pub const CHOICE_REST: Duration = Duration::from_millis(300);

/// Under this many logical pixels of pane the query goes under the list: beside it, the list's
/// texts would be too short to tell two queries apart.
pub const NARROW: f32 = 1200.0;

/// Under this many the list leaves out the runs and the longest run, and the header the store's
/// state and when the last answer came.
pub const TIGHT: f32 = 900.0;

/// The store a page is of: a database of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageOf {
    pub connection: String,
    /// The database as the schema tree's level names it (`None`: the profile's), by which its
    /// store's state is found.
    pub database: Option<String>,
    /// Its name, which the statements name.
    pub name: String,
}

/// The page's parts that ask the server, each by one statement at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartKind {
    Load,
    List,
    History,
    Plans,
    Waits,
    Who,
}

impl PartKind {
    const ALL: [PartKind; 6] = [PartKind::Load, PartKind::List, PartKind::History, PartKind::Plans, PartKind::Waits, PartKind::Who];

    fn i(self) -> usize {
        self as usize
    }
}

/// The tabs of the query chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    History,
    Plans,
    Waits,
    Who,
    /// The query's text, all of it, which the lines over the tabs show the start of.
    Text,
}

impl Pane {
    pub const ALL: [Pane; 5] = [Pane::History, Pane::Plans, Pane::Waits, Pane::Who, Pane::Text];

    /// Its name on its tab.
    pub fn label(self) -> &'static str {
        match self {
            Pane::History => "History",
            Pane::Plans => "Plans",
            Pane::Waits => "Waits",
            Pane::Who => "Who",
            Pane::Text => "Text",
        }
    }

    /// Its name in the session file.
    pub fn key(self) -> &'static str {
        match self {
            Pane::History => "history",
            Pane::Plans => "plans",
            Pane::Waits => "waits",
            Pane::Who => "who",
            Pane::Text => "text",
        }
    }

    pub fn parse(s: &str) -> Option<Pane> {
        Pane::ALL.into_iter().find(|p| p.key() == s)
    }

    /// The part it shows; none for the text, which came with the list.
    pub fn part(self) -> Option<PartKind> {
        match self {
            Pane::History => Some(PartKind::History),
            Pane::Plans => Some(PartKind::Plans),
            Pane::Waits => Some(PartKind::Waits),
            Pane::Who => Some(PartKind::Who),
            Pane::Text => None,
        }
    }
}

/// Which part of the page has the keyboard: F6 goes round them, then on to the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PagePart {
    #[default]
    Chart,
    List,
    Query,
}

impl PagePart {
    /// The part after this one (`back`: before), or `None` past the last (the first), where the
    /// keyboard leaves the page.
    pub fn next(self, back: bool) -> Option<PagePart> {
        match (self, back) {
            (PagePart::Chart, false) => Some(PagePart::List),
            (PagePart::List, false) => Some(PagePart::Query),
            (PagePart::Query, true) => Some(PagePart::List),
            (PagePart::List, true) => Some(PagePart::Chart),
            (PagePart::Query, false) | (PagePart::Chart, true) => None,
        }
    }
}

/// A measure's name in the session file.
pub fn measure_key(m: Measure) -> &'static str {
    match m {
        Measure::Duration => "duration",
        Measure::Cpu => "cpu",
        Measure::Reads => "reads",
        Measure::Waits => "waits",
    }
}

/// A measure by its name in the session file.
pub fn parse_measure(s: &str) -> Option<Measure> {
    Measure::ALL.into_iter().find(|m| measure_key(*m) == s)
}

/// What a part has been answered: the result, and what it was asked for.
pub struct Answer {
    pub view: ResultView,
    /// The query it is about (History, Plans, Waits, Who).
    pub query: Option<i64>,
    pub ask: PageAsk,
    /// Who's question.
    pub who: Option<OneQuery>,
    /// When it came, seconds since 1970: Who's answers are of that moment.
    pub at: i64,
}

/// One part of the page: its last answer, which shows until the next comes, or the server's
/// message where its statement failed, with what helps where that is known.
#[derive(Default)]
pub struct Part {
    pub answer: Option<Answer>,
    pub error: Option<String>,
    /// What the server's message means and what helps: the right the login lacks, and the
    /// `GRANT` that gives it.
    pub help: Option<String>,
    /// The statement that failed, while `error` says why.
    failed: Option<String>,
}

impl Part {
    /// Its statement `sql` failed with `why`; `help` says what helps.
    fn fail(&mut self, why: String, help: Option<String>, sql: String) {
        (self.error, self.help, self.failed) = (Some(why), help, Some(sql));
    }
}

/// What a run took on average: in the hours Plans is of, and over all that is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Averages {
    hours: Option<f64>,
    ever: Option<f64>,
}

/// A plan of the chosen query, as the line that offers to force one compares it.
#[derive(Clone, Debug, PartialEq)]
struct PlanRun {
    plan: i64,
    /// The query it is a plan of: the chosen one, or a variant of it, which runs for other values
    /// of a parameter and whose plans serve only itself.
    query: i64,
    /// Its row of Plans' answer, and the replica that is about, where they are told apart.
    row: u64,
    replica: String,
    forced: bool,
    /// What a run took of the measure, and how long where the measure is another.
    amount: Averages,
    took: Option<Averages>,
}

/// What the line over the chosen plan's steps offers: the script that forces a plan, or that
/// stops forcing it.
#[derive(Clone, Debug, PartialEq)]
pub struct ForceOffer {
    pub plan: i64,
    pub row: u64,
    /// The query it is a plan of, by which the server knows it: the chosen one or a variant.
    pub query: i64,
    /// Whose plan it is, where Plans has those of several replicas; empty otherwise.
    pub replica: String,
    /// It is forced: the script stops that.
    pub forced: bool,
    /// Another plan, and how many times as much a run takes with it as with the one offered.
    pub against: Option<(i64, f64)>,
    /// They are compared over all that is kept, as one of them did not run in the hours.
    pub ever: bool,
    /// How many times as long a run takes with the one offered as with the other, where the
    /// measure is not the duration.
    pub took: Option<f64>,
}

/// A statement for a part, waiting to be sent or under way.
#[derive(Clone, Debug)]
struct Job {
    part: PartKind,
    sql: String,
    query: Option<i64>,
    ask: PageAsk,
    who: Option<OneQuery>,
}

/// The statement under way: its run, since when, and its rows as they come.
struct Running {
    job: Job,
    run: RunId,
    since: Instant,
    /// A newer question for its part came: it was or is to be cancelled.
    superseded: bool,
    /// Cancel was sent for it.
    cancel_sent: bool,
    set: Option<ResultSet>,
    /// Its result paused at a page's end and the next page is to be asked for; asked for and
    /// not come yet.
    fetch_due: bool,
    fetch_pending: bool,
}

/// What Esc did on a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escaped {
    /// What waited went, and what ran is to be cancelled.
    Cancelled,
    /// A chart shows its whole range again.
    Zoom,
    /// The hours picked were dropped: the list asks again.
    Window,
    Nothing,
}

pub struct StorePage {
    of: PageOf,
    /// The store's state, once known: its line, its server, and what it refuses.
    status: Option<Status>,
    /// The server to write for where the state could not be read.
    fallback: Option<Server>,
    ask: PageAsk,
    /// The query chosen, by its number, which stays chosen across new lists.
    chosen: Option<i64>,
    /// The load singles the chosen query out, and washes the others: once the user chose one. The
    /// page's own first choice leaves the load to be read as a whole.
    singled: bool,
    pane: Pane,
    /// The chart folded to its title line.
    pub folded: bool,
    /// Where the left button went down on a query's part of the load chart, and that query: let
    /// go there, it was a click, which chooses it; let go elsewhere, a drag, which picks hours.
    pub load_press: Option<(f64, f64, i64)>,
    /// The left button went down in the plan's viewer or the text's: until it is let go, the
    /// pointer selects there wherever it is.
    pub viewer_drag: bool,
    pub part_focus: PagePart,
    parts: [Part; 6],
    queue: Vec<Job>,
    running: Option<Running>,
    /// When the choice of query has rested long enough for its parts to be asked for.
    choice_due: Option<Instant>,
    /// When the hours picked with the keys have rested, and their parts are asked for.
    hours_due: Option<Instant>,
    /// When the last answer came.
    answered: Option<SystemTime>,
    /// It has not asked since it was opened or restored: it asks when it first shows.
    unasked: bool,
    /// It waits for the store's state to ask.
    wants_state: bool,
    pub list: TableState,
    /// The list is to show the chosen query's row: the keys or the chart chose it, or the list
    /// came for another question. The wheel scrolls away from it otherwise.
    list_follow: bool,
    pub plans: TableState,
    pub who: TableState,
    /// The question of Who's asked last about the chosen query, answered or not: what Ctrl+Enter
    /// asks again.
    who_asked: Option<OneQuery>,
    /// The plan chosen in Plans, by its row of the answer: where Plans tells replicas apart, a
    /// plan has a row for each, which is forced on its own.
    plan: Option<u64>,
    /// The plan chosen as its steps.
    pub viewer: CellViewer,
    /// The query's text, all of it, and which query's it holds.
    pub text: CellViewer,
    text_of: Option<(i64, usize)>,
    /// How far the waits are scrolled and may be, in pixels, and where their bar's thumb is
    /// held.
    pub waits_at: i32,
    waits_most: i32,
    pub waits_grab: Option<f64>,
    /// Who's button that Enter presses.
    pub who_at: WhoAsk,
    /// Where the last frame drew what.
    pub layout: PageLayout,
    /// The chosen query's text and procedure as the list last had them, for when the hours
    /// picked do not have it.
    known: Option<(i64, String, Option<String>)>,
}

impl StorePage {
    /// A page of the store `of`, whose state is `status` if it is known, asking over the last
    /// `span` by `measure`. Nothing is asked until it first shows.
    pub fn new(of: PageOf, status: Option<&Status>) -> StorePage {
        let mut page = StorePage {
            of,
            status: None,
            fallback: None,
            ask: PageAsk { span: Span { n: 24, unit: Unit::Hour }, measure: Measure::Duration, window: None },
            chosen: None,
            singled: false,
            pane: Pane::History,
            folded: false,
            load_press: None,
            viewer_drag: false,
            part_focus: PagePart::List,
            parts: Default::default(),
            queue: Vec::new(),
            running: None,
            choice_due: None,
            hours_due: None,
            answered: None,
            unasked: true,
            wants_state: false,
            list: TableState::default(),
            list_follow: false,
            plans: TableState::default(),
            who: TableState::sideways(),
            who_asked: None,
            plan: None,
            viewer: CellViewer::embedded(),
            text: CellViewer::embedded(),
            text_of: None,
            waits_at: 0,
            waits_most: 0,
            waits_grab: None,
            who_at: WhoAsk::Now,
            layout: PageLayout::default(),
            known: None,
        };
        if let Some(s) = status {
            page.set_status(s);
        }
        page
    }

    /// A page restored from the session file: its range, measure, hours, query and tab as they
    /// were. Hours that have fallen out of the range are dropped, as they are no longer on its
    /// chart.
    pub fn restored(of: PageOf, ask: PageAsk, chosen: Option<i64>, pane: Pane, now: SystemTime) -> StorePage {
        let mut page = StorePage::new(of, None);
        page.ask = ask;
        page.drop_old_hours(now);
        page.chosen = chosen;
        page.singled = chosen.is_some();
        page.pane = pane;
        page
    }

    pub fn of(&self) -> &PageOf {
        &self.of
    }

    /// The profile's database is `profile` now: the store is found by its own name, unless the
    /// profile names that database. The page stays with the database it is of, as its numbers
    /// are that one's, also when the profile goes to another.
    pub fn key_by(&mut self, profile: Option<&str>) {
        let same = profile.is_some_and(|p| p.eq_ignore_ascii_case(&self.of.name));
        self.of.database = (!same).then(|| self.of.name.clone());
    }

    /// The tab's title: "Query Store · shop".
    pub fn title(&self) -> String {
        format!("Query Store · {}", self.of.name)
    }

    /// The store's state came, or came again: the page's texts are written for its server, and
    /// a page that waited for it asks now.
    pub fn set_status(&mut self, s: &Status) {
        self.status = Some(s.clone());
        // A measure the server cannot take gives way to duration, and a tab it cannot show
        // (Waits before 2017, kept so in the session) to History.
        if self.ask.measure.refused(s.server).is_some() {
            self.ask.measure = Measure::Duration;
        }
        if self.pane_refused(self.pane).is_some() {
            self.pane = Pane::History;
        }
    }

    /// Why the query's tab `pane` cannot show on this server, if it cannot: Waits before 2017.
    pub fn pane_refused(&self, pane: Pane) -> Option<&'static str> {
        let server = self.server()?;
        (pane == Pane::Waits).then(|| Measure::Waits.refused(server)).flatten()
    }

    /// The store's state as the tree's line says it, once known.
    pub fn state_line(&self) -> Option<String> {
        self.status.as_ref().map(Status::line)
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn server(&self) -> Option<Server> {
        self.status.as_ref().map(|s| s.server).or(self.fallback)
    }

    /// The store's state could not be read: the page asks as `server` takes its statements, and
    /// its parts say what is wrong.
    pub fn set_server(&mut self, server: Server) {
        self.fallback = Some(server);
    }

    /// The chosen query's recorded text, as the list last had it.
    pub fn chosen_text(&self) -> Option<String> {
        match &self.known {
            Some((q, text, _)) if Some(*q) == self.chosen && !text.is_empty() => Some(text.clone()),
            _ => None,
        }
    }

    /// The replica group of Plans' row `row`, where Plans tells replicas apart: the one a plan
    /// is forced for.
    pub fn plan_replica(&self, row: u64) -> Option<i64> {
        let a = self.part(PartKind::Plans).answer.as_ref()?;
        let col = column(&a.view.set, "replica")?;
        kvero_core::query_store::replica_group(&text(&a.view.set, row, col))
    }

    pub fn ask(&self) -> PageAsk {
        self.ask
    }

    pub fn chosen(&self) -> Option<i64> {
        self.chosen
    }

    /// The query the load singles out.
    pub fn singled(&self) -> Option<i64> {
        self.chosen.filter(|_| self.singled)
    }

    /// The store's state where the page is to say more of it than a word in its header: it does
    /// not record, or this login may not read it.
    pub fn trouble(&self) -> Option<&Status> {
        self.status.as_ref().filter(|s| !matches!(s.mode, Mode::Recording | Mode::SecondaryOnly) || !s.may_read)
    }

    pub fn pane(&self) -> Pane {
        self.pane
    }

    /// The row of Plans' answer chosen there.
    pub fn plan(&self) -> Option<u64> {
        self.plan
    }

    pub fn part(&self, k: PartKind) -> &Part {
        &self.parts[k.i()]
    }

    pub fn part_mut(&mut self, k: PartKind) -> &mut Part {
        &mut self.parts[k.i()]
    }

    /// When the last answer came.
    pub fn answered(&self) -> Option<SystemTime> {
        self.answered
    }

    /// Whether it has not asked since it was opened or restored.
    pub fn unasked(&self) -> bool {
        self.unasked
    }

    /// Whether it waits for the store's state before it can ask.
    pub fn wants_state(&self) -> bool {
        self.wants_state
    }

    /// Whether part `k` waits for an answer: a statement for it waits or runs, or a choice of
    /// query has not rested yet.
    pub fn asking(&self, k: PartKind) -> bool {
        let shows = self.pane.part() == Some(k);
        let of_hours = k == PartKind::List || (shows && matches!(k, PartKind::Plans | PartKind::Waits) && self.chosen.is_some());
        let of_choice = matches!(k, PartKind::History | PartKind::Plans) || (shows && k == PartKind::Waits);
        let resting = (self.choice_due.is_some() && of_choice) || (self.hours_due.is_some() && of_hours);
        resting || self.pending(k).is_some()
    }

    /// The statement for part `k` that waits or runs, unless its answer is no longer wanted.
    fn pending(&self, k: PartKind) -> Option<&Job> {
        let running = self.running.as_ref().filter(|r| !r.superseded).map(|r| &r.job);
        self.queue.iter().chain(running).find(|j| j.part == k)
    }

    /// Whether part `k` has nothing for the chosen query and is not asked for it: Esc dropped
    /// its statement, or a newer choice superseded it. Ctrl+Enter asks.
    pub fn not_asked(&self, k: PartKind) -> bool {
        // The load and the list are of no one query.
        let of_query = !matches!(k, PartKind::Load | PartKind::List);
        !self.unasked && !self.asking(k) && self.part(k).error.is_none() && self.part(k).answer.as_ref().is_none_or(|a| of_query && a.query != self.chosen)
    }

    /// What part `k` shows the answer to: its answer's question, which stays until the next answer
    /// comes; the page's as it is now where there is none, or where that failed.
    pub fn shown_ask(&self, k: PartKind) -> PageAsk {
        match self.part(k) {
            Part { answer: Some(a), error: None, .. } => a.ask,
            _ => self.ask,
        }
    }

    /// Whether part `k` shows the answer to another question than the page's now, with nothing
    /// under way to replace it: Esc dropped its statement after a change. Ctrl+Enter asks.
    pub fn outdated(&self, k: PartKind) -> bool {
        !self.same_question(k, self.shown_ask(k)) && !self.unasked && !self.asking(k)
    }

    /// Whether part `k` would ask the same now as for `shown`.
    fn same_question(&self, k: PartKind, shown: PageAsk) -> bool {
        let now = self.ask;
        match k {
            // Of the whole range, whatever hours are picked.
            PartKind::Load | PartKind::History => (shown.span, shown.measure) == (now.span, now.measure),
            PartKind::List | PartKind::Plans => shown == now,
            PartKind::Waits => (shown.span, shown.window) == (now.span, now.window),
            PartKind::Who => true,
        }
    }

    /// Whether part `k` shows what it would be asked now, of the chosen query.
    fn up_to_date(&self, k: PartKind) -> bool {
        let p = self.part(k);
        let of_query = !matches!(k, PartKind::Load | PartKind::List);
        p.error.is_none() && p.answer.as_ref().is_some_and(|a| (!of_query || a.query == self.chosen) && self.same_question(k, a.ask))
    }

    /// Whether any part waits for an answer.
    pub fn busy(&self) -> bool {
        self.running.is_some() || !self.queue.is_empty() || self.choice_due.is_some() || self.hours_due.is_some()
    }

    /// Since when its statement under way runs.
    pub fn running_since(&self) -> Option<Instant> {
        self.running.as_ref().map(|r| r.since)
    }

    /// Whether run `run` is one of the page's.
    pub fn owns(&self, run: RunId) -> bool {
        self.running.as_ref().is_some_and(|r| r.run == run)
    }

    /// The statements waiting, by their parts, for tests.
    pub fn waiting(&self) -> Vec<PartKind> {
        self.queue.iter().map(|j| j.part).collect()
    }

    /// The part whose statement runs, superseded or not, for tests.
    pub fn running_part(&self) -> Option<PartKind> {
        self.running.as_ref().map(|r| r.job.part)
    }

    // What it asks ------------------------------------------------------------------------

    /// It shows for the first time since it was opened or restored: the chart, the list, and
    /// the chosen query's parts are asked for. Without the store's state it waits for it, which
    /// the caller asks for. Whether it asked.
    pub fn first_show(&mut self, now: SystemTime) -> bool {
        if !self.unasked {
            return false;
        }
        if self.server().is_none() {
            self.wants_state = true;
            return false;
        }
        self.unasked = false;
        self.wants_state = false;
        self.drop_old_hours(now);
        self.ask_all();
        true
    }

    /// Ctrl+Enter: everything that shows, again. Where the store's state could not be read, it is
    /// asked for first: the server may answer by now, and the statements are written for it.
    /// Whether the hours picked went, as they have fallen out of the range since.
    pub fn ask_again(&mut self, now: SystemTime) -> bool {
        if self.status.is_none() {
            self.fallback = None;
            self.unasked = true;
            self.wants_state = true;
            for p in &mut self.parts {
                (p.error, p.help) = (None, None);
            }
            return false;
        }
        self.unasked = false;
        let dropped = self.drop_old_hours(now);
        self.ask_all();
        dropped
    }

    /// Asks for part `k` alone again, from its menu.
    pub fn ask_part(&mut self, k: PartKind) {
        match (k, self.who_asked) {
            (PartKind::Who, Some(who)) => self.ask_who(who),
            _ => self.ask_parts(&[k]),
        }
    }

    /// Asks for everything that shows: the chart, the list, the chosen query's parts, and what
    /// Who was asked last where it shows.
    fn ask_all(&mut self) {
        self.hours_due = None;
        self.ask_parts(&[PartKind::Load, PartKind::List]);
        if self.chosen.is_none() {
            return;
        }
        self.ask_query_parts(true);
        if self.pane == Pane::Who
            && let Some(who) = self.who_asked
        {
            self.ask_who(who);
        }
    }

    /// Hours picked go once the first column they cover has fallen out of the range at `now`: it
    /// is no longer on the chart, and the list would find fewer queries in them, or none.
    /// Whether they went.
    fn drop_old_hours(&mut self, now: SystemTime) -> bool {
        let since = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) - span_secs(self.ask.span);
        let old = self.ask.window.is_some_and(|w| w.to.min(w.from + column_secs(self.ask.span)) <= since);
        if old {
            self.ask.window = None;
        }
        old
    }

    /// Another range: the chart, the list and the history ask. Hours picked that are not in it go.
    pub fn set_span(&mut self, span: Span, now: SystemTime) {
        if span == self.ask.span {
            return;
        }
        self.ask.span = span;
        self.drop_old_hours(now);
        self.ask_after_change(true);
    }

    /// Another measure: as another range.
    pub fn set_measure(&mut self, m: Measure, now: SystemTime) {
        if m == self.ask.measure || self.server().is_some_and(|s| m.refused(s).is_some()) {
            return;
        }
        self.ask.measure = m;
        self.drop_old_hours(now);
        self.ask_after_change(true);
    }

    /// Other hours, or none: the list asks, and Plans or Waits if it shows.
    pub fn set_window(&mut self, w: Option<Window>) {
        if w == self.ask.window {
            return;
        }
        self.ask.window = w;
        self.ask_after_change(false);
    }

    /// What follows a change of the range or measure (`range`), or of the hours.
    fn ask_after_change(&mut self, range: bool) {
        self.hours_due = None;
        if self.server().is_none() || self.unasked {
            return;
        }
        if range {
            self.ask_parts(&[PartKind::Load, PartKind::List]);
            if self.chosen.is_some() {
                self.ask_parts(&[PartKind::History]);
            }
        } else if self.asking(PartKind::List) || !self.up_to_date(PartKind::List) {
            // Not where Esc dropped the hours before their answer came: the list is the range's
            // still.
            self.ask_parts(&[PartKind::List]);
        }
        self.ask_pane();
    }

    /// Asks for the tab that shows where it has no answer to the page's question as it is now, and
    /// none is under way. Where it has, a statement for a question taken back since is not wanted
    /// any more: its answer would take the place of the right one. The other tabs ask once they
    /// show, and a choice of query that has not rested asks when it has.
    fn ask_pane(&mut self) {
        let k = match self.pane {
            Pane::Plans => PartKind::Plans,
            Pane::Waits => PartKind::Waits,
            _ => return,
        };
        if self.chosen.is_none() || self.unasked || self.choice_due.is_some() {
            return;
        }
        if self.pending(k).is_some_and(|j| j.query == self.chosen && self.same_question(k, j.ask)) {
            return;
        }
        if self.up_to_date(k) {
            self.drop_question(k);
        } else {
            self.ask_parts(&[k]);
        }
    }

    /// Part `k`'s statement that waits goes, and the one that runs is to be cancelled.
    fn drop_question(&mut self, k: PartKind) {
        self.queue.retain(|j| j.part != k);
        if let Some(r) = self.running.as_mut().filter(|r| r.job.part == k) {
            r.superseded = true;
        }
    }

    /// Query `query` chosen (a click, the list's arrows): its parts are asked for once the
    /// choice has rested for [`CHOICE_REST`]. Who's answer was about the one before.
    pub fn choose(&mut self, query: i64, now: Instant) {
        self.singled = true;
        if self.chosen == Some(query) {
            return;
        }
        self.chosen = Some(query);
        self.plan = None;
        self.waits_at = 0;
        // The plan shown was the one before's: until its own come there is none to copy.
        self.viewer.show(None, None);
        self.parts[PartKind::Who.i()] = Part::default();
        self.who_asked = None;
        // What its parts could not answer was about the query before.
        for k in [PartKind::History, PartKind::Plans, PartKind::Waits] {
            let p = &mut self.parts[k.i()];
            (p.error, p.help) = (None, None);
        }
        // What waits for the query before goes: it is not wanted any more.
        self.queue.retain(|j| j.query.is_none());
        if let Some(r) = &mut self.running
            && r.job.query.is_some()
        {
            r.superseded = true;
        }
        self.choice_due = Some(now + CHOICE_REST);
    }

    /// Query `query` clicked on the load, in a column or the legend: chosen, and singled out
    /// there; the one that is, not any more, so that the load reads as a whole again.
    pub fn choose_on_load(&mut self, query: i64, now: Instant) {
        if self.singled() == Some(query) {
            self.singled = false;
            return;
        }
        self.choose(query, now);
        self.show_chosen();
    }

    /// The list is to show the chosen query's row with the next frame: a key or the chart chose
    /// it. Not for a click in the list, whose row is there already and is not to move under a
    /// second click.
    pub fn show_chosen(&mut self) {
        self.list_follow = true;
    }

    /// The text pane of the tab that shows: the plan's steps, or the query's text.
    pub fn shown_viewer(&self) -> Option<&CellViewer> {
        match self.pane {
            Pane::Plans => Some(&self.viewer),
            Pane::Text => Some(&self.text),
            _ => None,
        }
    }

    pub fn shown_viewer_mut(&mut self) -> Option<&mut CellViewer> {
        match self.pane {
            Pane::Plans => Some(&mut self.viewer),
            Pane::Text => Some(&mut self.text),
            _ => None,
        }
    }

    /// Whether the plan or the text still glides to where it was scrolled.
    pub fn animating(&self) -> bool {
        self.shown_viewer().is_some_and(CellViewer::animating)
    }

    /// Moves what glides on to `now`. Whether it goes on.
    pub fn animate(&mut self, now: Instant) -> bool {
        self.shown_viewer_mut().is_some_and(|v| v.animate(now))
    }

    /// When a choice of query, or of hours with the keys, has rested, for the caller's wake.
    pub fn due(&self) -> Option<Instant> {
        self.choice_due.into_iter().chain(self.hours_due).min()
    }

    /// The time `now` came: a choice that has rested asks for its parts. Whether one did.
    pub fn tick(&mut self, now: Instant) -> bool {
        let choice = self.choice_due.is_some_and(|due| due <= now);
        if choice {
            self.choice_due = None;
            self.ask_query_parts(false);
        }
        let hours = self.hours_due.is_some_and(|due| due <= now);
        if hours {
            self.ask_after_change(false);
        }
        choice || hours
    }

    /// The chosen query's History and Plans; Waits where it shows, or `again` where it showed for
    /// it.
    fn ask_query_parts(&mut self, again: bool) {
        self.choice_due = None;
        self.ask_parts(&[PartKind::History, PartKind::Plans]);
        let waits_shown = self.part(PartKind::Waits).answer.as_ref().is_some_and(|a| a.query == self.chosen);
        if self.pane == Pane::Waits || (again && waits_shown) {
            self.ask_parts(&[PartKind::Waits]);
        }
    }

    /// Shows tab `pane` of the query: Plans and Waits ask where what they have is of other hours
    /// than those picked now, or Waits has nothing yet; Who asks nothing.
    pub fn show_pane(&mut self, pane: Pane) {
        if self.pane_refused(pane).is_some() {
            return;
        }
        self.pane = pane;
        // Hours that have not rested yet ask for it when they have.
        if self.hours_due.is_none() {
            self.ask_pane();
        }
    }

    /// One of Who's buttons: its question about the chosen query.
    pub fn ask_who(&mut self, who: OneQuery) {
        let (Some(query), Some(server)) = (self.chosen, self.server()) else { return };
        let sql = who.text(&self.of.name, query, server);
        self.who_asked = Some(who);
        // What the question before could not say is not this one's.
        let p = self.part_mut(PartKind::Who);
        (p.error, p.help) = (None, None);
        self.put(Job { part: PartKind::Who, sql, query: Some(query), ask: self.ask, who: Some(who) });
    }

    /// Asks parts `kinds` for the page as it is now.
    fn ask_parts(&mut self, kinds: &[PartKind]) {
        for &k in kinds {
            if let Some(job) = self.job(k) {
                self.put(job);
            }
        }
    }

    /// The statement that answers part `k` now; `None` for a part about the chosen query while
    /// none is chosen, and for Who, which asks on its buttons only.
    fn job(&self, k: PartKind) -> Option<Job> {
        let server = self.server()?;
        let (db, ask) = (self.of.name.as_str(), self.ask);
        let query = self.chosen;
        let sql = match k {
            PartKind::Load => page::load_text(db, server, ask),
            PartKind::List => page::list_text(db, server, ask),
            PartKind::History => page::history_text(db, query?, server, ask),
            PartKind::Plans => page::plans_text(db, query?, server, ask),
            PartKind::Waits if Measure::Waits.refused(server).is_some() => return None,
            PartKind::Waits => page::waits_text(db, query?, server, ask),
            PartKind::Who => return None,
        };
        let query = if matches!(k, PartKind::Load | PartKind::List) { None } else { query };
        Some(Job { part: k, sql, query, ask, who: None })
    }

    /// A new question for a part: its statement that waits goes, and the one that runs is to be
    /// cancelled.
    fn put(&mut self, job: Job) {
        self.drop_question(job.part);
        self.queue.push(job);
    }

    /// The statement to send next, while none is under way: the caller numbers the run (`run`)
    /// and sends it. Its part's last answer stays until the new one comes.
    pub fn send_next(&mut self, run: impl FnOnce() -> RunId, now: Instant) -> Option<(RunId, String)> {
        if self.running.is_some() || self.queue.is_empty() {
            return None;
        }
        let job = self.queue.remove(0);
        let run = run();
        let sql = job.sql.clone();
        self.running = Some(Running { job, run, since: now, superseded: false, cancel_sent: false, set: None, fetch_due: false, fetch_pending: false });
        Some((run, sql))
    }

    /// Whether the statement under way was superseded and Cancel is to be sent for it now. It
    /// is then taken as sent.
    pub fn take_cancel(&mut self) -> bool {
        match &mut self.running {
            Some(r) if r.superseded && !r.cancel_sent => {
                r.cancel_sent = true;
                true
            }
            _ => false,
        }
    }

    /// Whether the next page of the answer under way is to be fetched now: it paused at a
    /// page's end. The page needs every row. It is then taken as asked for, until the page comes.
    pub fn take_fetch(&mut self) -> bool {
        match &mut self.running {
            Some(r) if r.fetch_due && !r.fetch_pending => {
                r.fetch_due = false;
                r.fetch_pending = true;
                true
            }
            _ => false,
        }
    }

    /// Esc, one thing at a time: what waits goes and what runs is to be cancelled; then a chart
    /// zoomed into shows its whole range; then the hours picked go, and the list asks again.
    pub fn escape(&mut self) -> Escaped {
        if self.busy() {
            self.cancel_all();
            return Escaped::Cancelled;
        }
        if self.zoomed().is_some_and(|k| self.zoom_reset(k)) {
            return Escaped::Zoom;
        }
        if self.ask.window.is_some() {
            self.set_window(None);
            return Escaped::Window;
        }
        Escaped::Nothing
    }

    /// The part whose chart shows and is zoomed into: History's before the load's.
    pub fn zoomed(&self) -> Option<PartKind> {
        if self.pane == Pane::History && self.chart_zoomed(PartKind::History) {
            return Some(PartKind::History);
        }
        (!self.folded && self.chart_zoomed(PartKind::Load)).then_some(PartKind::Load)
    }

    /// Whether part `k`'s chart is zoomed into.
    pub fn chart_zoomed(&self, k: PartKind) -> bool {
        self.current(k).is_some_and(|a| a.view.chart.widget().zoom().is_some())
    }

    /// Back to the range part `k`'s chart showed before it was zoomed into last.
    pub fn zoom_out(&mut self, k: PartKind) -> bool {
        self.part_mut(k).answer.as_mut().is_some_and(|a| a.view.chart.widget_mut().zoom_out())
    }

    /// Shows the whole range on part `k`'s chart again. Whether it was zoomed into.
    pub fn zoom_reset(&mut self, k: PartKind) -> bool {
        self.part_mut(k).answer.as_mut().is_some_and(|a| a.view.chart.widget_mut().zoom_reset())
    }

    /// The tab's session was replaced, as after the connection's profile changed: it may reach
    /// another server now. The statement under way on the old one ends unheard, and what the
    /// page showed and knew of the store is of the old one: it goes, with the store's state,
    /// and the page asks again once it shows, from the state on. The query stays chosen by its
    /// number.
    pub fn session_replaced(&mut self) {
        self.running = None;
        self.queue.clear();
        self.choice_due = None;
        self.hours_due = None;
        self.parts = Default::default();
        self.status = None;
        self.fallback = None;
        self.plan = None;
        self.who_asked = None;
        self.known = None;
        self.answered = None;
        self.viewer.show(None, None);
        self.text.show(None, None);
        self.text_of = None;
        self.unasked = true;
        self.wants_state = false;
    }

    /// Nothing more is asked: what waits goes, the statement under way is to be cancelled, and
    /// a choice that rests asks nothing.
    pub fn cancel_all(&mut self) {
        self.queue.clear();
        self.choice_due = None;
        self.hours_due = None;
        if let Some(r) = &mut self.running {
            r.superseded = true;
        }
    }

    // What comes back ---------------------------------------------------------------------

    /// An event of the page's run `run`. Whether anything shows differently.
    pub fn event(&mut self, ev: &kvero_engine::RunEvent, engine: Engine, now: SystemTime) -> bool {
        use kvero_engine::RunEvent;
        let Some(r) = &mut self.running else { return false };
        match ev {
            RunEvent::Columns { set: 0, columns } => r.set = Some(ResultSet::new(named(columns.to_vec(), r.job.part, r.job.ask.measure))),
            RunEvent::Rows { set: 0, chunk } => {
                if let Some(s) = &mut r.set {
                    s.push_shared(chunk.clone());
                }
            }
            RunEvent::ResultState { set, state, .. } => {
                if *set == 0
                    && let Some(s) = &mut r.set
                {
                    s.set_state(*state);
                }
                if *state != ResultState::Loading {
                    r.fetch_pending = false;
                }
                r.fetch_due = *state == ResultState::Paused;
            }
            RunEvent::Done { summary, .. } => {
                let Some(r) = self.running.take() else { return false };
                self.done(r, summary, engine, now);
                return true;
            }
            _ => return false,
        }
        false
    }

    /// The engine refused the page's run `run` with `why`: its part says so, as it would the
    /// server's message.
    pub fn refused(&mut self, run: RunId, why: String) -> bool {
        if !self.owns(run) {
            return false;
        }
        let Some(r) = self.running.take() else { return false };
        if !r.superseded {
            self.parts[r.job.part.i()].fail(why, None, r.job.sql);
        }
        true
    }

    /// The statement `r` ended with `summary`: its part takes its answer, or the server's
    /// message; one cancelled or superseded leaves its part as it was.
    fn done(&mut self, r: Running, summary: &Summary, engine: Engine, now: SystemTime) {
        let Running { job, run, superseded, set, .. } = r;
        if superseded {
            return;
        }
        if let Some(e) = &summary.error {
            let why = e.describe(engine);
            // Where the session could not connect, the parts that wait would only try again
            // one after the other: they say the same, and Ctrl+Enter asks again.
            if e.stage.is_connect() {
                for j in std::mem::take(&mut self.queue) {
                    self.parts[j.part.i()].fail(why.clone(), None, j.sql);
                }
            }
            let azure = self.server().is_some_and(|s| s.azure);
            let help = match e.code {
                Some(ErrorCode::Number(n)) => explain_refusal(n, &e.message, azure),
                _ => None,
            };
            self.parts[job.part.i()].fail(why, help, job.sql);
            return;
        }
        if summary.cancelled {
            return;
        }
        let plan = self.plan.filter(|_| job.part == PartKind::Plans).and_then(|row| self.plan_runs().into_iter().find(|p| p.row == row));
        let part = &mut self.parts[job.part.i()];
        let mut set = set.unwrap_or_else(|| ResultSet::new(Vec::new()));
        // The part's own line names it: the hint's title would say it twice, and with none
        // the chart makes one up from the columns, so it is empty. "Open as query" keeps it,
        // in the text. The load's line also says what its columns measure, which leaves the
        // title's room to them.
        if let Some(render) = Hints::new(engine, &job.sql).and_then(|h| h.read(0..job.sql.len())) {
            let mut render = Render { title: Some(String::new()), ..render };
            if job.part == PartKind::Load {
                render.y_title = Some(String::new());
            }
            set.set_render(Some(Arc::new(render)));
        }
        let origin = ResultOrigin {
            key: ResultKey { run, set: 0 },
            sql: job.sql.clone(),
            rerun: Some(job.sql.clone()),
            name: String::new(),
            source: None,
            range: None,
            profile: ProfileMark::Current,
            database: Some(self.of.name.clone()),
        };
        let mut view = ResultView::new(set, origin);
        view.sync_chart(TabChart::default(), false);
        (part.error, part.help) = (None, None);
        let before = part.answer.as_ref().map(|a| (a.ask, a.who));
        let at = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        part.answer = Some(Answer { view, query: job.query, ask: job.ask, who: job.who, at });
        self.answered = Some(now);
        match job.part {
            // The first list chooses its first query, unless one is chosen; the parts of one
            // chosen before ask once it is in.
            PartKind::List if self.chosen.is_none() => {
                if let Some(q) = self.list_queries().first().copied() {
                    self.chosen = Some(q);
                    self.ask_query_parts(false);
                }
            }
            // The plan chosen stays chosen, in whatever row it is now.
            PartKind::Plans => {
                self.plan = plan.and_then(|p| self.plan_runs().into_iter().find(|r| (r.plan, &r.replica) == (p.plan, &p.replica)).map(|r| r.row))
            }
            PartKind::Waits => self.waits_at = 0,
            // Another question of Who's has columns of its own.
            PartKind::Who if before.is_some_and(|(_, who)| who != job.who) => self.who = TableState::sideways(),
            _ => {}
        }
        // A list for another question has its rows elsewhere; the same one asked again leaves
        // it where it was scrolled.
        if job.part == PartKind::List && before.is_none_or(|(ask, _)| ask != job.ask) {
            self.list_follow = true;
        }
    }

    // What it shows -----------------------------------------------------------------------

    /// The list's queries in the server's order.
    pub fn list_queries(&self) -> Vec<i64> {
        let Some(a) = &self.part(PartKind::List).answer else { return Vec::new() };
        let set = &a.view.set;
        let Some(col) = column(set, "query_id") else { return Vec::new() };
        (0..set.rows()).filter_map(|row| number(set, row, col).map(|v| v as i64)).collect()
    }

    /// Whether the chosen query is among the list's.
    pub fn chosen_listed(&self) -> bool {
        self.chosen.is_some_and(|q| self.list_queries().contains(&q))
    }

    /// What the query's header says where the list does not have it: that it did not run in the
    /// hours picked only where the list would have it if it had. A full list has only those with
    /// the most, the list by waits only those that waited, and some are never in it, which a
    /// query is not that an earlier list had.
    pub fn not_listed(&self) -> Option<&'static str> {
        let a = self.part(PartKind::List).answer.as_ref()?;
        if self.chosen_listed() {
            return None;
        }
        let all_there = self.list_queries().len() < page::LIST_MOST && a.ask.measure != Measure::Waits;
        let ran_none = a.ask.window.is_some() && all_there && self.chosen_text().is_some();
        Some(if ran_none { "not in these hours" } else { "not in the list" })
    }

    /// The list's row of the chosen query, as the result has it.
    pub fn chosen_row(&self) -> Option<u64> {
        let q = self.chosen?;
        let a = self.part(PartKind::List).answer.as_ref()?;
        let col = column(&a.view.set, "query_id")?;
        (0..a.view.set.rows()).find(|&row| number(&a.view.set, row, col) == Some(q as f64))
    }

    /// The plans of the chosen query as Plans has them: id, and its row.
    pub fn plan_rows(&self) -> Vec<(i64, u64)> {
        let Some(a) = self.part(PartKind::Plans).answer.as_ref().filter(|a| a.query == self.chosen) else { return Vec::new() };
        let set = &a.view.set;
        let Some(col) = column(set, "plan_id") else { return Vec::new() };
        (0..set.rows()).filter_map(|row| Some((number(set, row, col)? as i64, row))).collect()
    }

    /// The chosen query's plans with what a run takes with each, a row for each replica where
    /// they are told apart.
    fn plan_runs(&self) -> Vec<PlanRun> {
        let Some(a) = self.current(PartKind::Plans) else { return Vec::new() };
        let set = &a.view.set;
        let at = |name: &str| column(set, name);
        let (query, replica) = (at("query_id"), at("replica"));
        let averages = |hours: Option<usize>, ever: Option<usize>| {
            let of = |c: Option<usize>, row| c.and_then(|c| number(set, row, c));
            move |row: u64| Averages { hours: of(hours, row), ever: of(ever, row) }
        };
        let amount = averages(at(a.ask.measure.history_column()), at("avg_ever"));
        let took = averages(at(Measure::Duration.history_column()), at("avg_ms_ever"));
        let run = |(plan, row): (i64, u64)| PlanRun {
            plan,
            query: query.and_then(|c| number(set, row, c)).map(|q| q as i64).or(a.query).unwrap_or_default(),
            row,
            replica: replica.map(|c| text(set, row, c)).unwrap_or_default(),
            forced: self.plan_forced(row),
            amount: amount(row),
            took: (a.ask.measure != Measure::Duration).then(|| took(row)),
        };
        self.plan_rows().into_iter().map(run).collect()
    }

    /// The plan Plans shows as its steps, and its row: the row chosen, else the one that ran
    /// last.
    pub fn shown_plan(&self) -> Option<(i64, u64)> {
        let rows = self.plan_rows();
        if let Some(p) = self.plan
            && let Some(found) = rows.iter().find(|(_, row)| *row == p)
        {
            return Some(*found);
        }
        let a = self.part(PartKind::Plans).answer.as_ref()?;
        let col = column(&a.view.set, "last_run");
        let last = |row: u64| col.map(|c| text(&a.view.set, row, c)).unwrap_or_default();
        rows.into_iter().max_by(|x, y| last(x.1).cmp(&last(y.1)))
    }

    /// Row `row` of Plans' answer chosen there.
    pub fn choose_plan(&mut self, row: u64) {
        self.plan = Some(row);
    }

    /// The plan `by` rows further down Plans as it shows, chosen. Whether there is another.
    pub fn step_plan(&mut self, by: isize) -> bool {
        if self.part(PartKind::Plans).error.is_some() {
            return false;
        }
        let rows = self.plans_table().keys(&self.plans);
        let at = self.shown_plan().and_then(|(_, row)| rows.iter().position(|&k| k == row as i64));
        let to = at.map_or(0, |i| i.saturating_add_signed(by)).min(rows.len().saturating_sub(1));
        match rows.get(to) {
            Some(&row) if rows.len() > 1 => {
                self.plan = Some(row as u64);
                true
            }
            _ => false,
        }
    }

    /// What the line over the plan's steps offers. The plan chosen in Plans; where none is, the
    /// one forced already, or the one with which a run takes the least, where that is clearly
    /// less than with the one that ran last: after a change to a slower plan, forcing the slower
    /// one is what nobody is after. One that saves CPU or reads but takes clearly longer is not
    /// offered. A plan is compared with those of its own replica and of its own query. None while
    /// Plans says why it failed: the plans it had do not show.
    pub fn force_offer(&self) -> Option<ForceOffer> {
        if self.part(PartKind::Plans).error.is_some() {
            return None;
        }
        let (_, shown) = self.shown_plan()?;
        let runs = self.plan_runs();
        let last = runs.iter().find(|p| p.row == shown)?;
        let others = || runs.iter().filter(|p| p.row != last.row && p.replica == last.replica && p.query == last.query);
        let took = |p: &PlanRun, than: &PlanRun| compared(p.took?, than.took?).map(|(ratio, _)| ratio);
        let offer = |p: &PlanRun, against: Option<(&PlanRun, f64, bool)>| ForceOffer {
            plan: p.plan,
            row: p.row,
            query: p.query,
            replica: if runs.iter().any(|q| q.replica != p.replica) { p.replica.clone() } else { String::new() },
            forced: p.forced,
            against: against.map(|(other, ratio, _)| (other.plan, ratio)),
            ever: against.is_some_and(|(_, _, ever)| ever),
            took: against.and_then(|(other, ..)| took(p, other)),
        };
        if last.forced {
            return Some(offer(last, None));
        }
        if self.plan.is_none()
            && let Some(forced) = others().find(|p| p.forced)
        {
            return Some(offer(forced, None));
        }
        // The one of `plans` with which a run takes the least against the one shown, and how many
        // times as much that one takes. What the hours show goes before what all that is recorded
        // does: a plan from last month says less about now. That decides only where the hours
        // have none that is clearly better.
        let best = |plans: &mut dyn Iterator<Item = &'_ PlanRun>| {
            let ratios = plans.filter_map(|p| compared(last.amount, p.amount).map(|(ratio, ever)| (p.row, ratio, ever)));
            let rank = |&(_, ratio, ever): &(u64, f64, bool)| (ratio >= CLEARLY, !ever);
            let (row, ratio, ever) = ratios.max_by(|a, b| rank(a).cmp(&rank(b)).then(a.1.total_cmp(&b.1)))?;
            Some((runs.iter().find(|p| p.row == row)?, ratio, ever))
        };
        if self.plan.is_none() {
            let longer = |p: &PlanRun| took(p, last).is_some_and(|t| t >= CLEARLY);
            if let Some((p, ratio, ever)) = best(&mut others().filter(|p| !longer(p))).filter(|b| b.1 >= CLEARLY) {
                return Some(offer(p, Some((last, ratio, ever))));
            }
        }
        // Against the best of the others, by how much a run takes with that one.
        Some(offer(last, best(&mut others()).map(|(p, ratio, ever)| (p, 1.0 / ratio, ever))))
    }

    /// The script that does what `offer` says.
    pub fn force_script(&self, offer: &ForceOffer) -> Script {
        let (query, plan, replica) = (offer.query, offer.plan, self.plan_replica(offer.row));
        if offer.forced { Script::StopForcing { query, plan, replica } } else { Script::Force { query, plan, replica } }
    }

    /// The chart's x of time `secs` (seconds since 1970, UTC) on the load's time axis.
    pub fn x_of(&self, secs: i64) -> Option<f64> {
        let a = self.part(PartKind::Load).answer.as_ref()?;
        let XScale::Time { base } = a.view.chart.widget().data().x else { return None };
        Some((secs.saturating_mul(TICKS_PER_SECOND) + UNIX_EPOCH_TICKS - base) as f64)
    }

    /// Hours picked on the load from x `from` to `to`, as the chart reports a drag: the list asks
    /// for them. The chart knows how long its columns are from how far apart they stand; one of a
    /// single column does not, so there the hours cover at least the column the range has: 2, 6
    /// or 24 hours, or the hour an interval of the store's is unless somebody changed it.
    pub fn pick(&mut self, from: f64, to: f64) {
        let (Some(a), Some(b)) = (self.secs_of(from), self.secs_of(to)) else { return };
        self.set_window(Some(picked(a, b, self.ask.span, self.single_column())));
    }

    /// [`StorePage::pick`] with the keys, column by column: the hours show at once, and are asked
    /// for once they have rested for [`CHOICE_REST`].
    pub fn pick_resting(&mut self, from: f64, to: f64, now: Instant) {
        let (Some(a), Some(b)) = (self.secs_of(from), self.secs_of(to)) else { return };
        let window = Some(picked(a, b, self.ask.span, self.single_column()));
        if window != self.ask.window {
            self.ask.window = window;
            self.hours_due = Some(now + CHOICE_REST);
        }
    }

    /// Whether the load has one column only.
    fn single_column(&self) -> bool {
        let Some(a) = &self.part(PartKind::Load).answer else { return true };
        let mut xs = a.view.chart.widget().data().series.iter().flat_map(|s| s.xs.iter().copied());
        let Some(first) = xs.next() else { return true };
        xs.all(|x| x == first)
    }

    /// The time (seconds since 1970, UTC) of x `x` on the load's time axis.
    pub fn secs_of(&self, x: f64) -> Option<i64> {
        let a = self.part(PartKind::Load).answer.as_ref()?;
        let XScale::Time { base } = a.view.chart.widget().data().x else { return None };
        let ticks = base + x.round() as i64;
        Some((ticks - UNIX_EPOCH_TICKS).div_euclid(TICKS_PER_SECOND))
    }

    /// Part `k`'s answer, unless it is about the query chosen before.
    fn current(&self, k: PartKind) -> Option<&Answer> {
        self.part(k).answer.as_ref().filter(|a| a.query.is_none() || a.query == self.chosen)
    }

    /// The text of part `k`'s statement, for "Open as query": the one that failed where the part
    /// says so, the one of its answer, else the one it would ask now.
    pub fn part_text(&self, k: PartKind) -> Option<String> {
        if let Part { error: Some(_), failed: Some(sql), .. } = self.part(k) {
            return Some(sql.clone());
        }
        if let Some(a) = self.current(k) {
            return Some(a.view.sql.clone());
        }
        self.job(k).map(|j| j.sql)
    }

    /// The query's plans as Plans has them are as many.
    pub fn plan_count(&self) -> usize {
        let mut plans: Vec<i64> = self.plan_rows().into_iter().map(|(plan, _)| plan).collect();
        plans.sort_unstable();
        plans.dedup();
        plans.len()
    }

    /// The name of the tab "Open as query" opens part `k` in.
    pub fn part_name(&self, k: PartKind) -> String {
        let query = self.chosen.unwrap_or_default();
        match k {
            PartKind::Load => format!("{}: load", self.of.name),
            PartKind::List => format!("{}: queries", self.of.name),
            PartKind::History => OneQuery::History.tab_name(query),
            PartKind::Plans => OneQuery::Plans.tab_name(query),
            PartKind::Waits => format!("Query {query}: waits"),
            PartKind::Who => self.current(k).and_then(|a| a.who).map_or_else(|| format!("Query {query}: who"), |w| w.tab_name(query)),
        }
    }

    /// Table `t` as it shows, and what it keeps between frames.
    pub fn table(&self, t: PageTable) -> (Rows, &TableState) {
        match t {
            PageTable::List => (self.list_rows(self.layout.tight), &self.list),
            PageTable::Plans => (self.plans_table(), &self.plans),
            PageTable::Who => (self.who_rows(), &self.who),
        }
    }

    pub fn table_state(&mut self, t: PageTable) -> &mut TableState {
        match t {
            PageTable::List => &mut self.list,
            PageTable::Plans => &mut self.plans,
            PageTable::Who => &mut self.who,
        }
    }

    /// Where the last frame drew table `t`.
    pub fn table_hits(&self, t: PageTable) -> &table::TableHits {
        match t {
            PageTable::List => &self.layout.list,
            PageTable::Plans => &self.layout.plans,
            PageTable::Who => &self.layout.who_table,
        }
    }

    /// The table of the part with the keyboard, if it has one that can be sorted.
    pub fn focused_table(&self) -> Option<PageTable> {
        let t = match (self.part_focus, self.pane) {
            (PagePart::List, _) => PageTable::List,
            (PagePart::Query, Pane::Plans) => PageTable::Plans,
            (PagePart::Query, Pane::Who) => PageTable::Who,
            _ => return None,
        };
        (!self.table(t).0.rows.is_empty()).then_some(t)
    }

    /// A click on the head of column `col` of table `t` as it shows.
    pub fn sort(&mut self, t: PageTable, col: usize) {
        let rows = self.table(t).0;
        self.table_state(t).sort_by(&rows, col);
    }

    /// The waits scrolled by `d` pixels, down where positive. Whether they moved.
    pub fn scroll_waits(&mut self, d: i32) -> bool {
        let to = self.waits_at.saturating_add(d).clamp(0, self.waits_most);
        std::mem::replace(&mut self.waits_at, to) != to
    }

    /// Whether a part's answer has work on a thread (a chart being made) that a poll takes in.
    pub fn view_work(&self) -> bool {
        self.parts.iter().any(|p| p.answer.as_ref().is_some_and(|a| a.view.view_work().is_some()))
    }

    /// The parts that show and have something to draw, for polling their charts.
    pub fn views_mut(&mut self) -> impl Iterator<Item = &mut ResultView> {
        self.parts.iter_mut().filter_map(|p| p.answer.as_mut().map(|a| &mut a.view))
    }
}

impl StorePage {
    /// The pointer's shape at (x, y): a hand over what a click does, a chart's over a chart, the
    /// text cursor over the plan's steps and the query's text, which can be selected, also while
    /// a selection is dragged.
    pub fn cursor_icon(&self, x: f64, y: f64) -> kvero_ui::window::CursorIcon {
        use kvero_ui::window::CursorIcon;
        if self.viewer_drag {
            return CursorIcon::Text;
        }
        match self.layout.hit(x, y, self.pane) {
            Some(PageHit::Chart(k)) => self.part(k).answer.as_ref().map_or(CursorIcon::Default, |a| a.view.chart.cursor_icon(x, y)),
            Some(PageHit::Viewer | PageHit::Text) => {
                let switch = self.shown_viewer().is_some_and(|v| v.switch_button().contains(x, y));
                if switch { CursorIcon::Pointer } else { CursorIcon::Text }
            }
            Some(
                PageHit::List | PageHit::WhoRow | PageHit::Bar(..) | PageHit::Waits | PageHit::WaitsBar | PageHit::Chip | PageHit::Title | PageHit::Trouble,
            )
            | None => CursorIcon::Default,
            Some(_) => CursorIcon::Pointer,
        }
    }
}

/// From this many times as much on, a run takes clearly more with one plan than with another:
/// less can be the hours they ran in.
const CLEARLY: f64 = 1.5;

/// An average of nothing against less than this (milliseconds, or pages) is about the same: the
/// statement rounds averages, and so little is no reason to force a plan.
const SLIGHT: f64 = 0.2;

/// How many times as much `a` is as `b`; infinite where `b` is nothing.
fn times(a: f64, b: f64) -> f64 {
    if a.min(b) <= 0.0 && (a - b).abs() < SLIGHT {
        1.0
    } else if b <= 0.0 {
        f64::INFINITY
    } else {
        a / b
    }
}

/// How many times as much a run takes with a plan of `a` as with one of `b`: in the hours Plans is
/// of where both ran in them, else over all that is kept (then true). `None` where that is not
/// known, and where all that is kept says one is clearly better but what they take now does not:
/// the numbers of long ago are not today's.
fn compared(a: Averages, b: Averages) -> Option<(f64, bool)> {
    if let (Some(a), Some(b)) = (a.hours, b.hours) {
        return Some((times(a, b), false));
    }
    let ever = times(a.ever?, b.ever?);
    let now = times(a.hours.or(a.ever)?, b.hours.or(b.ever)?);
    let way = |ratio: f64| i32::from(ratio >= CLEARLY) - i32::from(ratio * CLEARLY <= 1.0);
    (way(ever) == 0 || way(ever) == way(now)).then_some((ever, true))
}

/// The columns of `part`'s answer: those of a chart by what they are called on its axes and its
/// legend, where the server's names are names in a statement (`avg_cpu_ms`). They keep their
/// places, by which they are read.
fn named(mut columns: Vec<Column>, part: PartKind, m: Measure) -> Vec<Column> {
    let names = match (part, m) {
        (PartKind::Load, Measure::Duration) => ["Time (UTC)", "Query", "Duration"],
        (PartKind::Load, Measure::Cpu) => ["Time (UTC)", "Query", "CPU time"],
        (PartKind::Load, Measure::Reads) => ["Time (UTC)", "Query", "Pages read"],
        (PartKind::Load, Measure::Waits) => ["Time (UTC)", "Query", "Waited"],
        (PartKind::History, Measure::Duration) => ["Time (UTC)", "Plan", "Average duration"],
        (PartKind::History, Measure::Cpu) => ["Time (UTC)", "Plan", "Average CPU time"],
        (PartKind::History, Measure::Reads) => ["Time (UTC)", "Plan", "Average pages read"],
        (PartKind::History, Measure::Waits) => ["Time (UTC)", "Plan", "Average wait"],
        _ => return columns,
    };
    if columns.len() == names.len() {
        for (c, name) in columns.iter_mut().zip(names) {
            c.name = name.to_string();
        }
    }
    columns
}

/// How long `span` is, in seconds.
fn span_secs(span: Span) -> i64 {
    i64::from(span.n) * if span.unit == Unit::Day { 86_400 } else { 3_600 }
}

/// The column of `set` named `name`, in any case.
pub(crate) fn column(set: &ResultSet, name: &str) -> Option<usize> {
    set.columns().iter().position(|c| c.name.eq_ignore_ascii_case(name))
}

/// Cell (`row`, `col`) of `set` as its plain text; empty for NULL.
pub(crate) fn text(set: &ResultSet, row: u64, col: usize) -> String {
    let mut out = String::new();
    if let Some(cell) = set.cell(row, col).filter(|c| !c.is_null()) {
        write_plain(cell, &mut out);
    }
    out
}

/// Cell (`row`, `col`) of `set` as a number, where it is one.
pub(crate) fn number(set: &ResultSet, row: u64, col: usize) -> Option<f64> {
    text(set, row, col).parse().ok()
}

/// The parts the page has, for the caller to walk.
pub fn parts() -> [PartKind; 6] {
    PartKind::ALL
}
