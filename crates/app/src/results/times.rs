//! Times with an offset (`TimestampTz`: KQL's `datetime`, SQL values with an offset) as a
//! result's grid shows them: each column's fractions of a second padded to one width, the most
//! digits among its loaded values, so that they line up; and, when the user asks, in local time
//! with the offset of each value's own moment written after it ([`kvero_core::value::write_time`]).
//!
//! Display only. Copy, export, the filter, the sort and the cell viewer read the cells as sent.
//!
//! Local time is the result's, as the chart's zone is: one choice for its grid and its chart
//! ([`crate::results::ResultView::set_local_time`]), from the grid's menu or the chart's, so
//! that in the split view the crosshair's time and its row's read alike. While it is on, the
//! time columns' headers say "local" after their type, and the status bar says so too: each
//! value also carries its offset, so a screenshot cannot pass local times for UTC.

use kvero_core::driver::{Column, ColumnKind};
use kvero_core::result::ResultSet;
use kvero_core::value::{Cell, MAX_FRACTION, fraction_digits, write_time};

/// How a result's grid shows its times (see the module).
#[derive(Debug, Default)]
pub struct Times {
    /// Shown in local time.
    local: bool,
    /// Per column: for a column of times with an offset, the digits its fractions of a second
    /// are shown with; None for the others.
    digits: Vec<Option<usize>>,
    /// The result's chunks looked at for their digits: rows only ever come in chunks after
    /// these.
    scanned: usize,
    /// While local time shows, each column's type as its header says it: "datetime (local)" for
    /// a column of times, empty for the others (whose own type shows).
    types: Vec<String>,
    /// Counts the changes of how the times read, for the grid to shape them again.
    look: u64,
    /// The times came to read longer since their columns were sized (more digits, local time):
    /// the grid widens their columns where they no longer fit.
    refit: bool,
}

impl Times {
    /// For a result with `columns`, in UTC.
    pub fn of(columns: &[Column]) -> Times {
        let digits = columns.iter().map(|c| (c.kind == ColumnKind::TimestampTz).then_some(0)).collect();
        Times { digits, ..Times::default() }
    }

    /// Whether the result has a column of times with an offset.
    pub fn any(&self) -> bool {
        self.digits.iter().any(Option::is_some)
    }

