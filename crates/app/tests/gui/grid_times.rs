//! Times with an offset in the grid, on SQLite (a `TIMESTAMPTZ` column): their fractions of a
//! second lined up to the most digits in the column, and local time from the grid's menu, which
//! the headers, the status bar and the chart follow, while copy and the cell viewer keep each
//! value as it was sent.

use kvero_platform::time::{civil_from_days, offset_at};
use kvero_ui::widgets::grid::GridSource;

use super::*;

/// Three times as servers send them: a fraction of three digits, none, and one digit with an
/// offset of its own; then no time at all.
const EVENTS: &str = "CREATE TABLE ev (at TIMESTAMPTZ, n INTEGER);\n\
INSERT INTO ev VALUES ('2018-02-01T17:33:09.788Z', 1), ('2017-08-24T06:59:59Z', 2), ('2026-07-15 12:00:00.5+02:00', 3), (NULL, 4);\n\
SELECT at, n FROM ev;";

/// Their instants, in whole seconds since 1970 (UTC), with each one's fraction as it is to show
/// and how it separates the date and the time.
const INSTANTS: [(i64, &str, char); 3] = [(1_517_506_389, ".788", 'T'), (1_503_557_999, ".000", 'T'), (1_784_109_600, ".500", ' ')];

/// The grid's text of row `row`'s time.
fn cell(r: &Rig, row: u64) -> String {
    let mut out = String::new();
    r.tab().current_result().expect("a result").source().cell(row, 0, &mut out);
    out
}

/// What local time shows for instant `i`: on the clock of this machine's zone at the instant,
/// and that offset after it.
fn local(i: usize) -> String {
    let (at, fraction, sep) = INSTANTS[i];
    let off = offset_at(at).expect("the zone's offset");
    let wall = at + off;
    let (y, m, d) = civil_from_days(i128::from(wall.div_euclid(86_400)));
    let t = wall.rem_euclid(86_400);
    let a = off.abs();
    let sign = if off < 0 { '-' } else { '+' };
    format!("{y:04}-{m:02}-{d:02}{sep}{:02}:{:02}:{:02}{fraction}{sign}{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60, a / 3600, a % 3600 / 60)
}

/// The grid's menu, opened with a right click on its first row.
fn grid_menu(r: &mut Rig) {
    let body = r.tab().current_result().expect("a result").grid.body();
    r.click(body.x + 10, body.y + 4, MouseButton::Right);
}

/// Whether the open menu has "Times in local time", and its tick.
fn local_item(r: &Rig) -> Option<Option<bool>> {
    r.menu_entries().into_iter().find(|it| it.label == "Times in local time").map(|it| it.checked)
}

/// The fractions line up to the most digits in the column; the grid's menu shows the times in
/// local time and back, the header and the status bar saying so, and the result's chart with
/// them. The column widens to fit, copy and the cell viewer keep the values as sent.
#[test]
fn times_line_up_and_show_in_local_time_from_the_grids_menu() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "ev.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "ev.sqlite");
    r.run_to_end(EVENTS);
    let res = r.tab().current_result().expect("a result");
    assert_eq!(res.set.columns()[0].kind, kvero_core::driver::ColumnKind::TimestampTz);
    assert!(res.has_times() && !res.local_time());
    assert_eq!(
        [cell(&r, 0), cell(&r, 1), cell(&r, 2)],
        ["2018-02-01T17:33:09.788Z", "2017-08-24T06:59:59.000Z", "2026-07-15 12:00:00.500+02:00"],
        "the fractions padded to three digits, the rest as sent"
    );
    let mut null = String::new();
    assert_eq!(r.tab().current_result().unwrap().source().cell(3, 0, &mut null), kvero_ui::widgets::grid::CellKind::Null);
    let width = r.tab().current_result().unwrap().grid.column_widths()[0];
    assert!(!r.status().iter().any(|s| s.contains("local time")), "{:?}", r.status());

    // On, from the grid's menu.
    grid_menu(&mut r);
    assert_eq!(local_item(&r), Some(Some(false)));
    r.menu_pick("Times in local time");
    let res = r.tab().current_result().unwrap();
    assert!(res.local_time() && res.chart.widget().local_time(), "the chart's times follow");
    assert_eq!([cell(&r, 0), cell(&r, 1), cell(&r, 2)], [local(0), local(1), local(2)]);
    assert_eq!(res.source().column_type(0), "TIMESTAMPTZ (local)");
    assert_eq!(res.source().column_type(1), "INTEGER");
    assert!(res.grid.column_widths()[0] > width, "widened for the offsets: {} against {width}", res.grid.column_widths()[0]);
    assert!(r.status().iter().any(|s| s == "times in local time"), "{:?}", r.status());
    assert_eq!(r.notice(), Some("Times show in local time in the grid: copy, export, filters and row details keep them as sent"));

    // Copy and the cell viewer: the value as it was sent.
    r.host.clipboard = None;
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref().map(str::trim_end), Some("2018-02-01T17:33:09.788Z"));
    r.key(NamedKey::F3, NONE);
    r.viewer_ready();
    assert_eq!(r.viewer().shown().map(|s| s.text.as_str()), Some("2018-02-01T17:33:09.788Z"));
    r.key(NamedKey::F3, NONE);

    // Off again, from the chart's menu: one choice for both.
    r.key(NamedKey::F4, NONE);
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("More…");
    r.menu_pick("Times in UTC");
    r.key(NamedKey::F4, NONE);
    let res = r.tab().current_result().unwrap();
    assert!(!res.local_time() && !res.chart.widget().local_time());
    assert_eq!(cell(&r, 1), "2017-08-24T06:59:59.000Z");
    assert_eq!(res.source().column_type(0), "TIMESTAMPTZ");
    assert!(!r.status().iter().any(|s| s.contains("local time")), "{:?}", r.status());
    grid_menu(&mut r);
    assert_eq!(local_item(&r), Some(Some(false)));
    r.key(NamedKey::Escape, NONE);

    // A result without times has no such item; the next run of the times starts in UTC again.
    r.focus(Focus::Editor);
    r.run_to_end("SELECT n FROM ev;");
    grid_menu(&mut r);
    assert!(r.menu_entries().iter().any(|it| it.label == "Show as a chart"));
    assert_eq!(local_item(&r), None);
    r.key(NamedKey::Escape, NONE);
}
