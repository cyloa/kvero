//! A result's sort and filter, and the view of its rows the grid shows for them. A sort or a
//! filter asked for while the result is paused waits until every row is here; a large result's
//! view is made on a thread of its own, and a filter typed into it waits for a pause in the
//! typing. What is in force, what is under way and what waits are kept together here, so that
//! whether the view is current, being made, waiting for rows or stale is read in one place, and
//! the result kept from the run before ([`super::StaleResult`]) stops all of it with one call.
//!
//! The filter's text is its field's ([`super::ResultView::filter`]): each step that needs it is
//! given the text as typed then, with the result's rows.

use std::time::{Duration, Instant};

use kvero_core::result::ResultSet;
use kvero_core::result::view::{self, ViewSpec};

use super::BACKGROUND_ROWS;
use crate::latest::{Latest, Threads};

/// What a sort or filter asked for does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The view follows it: at once, or on its thread for a large result.
    Now,
    /// More rows can still come (the result is paused), so it waits until every row is here
    /// ([`ViewState::settle`]). `first` when nothing waited before, so the user is asked once.
    Waits { first: bool },
}

/// How long the typing pauses before the filter of a large result runs.
pub const FILTER_DELAY: Duration = Duration::from_millis(150);

/// What waits for a paused result to be loaded in full ("Load the rest"). The view is made once
/// every row is here, with the filter as its field has it then and the last header click, so a
/// filter typed after a click does not lose the click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    /// The filter as typed; no header was clicked meanwhile.
    Filter,
    /// The header of this column was clicked last: its sort, with the filter as typed.
    Sort(usize),
}

/// A sort or filter of a large result to make on a thread: the result (a copy, which shares its
/// rows), what to make, and the view made before, whose work it may reuse.
struct ViewAsk {
    set: ResultSet,
    spec: ViewSpec,
    earlier: Option<view::View>,
}

/// The threads that make a large result's views, one for each ask: a newer sort or filter stops
/// the one under way, as does dropping the result (closing the tab, a new run). Its answer is the
/// view, with the sort it was asked for.
fn view_threads() -> Latest<ViewAsk, (Option<(usize, bool)>, view::View)> {
    Latest::new("result view", Threads::EachAsk, |a: ViewAsk, still_wanted: &dyn Fn() -> bool| {
        let cancelled = || !still_wanted();
        view::build(&a.set, &a.spec, a.earlier.as_ref(), &cancelled).ok().map(|made| (a.spec.sort, made))
    })
}

/// A result's sort and filter as asked for, the view the grid shows for them, and what is under
/// way or waits to bring the view up to them (see the module).
pub struct ViewState {
    /// The column sorted by, and whether descending, as asked for: the view follows it
    /// ([`ViewState::rebuild`]).
    sort: Option<(usize, bool)>,
    /// The view the grid shows: display row to result row, and the sort and filter it was made
    /// for, which a large result's thread may not have caught up with yet.
    view: view::View,
    /// How many views were made: the grid forgets the cells it formatted when a new one shows.
    made: u64,
    /// What waits for the rest of a paused result.
    waiting: Option<Waiting>,
    /// The sort or filter of a large result under way on its thread.
    job: Latest<ViewAsk, (Option<(usize, bool)>, view::View)>,
    /// When the filter typed into a large result is to run (typing paused).
    filter_due: Option<Instant>,
    /// The view was sorted by a column whose order changed since ([`ViewState::order_changed`]):
    /// nothing it did is reused until the next view is made.
    stale: bool,
}

impl Default for ViewState {
    fn default() -> ViewState {
        ViewState { sort: None, view: view::View::default(), made: 0, waiting: None, job: view_threads(), filter_due: None, stale: false }
    }
}

impl ViewState {
    /// The column sorted by, and whether descending, as last asked for.
    pub fn sort(&self) -> Option<(usize, bool)> {
        self.sort
    }

    /// The sort and filter the view that shows was made for.
    pub fn made_for(&self) -> &ViewSpec {
        self.view.spec()
    }

    /// Display row to result row, or None when the grid shows every row in the result's order.
    pub fn order(&self) -> Option<&[u32]> {
        self.view.order()
    }

    /// How many views were made so far: a new one asks the grid to format its cells again.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// The rows the grid shows of a result of `rows`: all, or the view's.
    pub fn shown_rows(&self, rows: u64) -> u64 {
        self.order().map_or(rows, |o| o.len() as u64)
    }

    /// The result row shown at display row `display`, of a result of `rows`.
    pub fn row_at(&self, display: u64, rows: u64) -> Option<u64> {
        row_at(self.order(), display, rows)
    }

    /// The display row that shows result row `row`; None when the filter leaves it out.
    pub fn display_of(&self, row: u64) -> Option<u64> {
        match self.order() {
            Some(order) => order.iter().position(|&r| u64::from(r) == row).map(|d| d as u64),
            None => Some(row),
        }
    }

    /// A header click: sorted ascending, then descending, then back to the result's order. A
    /// paused result keeps the click until every row is here.
    pub fn cycle_sort(&mut self, set: &ResultSet, filter: &str, col: usize) -> Asked {
        if !set.is_settled() {
            let first = self.waiting.is_none();
            self.waiting = Some(Waiting::Sort(col));
            return Asked::Waits { first };
        }
        self.sort = match self.sort {
            Some((c, false)) if c == col => Some((col, true)),
            Some((c, true)) if c == col => None,
            _ => Some((col, false)),
        };
        self.rebuild(set, filter);
        Asked::Now
    }

