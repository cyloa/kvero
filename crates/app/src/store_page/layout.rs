//! Where the page draws what: its header with the range box, the measure and the hours picked;
//! the load's line and chart; the list's line and table; and the query, its text, its tabs and
//! the tab that shows. The page lays itself out as it draws ([`super::StorePage::draw`]), from
//! the room it has: under [`super::NARROW`] logical pixels the query goes under the list, under
//! [`super::TIGHT`] the list and the header leave out what they can. A press is placed by
//! [`PageLayout::hit`].

use kvero_core::query_store::page::Measure;
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::scrollbar::Scrollbar;

use super::table::TableHits;
use super::{Pane, PartKind};

/// Who's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhoAsk {
    /// "Running now": who runs it now, and who blocks whom.
    Now,
    /// "Sent it last": the open sessions whose last statement it was.
    Last,
    /// "Watch who runs it…".
    Watch,
    /// "Catch every run…".
    Catch,
    /// "What was caught".
    Caught,
}

impl WhoAsk {
    pub const ALL: [WhoAsk; 5] = [WhoAsk::Now, WhoAsk::Last, WhoAsk::Watch, WhoAsk::Catch, WhoAsk::Caught];

    pub fn label(self) -> &'static str {
        match self {
            WhoAsk::Now => "Running now",
            WhoAsk::Last => "Sent it last",
            WhoAsk::Watch => "Watch who runs it…",
            WhoAsk::Catch => "Catch every run…",
            WhoAsk::Caught => "What was caught",
        }
    }

    /// What it does, in a sentence: under the buttons while none was pressed, and their tooltip.
    pub fn does(self) -> &'static str {
        match self {
            WhoAsk::Now => "Who runs the query this moment, what they wait for, and who blocks whom.",
            WhoAsk::Last => "The open sessions whose last statement it was: a hint at who ran it a moment ago.",
            WhoAsk::Watch => "Looks once a second for up to an hour, and keeps who ran it in Local.",
            WhoAsk::Catch => "Writes the script of an event session on the server, which records each run with its login. You run it.",
            WhoAsk::Caught => "Reads what that event session has recorded so far, by login.",
        }
    }

    /// The button `by` further on, the first after the last.
    pub fn next(self, by: isize) -> WhoAsk {
        let n = WhoAsk::ALL.len() as isize;
        let at = WhoAsk::ALL.iter().position(|w| *w == self).unwrap_or(0) as isize;
        WhoAsk::ALL[(at + by).rem_euclid(n) as usize]
    }

    /// Whether it asks about this moment, or looks over a time.
    pub fn over_time(self) -> bool {
        matches!(self, WhoAsk::Watch | WhoAsk::Catch | WhoAsk::Caught)
    }
}

/// The page's tables: what a sort, a scrollbar and a row are of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTable {
    List,
    Plans,
    Who,
}

/// What is at a point of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageHit {
    /// "Query Store of shop", and the state beside it.
    Title,
    RangeBox,
    Measure(Measure),
    /// The hours picked: their chip, and its ✕.
    Chip,
    ChipClose,
    /// Asks for everything again.
    Refresh,
    /// The band that says why the store does not record, and the script in it that helps.
    Trouble,
    Fix,
    /// The load's line, which folds the chart.
    Fold,
    /// A part's ⋯, its menu with "Open as query"; the query's text has one too.
    More(PartKind),
    TextMore,
    /// A part's chart: the load or History.
    Chart(PartKind),
    /// A column's head in a table, and the bars at its right (`true`) and under it.
    Head(PageTable, usize),
    Bar(PageTable, bool),
    ListRow(i64),
    /// The list where it has no row.
    List,
    QueryText,
    OpenText,
    Pane(Pane),
    /// History's line about the plan that changed, which goes to Plans.
    PlanChange,
    PlanRow(i64),
    /// The chosen plan as its steps.
    Viewer,
    /// "Write the script that forces plan 7…", or the one that stops it.
    Force,
    /// The waits, and the bar at their right.
    Waits,
    WaitsBar,
    Who(WhoAsk),
    WhoRow,
    /// The query's text, all of it.
    Text,
}