    /// The columns of times with an offset.
    pub fn columns(&self) -> impl Iterator<Item = usize> + '_ {
        self.digits.iter().enumerate().filter_map(|(i, d)| d.map(|_| i))
    }

    /// Whether the times show in local time.
    pub fn local(&self) -> bool {
        self.local
    }

    /// Shows the times in local time, or as sent; `columns` are the result's, whose types the
    /// headers name. Whether that changed anything.
    pub fn set_local(&mut self, on: bool, columns: &[Column]) -> bool {
        if self.local == on {
            return false;
        }
        self.local = on;
        self.retype(columns);
        self.changed();
        true
    }

    /// The columns' types changed (the schema named an alias type): the headers follow.
    pub fn retype(&mut self, columns: &[Column]) {
        self.types = if self.local {
            columns
                .iter()
                .zip(&self.digits)
                .map(|(c, d)| match d {
                    Some(_) if c.type_name.is_empty() => "local".to_string(),
                    Some(_) => format!("{} (local)", c.type_name),
                    None => String::new(),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.look += 1;
    }

    /// Takes in the digits of the rows that came since it last looked. Whether a column's
    /// times read differently now (they show more digits).
    pub fn scan(&mut self, set: &ResultSet) -> bool {
        let chunks = set.chunks();
        if self.scanned >= chunks.len() || !self.any() {
            self.scanned = chunks.len();
            return false;
        }
        let mut grown = false;
        for (col, d) in self.digits.iter_mut().enumerate() {
            let Some(d) = d.as_mut().filter(|d| **d < MAX_FRACTION) else { continue };
            for chunk in &chunks[self.scanned..] {
                for row in 0..chunk.rows() {
                    if let Cell::Text(t) = chunk.cell(row, col) {
                        let n = fraction_digits(t);
                        if n > *d {
                            *d = n;
                            grown = true;
                        }
                    }
                }
            }
        }
        self.scanned = chunks.len();
        if grown {
            self.changed();
        }
        grown
    }

    /// The times read differently from now on.
    fn changed(&mut self) {
        self.look += 1;
        self.refit = true;
    }

    /// Counts the changes of how the times read ([`kvero_ui::widgets::grid::GridSource::look`]).
    pub fn look(&self) -> u64 {
        self.look
    }

    /// Whether the times came to read longer since this was last asked: their columns are to
    /// be widened where they no longer fit.
    pub fn take_refit(&mut self) -> bool {
        std::mem::take(&mut self.refit)
    }

    /// The digits the fractions of column `col` show with; None for a column of other values.
    pub fn digits(&self, col: usize) -> Option<usize> {
        self.digits.get(col).copied().flatten()
    }

    /// Writes the cell `text` of column `col` as the grid shows it, if that is not as sent.
    /// Whether it wrote it.
    pub fn write(&self, col: usize, text: &str, out: &mut String) -> bool {
        let Some(digits) = self.digits(col) else { return false };
        let zone: Option<kvero_core::value::Zone<'_>> = if self.local { Some(&kvero_platform::time::offset_at) } else { None };
        write_time(text, digits, zone, out)
    }

    /// Column `col`'s type as its header says it, whose own is `ty`: with "local" after it for
    /// a column of times while local time shows.
    pub fn column_type<'a>(&'a self, col: usize, ty: &'a str) -> &'a str {
        match self.types.get(col) {
            Some(t) if !t.is_empty() => t,
            _ => ty,
        }
    }
}

#[cfg(test)]
mod tests {
    use kvero_core::driver::{Column, ColumnKind};
    use kvero_core::result::{ChunkBuilder, ResultSet};

    use super::Times;

    fn columns() -> Vec<Column> {
        vec![Column::new("at", "datetime", ColumnKind::TimestampTz), Column::new("n", "long", ColumnKind::Integer)]
    }

    /// A result of KQL datetimes in `chunks`, with a number beside each.
    fn result(chunks: &[&[&str]]) -> ResultSet {
        let mut set = ResultSet::new(columns());
        for texts in chunks {
            let mut b = ChunkBuilder::new(2);
            for (i, t) in texts.iter().enumerate() {
                b.push_text(t);
                b.push_i64(i as i64);
                b.end_row();
            }
            set.push(b.take().unwrap());
        }
        set
    }

    fn shown(times: &Times, set: &ResultSet, row: u64) -> String {
        let Some(kvero_core::value::Cell::Text(t)) = set.cell(row, 0) else { panic!("no time in row {row}") };
        let mut out = String::new();
        if !times.write(0, t, &mut out) {
            out.push_str(t);
        }
        out
    }

    /// The fraction's width is the most digits among the loaded values, and grows as rows
    /// come; the times read longer then, and their column is to be widened.
    #[test]
    fn the_width_is_the_most_digits_loaded() {
        let mut set = result(&[&["2017-08-24T06:59:59Z", "2026-12-03T09:14:02Z"]]);
        let mut times = Times::of(set.columns());
        assert!(times.any());
        assert_eq!(times.columns().collect::<Vec<_>>(), [0]);
        assert_eq!(times.digits(1), None, "a number is no time");
        assert!(!times.scan(&set), "whole seconds only");
        assert_eq!(shown(&times, &set, 0), "2017-08-24T06:59:59Z");
        let more = result(&[&["2018-02-01T17:33:09.788Z"]]);
        set.push_shared(more.chunks()[0].clone());
        let look = times.look();
        assert!(times.scan(&set));
        assert!(times.look() > look && times.take_refit() && !times.take_refit());
        assert_eq!(times.digits(0), Some(3));
        assert_eq!(shown(&times, &set, 0), "2017-08-24T06:59:59.000Z");
        assert_eq!(shown(&times, &set, 2), "2018-02-01T17:33:09.788Z");
        assert!(!times.scan(&set), "nothing new");
    }

    /// Local time says so in the time columns' headers, and turns back.
    #[test]
    fn local_time_names_itself_in_the_header() {
        let set = result(&[&["2017-08-24T06:59:59Z"]]);
        let mut times = Times::of(set.columns());
        assert_eq!(times.column_type(0, "datetime"), "datetime");
        assert!(times.set_local(true, set.columns()));
        assert!(!times.set_local(true, set.columns()), "no change");
        assert!(times.take_refit());
        assert_eq!(times.column_type(0, "datetime"), "datetime (local)");
        assert_eq!(times.column_type(1, "long"), "long");
        let at = kvero_core::driver::UtcTime::parse_iso("2017-08-24T06:59:59Z").unwrap().0;
        let shown_local = shown(&times, &set, 0);
        match kvero_platform::time::offset_at(at) {
            Some(off) => assert!(shown_local.ends_with(&format!("{:+03}:{:02}", off / 3600, (off % 3600).abs() / 60)), "{shown_local} at {off}"),
            None => assert_eq!(shown_local, "2017-08-24T06:59:59Z"),
        }
        assert!(times.set_local(false, set.columns()));
        assert_eq!(times.column_type(0, "datetime"), "datetime");
        assert_eq!(shown(&times, &set, 0), "2017-08-24T06:59:59Z");
    }

    /// A result without times has nothing to show otherwise.
    #[test]
    fn a_result_without_times_has_none() {
        let set = ResultSet::new(vec![Column::new("n", "long", ColumnKind::Integer)]);
        let mut times = Times::of(set.columns());
        assert!(!times.any());
        assert!(!times.scan(&set));
        let mut out = String::new();
        assert!(!times.write(0, "2017-08-24T06:59:59Z", &mut out));
    }

    /// Only times with an offset: a timestamp without one, or text, is left as sent.
    #[test]
    fn only_columns_with_an_offset_count() {
        let cols = vec![
            Column::new("a", "timestamp", ColumnKind::Timestamp),
            Column::new("b", "timestamptz", ColumnKind::TimestampTz),
            Column::new("c", "text", ColumnKind::Text),
        ];
        let times = Times::of(&cols);
        assert_eq!(times.columns().collect::<Vec<_>>(), [1]);
    }
}
