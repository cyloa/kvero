//! "Compare with the day before" and "Compare with the week before" from the chart's menu
//! ([`crate::results::chart::shifted`]): the block that made the chart's result runs once more
//! on the tab's session, over the absolute range its run was sent with moved back a day or a
//! week, and that run's series are drawn under the chart's. Chosen again, it goes (or, while it
//! runs, is cancelled).
//!
//! The run is sent here, on a path of its own: its range is the one range of this one run,
//! sent as it is, and neither the tab's range (which stays as it was) nor what the tab makes of
//! it for its own runs. It is an ordinary run of the tab's session (`Delivery::Grid`, so the
//! memory budget stops its rows; Esc cancels it), whose events the tab keeps apart from its
//! results ([`crate::tab::QueryTab::start_compare`]). Not the engine's pins or full exports,
//! which run on sessions of their own but write their rows to a table or a file, where the
//! chart cannot have them.

use std::time::Instant;

use kvero_core::driver::{RangeAsk, TimeRange};
use kvero_core::result::chart::XKind;
use kvero_engine::{Command, Delivery, Refusal, RunEvent, RunId, Split, TabEvent, TabId};
use kvero_ui::widgets::Host;

use crate::results::chart::shifted::Shift;
use crate::tab::Activity;

use super::AppState;

impl AppState {
    /// The chart's menu: the chart of the result that shows compared with its block's run over
    /// the range `shift` before, or no longer.
    pub(super) fn compare_shifted(&mut self, shift: Shift, now: Instant) {
        let t = self.tabs.active_mut();
        let Ok(set) = t.current_index() else { return };
        let tab = t.id();
        let key = t.results()[set].key();
        if t.results()[set].chart.shifted() == Some(shift) {
            if let Some(r) = t.result_mut(set) {
                r.chart.clear_shifted();
            }
            return self.note(format!("No longer compared with {}", shift.what()), false, now);
        }
        if t.comparing() == Some((key, shift)) {
            self.send(Command::Cancel { tab });
            return self.note("Cancelling…", false, now);
        }
        if t.time_range().is_none() || t.is_mcp() {
            return self.note("Only a tab with a time range (Azure Monitor Logs) compares with the day or the week before", false, now);
        }
        let r = &t.results()[set];
        // Its block, run again, would read where the profile connects now, and draw another
        // target's data under this one's.
        if r.profile.changed() {
            return self.note("This result came from where the connection's profile connected before it changed: run its query again to compare it", true, now);
        }
        if !r.chart.drawn_chart().is_some_and(|c| c.x_kind == XKind::Time) {
            return self.note("Only a chart over time compares with the day or the week before", false, now);
        }
        // A query that sets its own times would give the same rows over any range.
        let Some(range) = r.range.and_then(|x| x.sent) else {
            return self.note("The query sets its own times (Set in query): nothing to move back", false, now);
        };
        match t.activity() {
            Activity::Running { .. } | Activity::Connecting => return self.note("A query is running in this tab: Esc cancels it", true, now),
            // A new run would end the paused result's paging.
            Activity::Paused => return self.note("A paused result holds the tab's session: load the rest first", true, now),
            Activity::Idle | Activity::NotConnected | Activity::Disconnected => {}
        }
        if r.sql.trim().is_empty() {
            return self.note("Nothing to run again here", false, now);
        }
        // A day on the clock the times show in: the local one, where they show in local time.
        let zone: Option<kvero_core::value::Zone<'_>> = if r.local_time() { Some(&kvero_platform::time::offset_at) } else { None };
        let secs = shift.secs_from(range.start, zone);
        let Some(back) = shift.back(range, secs) else {
            return self.note(format!("{} would start before the year 1", shift.what()), false, now);
        };
        // Which of the block's results this is (a block of several statements gives several),
        // the one to draw of the new run, as for a run over a chart's zoom.
        let nth = t.results()[..set].iter().filter(|o| o.source == r.source && o.sql == r.sql).count() as u32;
        let sql = r.sql.clone();
        let run = self.new_id();
        // The range of this one run, sent as it is. The history does not keep it: the user did
        // not write it, and picked there it would set the tab's range to the one moved back.
        self.send(Command::Run {
            tab,
            run,
            sql: sql.clone(),
            delivery: Delivery::Grid,
            split: Split::whole(&sql),
            range: Some(RangeAsk::Given(TimeRange::Between(back))),
            history: false,
        });
        self.tabs.active_mut().start_compare(run, key, (shift, secs), nth, sql, now);
        self.note(format!("Comparing with {}: {}", shift.what(), back.label()), false, now);
    }

    /// An event `ev` of tab `tab` of its comparison's run: the tab takes it in, and once the run
    /// ended, the session is free for what waited for it and the status bar says how it went.
    /// None of what follows a run of the tab's own follows (its results, history and tables are
    /// not the comparison's). Whether a new frame is wanted.
    pub(super) fn compare_event(&mut self, host: &mut dyn Host, tab: TabId, ev: &TabEvent, now: Instant) -> bool {
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let changed = t.apply(ev, now);
        let TabEvent::Run { event: RunEvent::Done { summary, .. }, .. } = ev else { return changed && self.tabs.active().id() == tab };
        let end = t.take_compare_end();
        self.session_freed(host, tab, now);
        if let Some(e) = &summary.error {
            self.hard_error(host, e);
        }
        if let Some(end) = end
            && self.tabs.active().id() == tab
        {
            self.note(end.text, end.error, now);
        }
        true
    }

    /// The engine did not start run `run` of tab `tab`, for `why`. Whether it was the tab's
    /// comparison, which is over then, and says why.
    pub(super) fn compare_refused(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, why: &Refusal, now: Instant) -> bool {
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let Some(shift) = t.compare_refused(run) else { return false };
        let text = format!("{}: {}", shift.label(), why.error().describe(t.engine()));
        self.session_freed(host, tab, now);
        self.note(text, true, now);
        true
    }
}