    /// The filter changed (typing): the view follows, if the result is loaded in full; a paused
    /// one keeps it until then. A large one waits for a pause in the typing first.
    pub fn filter_changed(&mut self, set: &ResultSet, filter: &str, now: Instant) -> Asked {
        if !set.is_settled() {
            let first = self.waiting.is_none();
            self.waiting.get_or_insert(Waiting::Filter);
            return Asked::Waits { first };
        }
        if set.rows() >= BACKGROUND_ROWS && !filter.is_empty() {
            self.filter_due = Some(now + FILTER_DELAY);
            return Asked::Now;
        }
        self.rebuild(set, filter);
        Asked::Now
    }

    /// Once every row is here, does what waited for them: the last header click, then the view
    /// for it and the filter as typed. Whether something waited and was done.
    pub fn settle(&mut self, set: &ResultSet, filter: &str) -> bool {
        if !set.is_settled() {
            return false;
        }
        let Some(waited) = self.waiting.take() else { return false };
        match waited {
            // The click's sort makes the view, with the filter as typed.
            Waiting::Sort(col) => {
                self.cycle_sort(set, filter, col);
            }
            Waiting::Filter => self.rebuild(set, filter),
        }
        true
    }

    /// "Load the rest" was declined: the sort or filter that waited for it is given up.
    pub fn give_up_waiting(&mut self) {
        self.waiting = None;
    }

    /// The order of the column sorted by changed (the schema told an enum's): the view is made
    /// again by it, reusing nothing of the one sorted as text.
    pub fn order_changed(&mut self, set: &ResultSet, filter: &str) {
        self.stale = true;
        self.rebuild(set, filter);
    }

    /// Everything under way and waiting stops: a sort or filter on its thread, a filter waiting
    /// for the typing to pause, and one waiting for the rest of a paused result. The view as it
    /// is stays.
    pub fn stop(&mut self) {
        self.job.forget();
        self.filter_due = None;
        self.waiting = None;
    }

    /// Makes the view again after the sort or the filter changed: at once for a small result,
    /// on a thread for a large one (the grid shows the old view until it is done).
    pub fn rebuild(&mut self, set: &ResultSet, filter: &str) {
        let spec = ViewSpec { sort: self.sort, filter: filter.to_string() };
        if spec.is_empty() {
            self.show(view::View::default());
            self.job.forget();
            self.filter_due = None;
            return;
        }
        if !set.is_settled() {
            return;
        }
        self.filter_due = None;
        let earlier = (!self.stale).then(|| self.view.clone());
        if set.rows() >= BACKGROUND_ROWS {
            return self.start_job(set, spec, earlier);
        }
        if let Ok(made) = view::build(set, &spec, earlier.as_ref(), &|| false) {
            self.show(made);
        }
    }

    /// `made` is the view the grid shows from now.
    fn show(&mut self, made: view::View) {
        self.view = made;
        self.stale = false;
        self.made += 1;
    }

    /// Sorts and filters a large result on a thread of its own. One runs at a time: asked again
    /// meanwhile, the one under way is stopped and a new one starts for what is wanted now. The
    /// grid keeps the view it has until then, which matches the sort and filter it was made for.
    /// Without a thread, the view is made here.
    fn start_job(&mut self, set: &ResultSet, spec: ViewSpec, earlier: Option<view::View>) {
        let here = (spec.clone(), earlier.clone());
        if !self.job.ask(ViewAsk { set: set.clone(), spec, earlier })
            && let Ok(made) = view::build(set, &here.0, here.1.as_ref(), &|| false)
        {
            self.show(made);
        }
    }

    /// Whether a view is being made on its thread, or a filter waits for the typing to pause.
    pub fn busy(&self) -> bool {
        self.job.waiting() || self.filter_due.is_some()
    }

    /// Takes in a view made on a thread, and starts what waited for it: another job, or the
    /// filter once typing paused. Whether the grid shows differently.
    pub fn poll(&mut self, set: &ResultSet, filter: &str, now: Instant) -> bool {
        let mut changed = false;
        let was = self.job.waiting();
        let made = self.job.take();
        // The job ended, with its view or without one (it was stopped, or failed).
        if was && !self.job.waiting() {
            // A view for another sort is of no use; one for an older filter shows until the
            // filter as typed now is done.
            if let Some((_, made)) = made.filter(|(sort, _)| *sort == self.sort) {
                // A job started before an order changed was stopped then; this one is newer.
                self.show(made);
                changed = true;
            }
            let behind = self.view.spec().filter != filter && self.filter_due.is_none();
            if behind {
                self.rebuild(set, filter);
            }
        }
        if self.filter_due.is_some_and(|d| d <= now) {
            self.filter_due = None;
            self.rebuild(set, filter);
            changed = true;
        }
        changed
    }

    /// What is being done to the view, for the status bar: sorting or filtering on its thread
    /// (or a filter waiting for the typing to pause); None when nothing is.
    pub fn work(&self) -> Option<&'static str> {
        if !self.busy() {
            return None;
        }
        Some(if self.sort.is_some() && (self.view.spec().sort != self.sort || self.stale) { "sorting…" } else { "filtering…" })
    }

    /// Whether the sort or filter under way on its thread is still wanted, for as long as it is,
    /// for tests that see it stop.
    #[cfg(test)]
    pub fn job_wanted(&self) -> Option<impl Fn() -> bool + use<>> {
        self.job.probe()
    }

    /// Whether a filter typed into a large result is waiting for typing to pause, for tests.
    #[cfg(test)]
    pub fn filter_pending(&self) -> bool {
        self.filter_due.is_some()
    }
}

/// The result row display row `display` shows: through `order` (display row to result row) when
/// the rows are sorted or filtered, else the same row of the result's `rows`. None past the end.
pub fn row_at(order: Option<&[u32]>, display: u64, rows: u64) -> Option<u64> {
    match order {
        Some(o) => o.get(display as usize).map(|&r| u64::from(r)),
        None => (display < rows).then_some(display),
    }
}
