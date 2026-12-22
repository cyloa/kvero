//! A chart's comparison with the day or the week before ([`crate::results::chart::shifted`]):
//! the block that made the chart's result run once more on the tab's session, over the range of
//! that result's run moved back, as a run of its own. The tab's range, its results and its
//! editor's history stay as they are: this run's events come here and not to the tab's output.
//! Its rows are gathered for the chart alone (a page that pauses is fetched at once, and the
//! memory budget stops them as it stops any result's), what it says goes to the tab's messages
//! after the comparison's name, and its end is handed to the chart and said in the status bar.
//! While it runs the tab is busy, so nothing else runs on the session, and Esc cancels it.

use std::time::Instant;

use kvero_core::driver::MessageLevel;
use kvero_core::result::{ResultSet, ResultState};
use kvero_engine::{RunEvent, RunId, TabState};

use super::{QueryTab, ResultAt, advice, error_message, script_output};
use crate::fmt::thousands;
use crate::results::ResultKey;
use crate::results::chart::shifted::Shift;

/// A comparison under way: the run, what it is for, and its result as it comes.
pub(super) struct CompareRun {
    run: RunId,
    /// The result whose chart it is drawn under.
    result: ResultKey,
    shift: Shift,
    /// How far back its range is, in seconds ([`Shift::secs_from`]): its times move forward by
    /// as much onto the chart's.
    secs: i64,
    /// Which of the block's result sets that result is (a block of several statements gives
    /// several).
    nth: u32,
    /// The block's text, for its errors.
    sql: String,
    since: Instant,
    /// Its result set, from its columns on.
    set: Option<ResultSet>,
    /// A page was asked for and has not come yet.
    fetch_pending: bool,
}

/// How a comparison ended, for the status bar: what to say, and whether it went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareEnd {
    pub text: String,
    pub error: bool,
}

impl QueryTab {
    /// Run `run`, sent now, runs result `result`'s block over the range `shift` before, `secs`
    /// back, its result set `nth` the one to draw under that result's chart.
    pub fn start_compare(&mut self, run: RunId, result: ResultKey, (shift, secs): (Shift, i64), nth: u32, sql: String, now: Instant) {
        self.compare = Some(CompareRun { run, result, shift, secs, nth, sql, since: now, set: None, fetch_pending: false });
        self.compare_end = None;
    }

    /// The comparison under way: the result it is for, and how far back.
    pub fn comparing(&self) -> Option<(ResultKey, Shift)> {
        self.compare.as_ref().map(|c| (c.result, c.shift))
    }

    /// Since when the comparison under way runs, while it does: the tab is busy with it.
    pub(super) fn compare_since(&self) -> Option<Instant> {
        self.compare.as_ref().map(|c| c.since)
    }

    /// Whether `run` is the comparison's: what follows a run of the tab's own does not follow
    /// it.
    pub fn is_compare(&self, run: RunId) -> bool {
        self.compare.as_ref().is_some_and(|c| c.run == run)
    }

    /// The engine refused run `run`: if it was the comparison's, that is over, and how far
    /// back it was.
    pub fn compare_refused(&mut self, run: RunId) -> Option<Shift> {
        if !self.is_compare(run) {
            return None;
        }
        self.compare.take().map(|c| c.shift)
    }

    /// Whether to fetch the next page of the comparison's result now: it paused at a page's end,
    /// and none is asked for yet. The chart needs every row, also in a tab out of sight. It is
    /// then taken as asked for, until the page comes.
    pub fn take_compare_fetch(&mut self) -> bool {
        if self.session.state != TabState::Paused || self.run.since.is_some() {
            return false;
        }
        match &mut self.compare {
            Some(c) if !c.fetch_pending => {
                c.fetch_pending = true;
                true
            }
            _ => false,
        }
    }

    /// How the comparison that ended last ended, once: the caller says it.
    pub fn take_compare_end(&mut self) -> Option<CompareEnd> {
        self.compare_end.take()
    }

    /// An event of the comparison's run. Whether anything shows differently.
    pub(super) fn compare_event(&mut self, ev: &RunEvent) -> bool {
        let engine = self.engine();
        let Some(c) = &mut self.compare else { return false };
        let label = c.shift.label();
        match ev {
            RunEvent::Columns { set, columns } if *set == c.nth => c.set = Some(ResultSet::new(columns.to_vec())),
            RunEvent::Rows { set, chunk } if *set == c.nth => {
                if let Some(s) = &mut c.set {
                    s.push_shared(chunk.clone());
                }
            }
            RunEvent::ResultState { set, state, .. } => {
                if *set == c.nth
                    && let Some(s) = &mut c.set
                {
                    s.set_state(*state);
                }
                if *state != ResultState::Loading {
                    c.fetch_pending = false;
                }
            }
            RunEvent::Message(m) => {
                self.output.messages.push(m.level, format!("{label}: {}", m.text));
                return true;
            }
            RunEvent::Done { summary, .. } => {
                let Some(c) = self.compare.take() else { return false };
                let out = &mut self.output;
                let end = if let Some(e) = &summary.error {
                    out.messages.push(MessageLevel::Error, format!("{label} failed:"));
                    out.messages.push_line(error_message(e, &c.sql, engine));
                    out.messages.extend(advice(e, &self.connection));
                    out.messages.extend(script_output(e));
                    CompareEnd { text: format!("{label} failed: the messages say why"), error: true }
                } else if summary.cancelled {
                    CompareEnd { text: format!("{label}: cancelled"), error: false }
                } else {
                    let found = self.find_result(c.result);
                    let text = match (found, &c.set) {
                        (Some(ResultAt::Live(i)), Some(set)) => {
                            let rows = set.rows();
                            let stopped = if set.state() == ResultState::Truncated { ", stopped early" } else { "" };
                            match self.output.results[i].chart.set_shifted(c.shift, c.secs, set) {
                                Ok(true) => format!("Dashed: {} ({} rows{stopped})", c.shift.name(), thousands(rows)),
                                Ok(false) if rows == 0 => format!("{label}: no rows in that range"),
                                Ok(false) => format!("{label}: none of its series are the chart's, or the chart is stacked or in panels"),
                                Err(why) => format!("{label}: no chart of its result: {why}"),
                            }
                        }
                        (Some(ResultAt::Live(_)), None) => format!("{label}: the block gave no result"),
                        // The result was run again or went: the comparison was for it.
                        _ => return false,
                    };
                    CompareEnd { text, error: false }
                };
                self.compare_end = Some(end);
                return true;
            }
            _ => return false,
        }
        false
    }
}
