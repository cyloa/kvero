//! The time range of a tab on Azure Monitor Logs (PLAN-APPINSIGHTS section 3, "The time
//! range"): its list, opened from the box in the bar over the editor, from the range in the
//! status line or with Ctrl+Shift+D; what an item of the list does; the form behind "Custom…";
//! and a range an entry of the history brings, which the bar lights up for a moment. What the
//! bar, the list and the form look like is `time_range`'s.
//!
//! The same bar and list serve a statement over SQL Server's Query Store, whose range is no
//! setting of the tab but stands in the text: `query_store` reads and changes it there.

use std::time::{Duration, Instant};

use kvero_core::driver::{RunRange, TimeRange};
use kvero_core::query_store::InText;
use kvero_engine::TabId;
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::Host;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};

use crate::time_range::{self, BoxLook, RangeForm};

use super::menu::{MenuCmd, Scope, on_tab};
use super::pointer::StatusCmd;
use super::{AppState, Modal};

/// How long the bar's box stays lit after an entry of the history changed the range.
const LIT: Duration = Duration::from_secs(3);

/// Where the list was asked for, which decides where it hangs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListFrom {
    /// The box in the bar, or the key: under the box.
    Bar,
    /// The range in the status line: over it.
    Status,
}

impl AppState {
    /// The list of ranges for the active tab, hanging from the bar's box or from the status
    /// line's range, its current range ticked and lit: the presets (with the tab's own duration
    /// among them when it is none of them), "Set in query", and "Custom…", which opens the form
    /// for two times. A tab of another engine has none, and says so. While the query under the
    /// caret sets its own range (the bar says "Set in query" and why), the range chosen is the
    /// one ticked, and a pick changes it, for the queries that do not.
    pub(super) fn range_list(&mut self, from: ListFrom, now: Instant) {
        let t = self.tabs.active();
        let Some(current) = t.time_range() else {
            return match t.store_range_here() {
                Some(InText::Last(span)) => self.hang_ranges(AppState::store_ranges(span), from),
                Some(InText::Own) => self.note("This query sets its times itself: change them in its text", false, now),
                None => self.note("Only queries on Azure Monitor Logs, and those over a Query Store, have a time range", false, now),
            };
        };
        let item = |range: TimeRange| Entry::Item(MenuItem::new(&time_range::title(&range), "").checked(range == current), MenuCmd::TimeRange(range));
        let mut entries: Vec<Entry<MenuCmd>> = time_range::listed(current).into_iter().map(item).collect();
        entries.push(Entry::Separator);
        entries.push(item(TimeRange::Query));
        entries.push(Entry::Item(MenuItem::new("Custom…", "").checked(matches!(current, TimeRange::Between(_))), MenuCmd::CustomRange));
        self.hang_ranges(entries, from);
    }

    /// Shows `entries` as the list of ranges of the active tab, the ticked one lit, hanging from
    /// where it was asked for.
    fn hang_ranges(&mut self, entries: Vec<Entry<MenuCmd>>, from: ListFrom) {
        let tab = self.tabs.active().id();
        let ticked = entries.iter().position(|e| matches!(e, Entry::Item(it, _) if it.checked == Some(true)));
        let anchor = match from {
            ListFrom::Bar => Some(self.panes.layout.range_box),
            ListFrom::Status => self.status_range_rect(),
        };
        // Under the box, as wide as it, flipping over it where there is no room below; over the
        // status line's range, which has none.
        let b = anchor.filter(|r| !r.is_empty()).unwrap_or_else(|| Rect::new(self.panes.layout.editor.x, self.panes.layout.editor.y, 0, 0));
        let gap = (2.0 * self.scale).round() as i32;
        let mut menu = Menu::with_flip(on_tab(tab, entries), (b.x, b.bottom() + gap), (b.right(), b.y - gap));
        if from == ListFrom::Bar {
            menu = menu.min_width(b.w);
        }
        menu.set_hovered(ticked);
        self.menu = Some(menu);
    }

    /// Where the last frame drew the status line's range, if it did.
    fn status_range_rect(&self) -> Option<Rect> {
        let i = self.status.segments.iter().position(|s| s.action == Some(StatusCmd::TimeRange))?;
        self.status.rect(i).filter(|r| r.w > 0)
    }

