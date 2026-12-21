//! Where the page draws what: its header with the range box, the measure and the hours picked;
//! the load's line and chart; the list's line and table; and the query, its text, its tabs and
//! the tab that shows. The page lays itself out as it draws ([`super::StorePage::draw`]), from
//! the room it has: under [`super::NARROW`] logical pixels the query goes under the list. A press
//! is placed by [`PageLayout::hit`].

use kvero_core::query_store::page::Measure;
use kvero_ui::canvas::Rect;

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
}

/// What is at a point of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageHit {
    RangeBox,
    Measure(Measure),
    /// The hours picked: their chip, and its ✕.
    Chip,
    ChipClose,
    /// The load's line, which folds the chart.
    Fold,
    /// A part's ⋯, its menu with "Open as query".
    More(PartKind),
    /// A part's chart: the load, History or Waits.
    Chart(PartKind),
    ListHead(usize),
    ListRow(i64),
    /// The list where it has no row.
    List,
    QueryText,
    OpenText,
    Pane(Pane),
    PlansHead(usize),
    PlanRow(i64),
    /// The chosen plan as its steps.
    Viewer,
    /// "Force plan 9…" or "Stop forcing plan 9…".
    Force,
    Who(WhoAsk),
    WhoHead(usize),
    /// The bar under Who's answer, which scrolls it sideways.
    WhoBar,
    WhoRow,
}

/// The rects of the last frame, in physical pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageLayout {
    pub page: Rect,
    pub narrow: bool,
    pub header: Rect,
    pub range_box: Rect,
    pub measures: Vec<(Rect, Measure)>,
    pub chip: Rect,
    pub chip_close: Rect,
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
    /// History's or Waits' chart.
    pub pane_chart: Rect,
    pub plans: TableHits,
    pub viewer: Rect,
    pub force: Rect,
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
        if let Some((_, m)) = self.measures.iter().find(|(r, _)| r.contains(x, y)) {
            return Some(PageHit::Measure(*m));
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
            if let Some(col) = self.list.head_at(x, y) {
                return Some(PageHit::ListHead(col));
            }
            return Some(self.list.row_at(x, y).map_or(PageHit::List, PageHit::ListRow));
        }
        if self.query_text.contains(x, y) {
            return Some(PageHit::QueryText);
        }
        if self.open_text.contains(x, y) {
            return Some(PageHit::OpenText);
        }
        if self.pane_more.contains(x, y) {
            return Some(PageHit::More(pane.part()));
        }
        if let Some((_, p)) = self.panes.iter().find(|(r, _)| r.contains(x, y)) {
            return Some(PageHit::Pane(*p));
        }
        if !self.body.contains(x, y) {
            return None;
        }
        match pane {
            Pane::History | Pane::Waits if self.pane_chart.contains(x, y) => Some(PageHit::Chart(pane.part())),
            Pane::Plans => {
                if self.force.contains(x, y) {
                    return Some(PageHit::Force);
                }
                if self.viewer.contains(x, y) {
                    return Some(PageHit::Viewer);
                }
                if let Some(col) = self.plans.head_at(x, y) {
                    return Some(PageHit::PlansHead(col));
                }
                self.plans.row_at(x, y).map(PageHit::PlanRow)
            }
            Pane::Who => {
                if let Some((_, w)) = self.who.iter().find(|(r, _)| r.contains(x, y)) {
                    return Some(PageHit::Who(*w));
                }
                if self.who_table.bar.is_some_and(|b| b.contains(x, y)) {
                    return Some(PageHit::WhoBar);
                }
                if let Some(col) = self.who_table.head_at(x, y) {
                    return Some(PageHit::WhoHead(col));
                }
                self.who_table.rect.contains(x, y).then_some(PageHit::WhoRow)
            }
            _ => None,
        }
    }
}
