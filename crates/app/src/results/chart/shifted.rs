//! "Compare with the day before" and "Compare with the week before": the block that made a
//! chart's result run again over that run's time range moved back a day or a week, and its
//! series drawn under the chart's, moved forward onto its times, dashed and faint as the run
//! before is ([`super::ChartView::set_shifted`]). Only for a result whose run sent an absolute
//! range (Azure Monitor Logs): one whose query sets its own times would give the same rows.
//!
//! The run is one of its own (`crate::state::compare`): the tab's range and its results stay
//! as they are.
//!
//! A day is 24 hours where the times show as sent (UTC). Where they show in local time it is a
//! day on the local clock ([`Shift::secs_from`]): across a change to or from summer time the
//! range moves back an hour more or less, so that the same hours of the day line up.

use kvero_core::driver::{AbsoluteRange, UtcTime};
use kvero_core::value::Zone;

/// How far back the comparison's range is from the result's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Day,
    Week,
}

impl Shift {
    /// Both, in the order the chart's menu offers them.
    pub const ALL: [Shift; 2] = [Shift::Day, Shift::Week];

    /// The shift in seconds, of days of 24 hours.
    pub fn secs(self) -> i64 {
        match self {
            Shift::Day => 86_400,
            Shift::Week => 7 * 86_400,
        }
    }

    /// What the comparison's series are named with: "web-6 (a day before)".
    pub fn name(self) -> &'static str {
        match self {
            Shift::Day => "a day before",
            Shift::Week => "a week before",
        }
    }

    /// Which run it compares with, as a note says it: "the day before".
    pub fn what(self) -> &'static str {
        match self {
            Shift::Day => "the day before",
            Shift::Week => "the week before",
        }
    }

    /// The chart menu's item.
    pub fn label(self) -> &'static str {
        match self {
            Shift::Day => "Compare with the day before",
            Shift::Week => "Compare with the week before",
        }
    }

    /// How far back, in seconds, the comparison of a range that starts at `start` goes: a day
    /// or a week on the clock of `zone` (the local one, where the times show in local time),
    /// which is an hour more or less where the clocks changed in between; else, and where the
    /// zone cannot say, of days of 24 hours. One shift for the whole range, as the chart moves
    /// the comparison's times forward by one: a range that a change of the clocks falls in
    /// lines up on one side of it.
    pub fn secs_from(self, start: UtcTime, zone: Option<Zone<'_>>) -> i64 {
        let days = self.secs();
        let Some(zone) = zone else { return days };
        match (zone(start.0), start.0.checked_sub(days).and_then(zone)) {
            (Some(now), Some(then)) => days - now + then,
            _ => days,
        }
    }

    /// `range` moved back by `secs` ([`Shift::secs_from`]): the range the comparison runs
    /// over. None where it would start before the year 1, which no range is read back as.
    pub fn back(self, range: AbsoluteRange, secs: i64) -> Option<AbsoluteRange> {
        let start = range.start.0.checked_sub(secs).filter(|&s| s >= UtcTime::MIN.0)?;
        Some(AbsoluteRange { start: UtcTime(start), end: UtcTime(range.end.0 - secs) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(text: &str) -> AbsoluteRange {
        AbsoluteRange::parse(text).expect("a range")
    }

    /// In UTC the range moves back by whole days of 24 hours, its length kept, across a
    /// month's and a year's start and a change of the clocks alike; not before the year 1.
    #[test]
    fn the_range_moves_back_a_day_or_a_week() {
        let back = |shift: Shift, r: AbsoluteRange| shift.back(r, shift.secs_from(r.start, None));
        let r = range("2026-12-03T08:00:00Z/2026-12-04T08:00:00Z");
        assert_eq!(back(Shift::Day, r), Some(range("2026-12-02T08:00:00Z/2026-12-03T08:00:00Z")));
        assert_eq!(back(Shift::Week, r), Some(range("2026-11-26T08:00:00Z/2026-11-27T08:00:00Z")));
        let r = range("2026-01-03T00:00:00Z/2026-01-03T00:30:15Z");
        assert_eq!(back(Shift::Week, r), Some(range("2025-12-27T00:00:00Z/2025-12-27T00:30:15Z")));
        let r = range("2026-03-29T00:00:00Z/2026-03-29T06:00:00Z");
        assert_eq!(back(Shift::Day, r), Some(range("2026-03-28T00:00:00Z/2026-03-28T06:00:00Z")));
        let first = range("0001-01-01T12:00:00Z/0001-01-03T00:00:00Z");
        assert_eq!(back(Shift::Day, first), None);
        assert_eq!(back(Shift::Day, range("0001-01-02T00:00:00Z/0001-01-03T00:00:00Z")).map(|r| r.start), Some(UtcTime::MIN));
    }

    /// In local time it moves back a day or a week on the local clock: in Central Europe, whose
    /// clocks went forward on 2026-03-29 at 01:00 UTC, Monday 09:00 (07:00 UTC) a week before
    /// is Monday 09:00 then, 08:00 UTC: an hour less than a week. Where no change falls in
    /// between, a day is 24 hours; where the zone cannot say, too.
    #[test]
    fn local_time_moves_back_on_the_local_clock() {
        let change = range("2026-03-29T01:00:00Z/2026-03-29T01:00:01Z").start.0;
        let cet: Zone<'_> = &|utc| Some(if utc >= change { 7200 } else { 3600 });
        let r = range("2026-03-30T07:00:00Z/2026-03-31T07:00:00Z");
        let secs = Shift::Week.secs_from(r.start, Some(cet));
        assert_eq!(secs, 7 * 86_400 - 3600);
        assert_eq!(Shift::Week.back(r, secs), Some(range("2026-03-23T08:00:00Z/2026-03-24T08:00:00Z")));
        assert_eq!(Shift::Day.secs_from(range("2026-03-31T07:00:00Z/2026-04-01T07:00:00Z").start, Some(cet)), 86_400);
        let unknown: Zone<'_> = &|_| None;
        assert_eq!(Shift::Week.secs_from(r.start, Some(unknown)), 7 * 86_400);
    }

    /// The names the menu and the series take.
    #[test]
    fn names_say_how_far_back() {
        assert_eq!(Shift::ALL.map(Shift::label), ["Compare with the day before", "Compare with the week before"]);
        assert_eq!(Shift::ALL.map(Shift::name), ["a day before", "a week before"]);
        assert_eq!(Shift::ALL.map(|s| format!("Compare with {}", s.what())), Shift::ALL.map(|s| s.label().to_string()));
        assert_eq!(Shift::Week.secs(), 604_800);
    }
}