/// The rects of the last frame, in physical pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageLayout {
    pub page: Rect,
    /// The query is under the list; and there is not even room for all of the list's columns.
    pub narrow: bool,
    pub tight: bool,
    pub header: Rect,
    pub title: Rect,
    pub range_box: Rect,
    pub measures: Vec<(Rect, Measure)>,
    pub chip: Rect,
    pub chip_close: Rect,
    pub refresh: Rect,
    /// The band under the header where the store does not record, and its link.
    pub trouble: Rect,
    pub fix: Rect,
    pub load_line: Rect,
    pub load_more: Rect,
    pub chart: Rect,
    pub list_line: Rect,
    pub list_more: Rect,
    pub list: TableHits,
    pub query: Rect,
    pub query_text: Rect,
    pub open_text: Rect,
    pub panes: Vec<(Rect, Pane)>,
    pub pane_more: Rect,
    /// The tab that shows, under the tabs.
    pub body: Rect,
    /// History's chart, and the line over it where the plan changed.
    pub pane_chart: Rect,
    pub plan_change: Rect,
    pub plans: TableHits,
    pub viewer: Rect,
    pub force: Rect,
    /// The bar at the right of the waits.
    pub waits_bar: Option<Scrollbar>,
    pub who: Vec<(Rect, WhoAsk)>,
    pub who_table: TableHits,
}

impl PageLayout {
    /// What is at (x, y): the buttons before the lines and parts they are on.
    pub fn hit(&self, x: f64, y: f64, pane: Pane) -> Option<PageHit> {
        if !self.page.contains(x, y) {
            return None;
        }
        if self.chip_close.contains(x, y) {
            return Some(PageHit::ChipClose);
        }
        if self.chip.contains(x, y) {
            return Some(PageHit::Chip);
        }
        if self.range_box.contains(x, y) {
            return Some(PageHit::RangeBox);
        }
        if self.refresh.contains(x, y) {
            return Some(PageHit::Refresh);
        }
        if self.fix.contains(x, y) {
            return Some(PageHit::Fix);
        }
        if self.trouble.contains(x, y) {
            return Some(PageHit::Trouble);
        }
        if let Some((_, m)) = self.measures.iter().find(|(r, _)| r.contains(x, y)) {
            return Some(PageHit::Measure(*m));
        }
        if self.title.contains(x, y) {
            return Some(PageHit::Title);
        }
        if self.load_more.contains(x, y) {
            return Some(PageHit::More(PartKind::Load));
        }
        if self.load_line.contains(x, y) {
            return Some(PageHit::Fold);
        }
        if self.chart.contains(x, y) {
            return Some(PageHit::Chart(PartKind::Load));
        }
        if self.list_more.contains(x, y) {
            return Some(PageHit::More(PartKind::List));
        }
        if self.list.rect.contains(x, y) {
            let in_table = table_hit(&self.list, PageTable::List, x, y);
            return Some(in_table.or_else(|| self.list.row_at(x, y).map(PageHit::ListRow)).unwrap_or(PageHit::List));
        }
        if self.open_text.contains(x, y) {
            return Some(PageHit::OpenText);
        }
        if self.query_text.contains(x, y) {
            return Some(PageHit::QueryText);
        }
        if self.pane_more.contains(x, y) {
            return Some(pane.part().map_or(PageHit::TextMore, PageHit::More));
        }
        if let Some((_, p)) = self.panes.iter().find(|(r, _)| r.contains(x, y)) {
            return Some(PageHit::Pane(*p));
        }
        if !self.body.contains(x, y) {
            return None;
        }
        match pane {
            Pane::History if self.plan_change.contains(x, y) => Some(PageHit::PlanChange),
            Pane::History if self.pane_chart.contains(x, y) => Some(PageHit::Chart(PartKind::History)),
            Pane::History => None,
            Pane::Plans => {
                if self.force.contains(x, y) {
                    return Some(PageHit::Force);
                }
                if self.viewer.contains(x, y) {
                    return Some(PageHit::Viewer);
                }
                table_hit(&self.plans, PageTable::Plans, x, y).or_else(|| self.plans.row_at(x, y).map(PageHit::PlanRow))
            }
            Pane::Waits if self.waits_bar.is_some_and(|b| b.contains(x, y)) => Some(PageHit::WaitsBar),
            Pane::Waits => Some(PageHit::Waits),
            Pane::Who => {
                if let Some((_, w)) = self.who.iter().find(|(r, _)| r.contains(x, y)) {
                    return Some(PageHit::Who(*w));
                }
                table_hit(&self.who_table, PageTable::Who, x, y).or_else(|| self.who_table.rect.contains(x, y).then_some(PageHit::WhoRow))
            }
            Pane::Text => self.viewer.contains(x, y).then_some(PageHit::Text),
        }
    }
}

/// The bar or the head at (x, y) of table `of`, drawn as `t` says.
fn table_hit(t: &TableHits, of: PageTable, x: f64, y: f64) -> Option<PageHit> {
    if t.rows_bar.is_some_and(|b| b.contains(x, y)) {
        return Some(PageHit::Bar(of, true));
    }
    if t.bar.is_some_and(|b| b.contains(x, y)) {
        return Some(PageHit::Bar(of, false));
    }
    t.head_at(x, y).map(|col| PageHit::Head(of, col))
}
