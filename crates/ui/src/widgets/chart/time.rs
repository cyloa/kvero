//! Times as the chart shows them: in UTC, or in local time with each moment's own offset,
//! for the ticks, the tooltip, the pills and the range zoomed into.

use super::{Chart, XScale, axis};

/// The zone times are shown in other than UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Zone {
    /// The system's, each time with the offset of its own moment.
    System,
    /// For tests, whatever the machine's zone: `before` seconds east of UTC until the UTC
    /// time `at` (seconds since 1970), `after` from then on, as a change of the clocks has it.
    #[cfg_attr(not(test), allow(dead_code))]
    Fixed { at: i64, before: i64, after: i64 },
}

impl Chart {
    /// Shows times in local time, each shifted by the offset its own moment has (so summer
    /// and winter times each get their daylight saving time), or in UTC: the ticks, the
    /// tooltip, the pills, [`Chart::zoom_label`], [`Chart::describe`] and
    /// [`Chart::format_time`]; x's title says which.
    pub fn set_local_time(&mut self, on: bool) {
        self.set_zone(on.then_some(Zone::System));
    }

    /// Whether times are shown in local time.
    pub fn local_time(&self) -> bool {
        self.view.zone.is_some()
    }

    /// Local time at a fixed offset, `secs` east of UTC, whatever the system's zone: for tests
    /// and pictures that must not depend on the machine they run on.
    #[cfg(test)]
    pub(crate) fn set_fixed_offset(&mut self, secs: Option<i64>) {
        self.set_zone(secs.map(|s| Zone::Fixed { at: i64::MIN, before: s, after: s }));
    }

    /// Local time whose offset changes from `before` to `after` seconds east of UTC at the
    /// UTC time `at` (seconds since 1970): a zone with daylight saving time, for tests.
    #[cfg(test)]
    pub(crate) fn set_switching_offset(&mut self, at: i64, before: i64, after: i64) {
        self.set_zone(Some(Zone::Fixed { at, before, after }));
    }

    pub(super) fn set_zone(&mut self, zone: Option<Zone>) {
        if self.view.zone != zone {
            self.view.zone = zone;
            self.view.look += 1;
        }
    }

    /// A time (ticks since 0001-01-01T00:00:00Z, in UTC) as the wall clock in the zone shown
    /// reads it.
    pub(super) fn shown(&self, utc: i64) -> i64 {
        utc.saturating_add(self.offset_at(utc))
    }

    /// The UTC time whose wall clock in the zone shown reads `wall`: the offset is guessed at
    /// `wall` and asked again at the guess, which is right but within an hour of a change of
    /// the clocks.
    pub(super) fn unshown(&self, wall: i64) -> i64 {
        if self.view.zone.is_none() {
            return wall;
        }
        let guess = wall.saturating_sub(self.offset_at(wall));
        wall.saturating_sub(self.offset_at(guess))
    }

    /// The zone's offset at UTC time `utc`, in ticks; 0 in UTC, and where the system does not
    /// say.
    pub(super) fn offset_at(&self, utc: i64) -> i64 {
        let secs = match self.view.zone {
            None => 0,
            Some(Zone::Fixed { at, before, after }) => {
                if axis::unix_secs(utc) < at {
                    before
                } else {
                    after
                }
            }
            Some(Zone::System) => kvero_platform::time::offset_at(axis::unix_secs(utc)).unwrap_or(0),
        };
        secs.saturating_mul(axis::SECOND)
    }

    /// A time (ticks since 0001-01-01T00:00:00Z, in UTC) as the tooltip, the pills and the
    /// selection strip say it, in the zone shown: `3 Dec 18:00`, the seconds and milliseconds
    /// only when the time has them, the year only when the data spans more than one.
    pub fn format_time(&self, ticks: i64) -> String {
        let wall = self.shown(ticks);
        let year = match self.data.x {
            XScale::Time { base } => {
                let at = |v: f64| axis::DateTime::of(self.shown(base.saturating_add(v.round() as i64))).year;
                at(self.shown.full_x.0) != at(self.shown.full_x.1)
            }
            _ => false,
        };
        if year { format!("{} {}", axis::day(wall, true), axis::clock(wall)) } else { axis::short_time(wall) }
    }

    /// The range zoomed into as the strip over the chart names it: `3 Dec · 08:00–16:00` for
    /// times (in the time zone shown), `1,000–2,500` for numbers, `North–West` for categories.
    /// None for the whole range.
    pub fn zoom_label(&self) -> Option<String> {
        let (lo, hi) = self.zoom()?;
        Some(match &self.data.x {
            XScale::Time { base } => {
                let (a, b) = (self.shown(base.saturating_add(lo.round() as i64)), self.shown(base.saturating_add(hi.round() as i64)));
                if axis::same_day(a, b) {
                    format!("{} · {}–{}", axis::day(a, false), axis::clock(a), axis::clock(b))
                } else {
                    format!("{} – {}", axis::short_time(a), axis::short_time(b))
                }
            }
            XScale::Number => {
                let step = axis::nice_step_range(lo, hi, 200);
                format!("{}–{}", axis::tick_label((lo / step).round() * step, step), axis::tick_label((hi / step).round() * step, step))
            }
            XScale::Category(names) => {
                let first = names.get(lo.ceil().max(0.0) as usize).cloned().unwrap_or_default();
                let last = names.get(hi.floor().max(0.0) as usize).cloned().unwrap_or_default();
                if first == last { first } else { format!("{first}–{last}") }
            }
        })
    }
}