    /// Whether the list of the tab that shows hangs from the bar's box now.
    fn range_list_open(&self) -> bool {
        let tab = Scope::Tab(self.tabs.active().id());
        let listed = |e: &Entry<_>| matches!(e, Entry::Item(_, (s, MenuCmd::CustomRange | MenuCmd::StoreRange(_))) if *s == tab);
        self.menu.as_ref().is_some_and(|m| m.entries().iter().any(listed))
    }

    /// Tab `tab` sends its runs with `range` from the next one on: an item of the list, the
    /// form's two times. The session keeps it. A tab of an engine without time ranges takes
    /// none.
    pub(super) fn pick_range(&mut self, tab: TabId, range: TimeRange) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        if t.time_range().is_none_or(|r| r == range) {
            return;
        }
        t.set_time_range(range);
        self.touched();
    }

    /// "Custom…": the form for two times, filled with the tab's range as it is.
    pub(super) fn open_custom_range(&mut self, host: &mut dyn Host, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        let Some(current) = t.time_range() else { return };
        let form = RangeForm::new(tab, &t.connection().name, current, self.wall());
        self.push_modal(host, Modal::Range(Box::new(form)));
    }

    /// The form's Set: the two times become the tab's range, unless they will not do, which
    /// the form says under them.
    pub(super) fn custom_range_chosen(&mut self, host: &mut dyn Host) {
        let Some(Modal::Range(f)) = self.modals.last_mut() else { return };
        let Some(range) = f.check() else { return f.focus_problem(host) };
        let tab = f.tab;
        self.pop_modal(host);
        self.pick_range(tab, TimeRange::Between(range));
    }

    /// A statement of the history went into tab `tab` (inserted, or in a new tab): the range
    /// it ran with, as chosen, becomes the tab's, and where that changes it the bar's box lights
    /// up for a moment and the status line says why. An entry without one (a SQL engine's, or
    /// one recorded before ranges were kept) changes nothing, nor does one in a tab that has no
    /// time range.
    pub(super) fn range_from_history(&mut self, tab: TabId, range: Option<RunRange>, now: Instant) {
        let Some(range) = range else { return };
        // A query sent with no range, as it filtered on its own time, did not use the tab's: the
        // list says "set in query", and the tab keeps the range it has. Unless "Set in query"
        // was what the tab had chosen.
        if range.sent.is_none() && range.chosen != TimeRange::Query {
            return;
        }
        let chosen = range.chosen;
        let Some(t) = self.tabs.get_mut(tab) else { return };
        if t.time_range().is_none_or(|r| r == chosen) {
            return;
        }
        t.set_time_range(chosen);
        self.touched();
        self.range_lit = Some((tab, now + LIT));
        self.note(format!("Time range: {}, as the statement ran", chosen.label()), false, now);
    }

    /// What the bar over the active tab's editor says, if it has one: the box's label, and why
    /// the query sets the range when it does ([`time_range::bar_text`]); or the range that stands
    /// in a statement over a Query Store.
    pub(super) fn range_bar_text(&self) -> Option<time_range::BarText> {
        let t = self.tabs.active();
        match t.time_range() {
            Some(range) => Some(time_range::bar_text(range, t.time_filter_here())),
            None => t.store_range_here().map(time_range::store_bar_text),
        }
    }

    /// How the box in the active tab's bar shows at `now`. It is lit only while the tab still
    /// has a range: one switched to a SQL engine meanwhile has no bar.
    pub(super) fn range_box_look(&self, now: Instant) -> BoxLook {
        let t = self.tabs.active();
        BoxLook {
            hovered: self.range_hover,
            open: self.range_list_open(),
            lit: t.time_range().is_some() && self.range_lit.is_some_and(|(tab, until)| tab == t.id() && now < until),
        }
    }

    /// The pointer moved to (x, y): whether it went onto the bar's box or off it, which draws
    /// it anew.
    pub(super) fn range_hover_at(&mut self, x: f64, y: f64) -> bool {
        let over = self.panes.layout.range_box.contains(x, y);
        std::mem::replace(&mut self.range_hover, over) != over
    }
}
