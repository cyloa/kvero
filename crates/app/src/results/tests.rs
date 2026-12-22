use std::time::Duration;

use super::view::FILTER_DELAY;
use super::*;
use kvero_core::collate::Order;
use kvero_core::driver::{Column, ColumnKind, FromSchema, TextRules};
use kvero_core::result::ChunkBuilder;

/// Cells as the grid sees them: NULL, numbers right-aligned, binary with its length, line
/// breaks as ⏎.
#[test]
fn cells_for_the_grid() {
    let cols = vec![
        Column::new("id", "integer", ColumnKind::Integer),
        Column::new("note", "text", ColumnKind::Text),
        Column::new("data", "bytea", ColumnKind::Binary),
        Column::new("amount", "numeric", ColumnKind::Decimal),
    ];
    let mut set = ResultSet::new(cols);
    let mut b = ChunkBuilder::new(4);
    b.push_i64(7);
    b.push_text("a\nb");
    b.push_bytes(&[1, 2, 255]);
    b.push_text("12.50");
    b.end_row();
    b.push_null();
    b.push_null();
    b.push_null();
    b.push_null();
    b.end_row();
    set.push(b.take().unwrap());
    let src = SetSource::plain(&set);
    let mut s = String::new();
    assert_eq!((src.cell(0, 0, &mut s), s.as_str()), (CellKind::Number, "7"));
    s.clear();
    assert_eq!((src.cell(0, 1, &mut s), s.as_str()), (CellKind::Text, "a⏎b"));
    s.clear();
    assert_eq!((src.cell(0, 2, &mut s), s.as_str()), (CellKind::Binary, "0x0102FF 3 bytes"));
    s.clear();
    assert_eq!((src.cell(0, 3, &mut s), s.as_str()), (CellKind::Number, "12.50"));
    s.clear();
    assert_eq!(src.cell(1, 1, &mut s), CellKind::Null);
    assert_eq!(src.column_align(0), Align::Right);
    assert_eq!(src.column_align(1), Align::Left);
    assert_eq!(src.column_align(3), Align::Right);
    assert_eq!((src.column_type(0), src.column_type(3)), ("integer", "numeric"));
}

/// A cell is a number in the grid where core's `number` says so, as for the sort and the
/// row formats: integers and floats anywhere, text only in a number column. A number column
/// aligns right as a whole, so text in it that is no number is drawn right-aligned too.
#[test]
fn the_grid_takes_numbers_as_core_does() {
    let cols = vec![
        Column::new("amount", "numeric", ColumnKind::Decimal),
        Column::new("big", "bigint unsigned", ColumnKind::Integer),
        Column::new("v", "", ColumnKind::Other),
    ];
    let mut set = ResultSet::new(cols);
    let mut b = ChunkBuilder::new(3);
    for (a, big, v) in [
        (Cell::Text("NaN"), Cell::Text("18446744073709551615"), Cell::Float(1.5)),
        (Cell::Text("$5.00"), Cell::Text("n/a"), Cell::Text("12")),
        (Cell::Text("1.0e-05"), Cell::Int(3), Cell::Bool(true)),
    ] {
        b.push(a);
        b.push(big);
        b.push(v);
        b.end_row();
    }
    set.push(b.take().unwrap());
    let src = SetSource::plain(&set);
    let kinds: Vec<Vec<CellKind>> = (0..3).map(|row| (0..3).map(|col| src.cell(row, col, &mut String::new())).collect()).collect();
    use CellKind::{Number as N, Text as T};
    assert_eq!(kinds, [[N, N, N], [T, T, T], [N, N, T]]);
    assert_eq!((src.column_align(0), src.column_align(1), src.column_align(2)), (Align::Right, Align::Right, Align::Left));
}

/// The head of a column without a type stands over its values: at the right where the first of
/// them is a number, and there it stays as more rows load, whatever they hold. The cells keep
/// the side each has for itself.
#[test]
fn the_head_of_an_untyped_column_is_over_its_values() {
    let cols: Vec<Column> = ["sum", "text", "nulls", "late"].map(|n| Column::new(n, "", ColumnKind::Other)).into();
    let mut set = ResultSet::new(cols);
    let heads = |set: &ResultSet| {
        let src = SetSource::plain(set);
        [0, 1, 2, 3].map(|c| (src.head_align(c), src.column_align(c)))
    };
    let l = (Align::Left, Align::Left);
    let r = (Align::Right, Align::Left);
    assert_eq!(heads(&set), [l; 4], "no rows yet");
    let chunk = |rows: &[[Cell; 4]]| {
        let mut b = ChunkBuilder::new(4);
        for row in rows {
            row.iter().for_each(|c| b.push(*c));
            b.end_row();
        }
        b.take().unwrap()
    };
    let null = Cell::Null;
    set.push(chunk(&[[Cell::Int(3), Cell::Text("12"), null, null], [null, Cell::Int(4), null, Cell::Float(0.5)]]));
    assert_eq!(heads(&set), [r, l, l, r]);
    // Pages that hold something else move no head.
    set.push(chunk(&vec![[Cell::Text("n/a"), Cell::Int(1), null, Cell::Text("x")]; 300]));
    set.push(chunk(&[[Cell::Text("n/a"), Cell::Int(1), Cell::Int(9), Cell::Text("x")]]));
    assert_eq!(heads(&set), [r, l, l, r]);
}

/// A sort or filter asked for while a result is paused waits for every row. It is done then,
/// once: the last header click, with the filter as typed, so a filter typed after the click
/// keeps the click. Declining to load the rest gives it up.
#[test]
fn a_paused_result_keeps_the_sort_and_the_filter_until_every_row_is_here() {
    let now = Instant::now();
    let mut r = view("SELECT id FROM t", 30, ResultState::Paused);
    assert_eq!(r.cycle_sort(0), Asked::Waits { first: true });
    assert_eq!(r.cycle_sort(0), Asked::Waits { first: false });
    r.give_up_waiting();
    assert_eq!(r.cycle_sort(0), Asked::Waits { first: true });
    r.filter.set_text("2");
    assert_eq!(r.filter_changed(now), Asked::Waits { first: false });
    assert!(!r.settle() && !r.is_viewed(), "more rows can still come");
    r.set.set_state(ResultState::Complete);
    assert!(r.settle());
    assert_eq!(r.sort(), Some((0, false)), "the filter typed after the click keeps the click");
    let shown: Vec<u64> = (0..r.shown_rows()).filter_map(|d| r.row_at(d)).collect();
    assert_eq!(shown, [2, 12, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29], "sorted, and filtered as typed");
    assert!(!r.settle(), "done once");
    r.give_up_waiting();
    assert_eq!(r.cycle_sort(0), Asked::Now);
    assert_eq!(r.sort(), Some((0, true)));
}

fn view(sql: &str, rows: usize, state: ResultState) -> ResultView {
    let mut set = ResultSet::new(vec![Column::new("id", "integer", ColumnKind::Integer)]);
    if rows > 0 {
        let mut b = ChunkBuilder::new(1);
        for i in 0..rows {
            b.push_i64(i as i64);
            b.end_row();
        }
        set.push(b.take().unwrap());
    }
    set.set_state(state);
    ResultView::new(set, ResultOrigin::of_sql(sql))
}

/// Sub-tabs are named after the table the statement reads, as written, numbered when a name
/// comes again; the count says what it counts.
#[test]
fn result_tab_names_and_counts() {
    let d = Engine::Sqlite;
    let mut done: Vec<ResultView> = Vec::new();
    let mut names = Vec::new();
    for sql in [
        "SELECT * FROM Orders o JOIN lines l ON l.order_id = o.id",
        "SELECT 1",
        "SELECT count(*) FROM (SELECT * FROM x) AS sub",
        "select * from Orders where id > 3",
        "WITH c AS (SELECT * FROM a) SELECT * FROM main.\"Order Lines\"",
    ] {
        let name = result_name(d, sql, done.len(), &done);
        names.push(name);
        done.push(view(sql, 0, ResultState::Complete));
    }
    assert_eq!(names, ["Orders", "Result 2", "Result 3", "Orders (2)", "Order Lines"]);
    assert_eq!(view("", 4, ResultState::Complete).rows_label(), "4 rows");
    assert_eq!(view("", 1, ResultState::Complete).rows_label(), "1 row");
    assert_eq!(view("", 0, ResultState::Complete).rows_label(), "0 rows");
    assert_eq!(view("", 1000, ResultState::Paused).rows_label(), "1,000+ rows");
    assert_eq!(view("", 1, ResultState::Loading).rows_label(), "1+ rows");
}

/// A result of `rows` rows of one enum column, cycling through `happy`, `ok` and `sad` (so
/// by text `happy` first, by the enum's order `sad` first), and every seventh row NULL.
fn moods(rows: u64) -> ResultView {
    let mut set = ResultSet::new(vec![Column::new("m", "mood", ColumnKind::Text)]);
    let mut b = ChunkBuilder::new(1);
    for i in 0..rows {
        if i % 7 == 6 {
            b.push_null();
        } else {
            b.push_text(["happy", "ok", "sad"][i as usize % 3]);
        }
        b.end_row();
        if b.is_full() {
            set.push(b.take().unwrap());
        }
    }
    if let Some(c) = b.take() {
        set.push(c);
    }
    set.set_state(ResultState::Complete);
    ResultView::new(set, ResultOrigin::of_sql("SELECT m FROM t"))
}

fn mood_order() -> Vec<FromSchema> {
    let labels = ["sad", "ok", "happy"].map(String::from).to_vec();
    vec![FromSchema { order: Some(Order::enumeration(labels, TextRules::EXACT)), ..FromSchema::default() }]
}

/// An alias type's name comes from the schema session after the rows and shows in the column's
/// header; a view sorted by the column keeps its order, as the values did not change.
#[test]
fn a_type_name_that_comes_later_shows() {
    let mut r = moods(BACKGROUND_ROWS + 10);
    r.cycle_sort(0);
    wait_view(&mut r, Instant::now());
    let named = vec![FromSchema { type_name: Some("Mood (varchar(5))".into()), ..FromSchema::default() }];
    assert!(r.use_from_schema(&named));
    assert_eq!(SetSource::plain(&r.set).column_type(0), "Mood (varchar(5))");
    assert_eq!(r.view_work(), None, "not sorted again");
    assert!(!r.use_from_schema(&named), "the same name again changes nothing");
}

/// The enum's order comes from the schema session after the rows: a view sorted by the column
/// as text is sorted again by it, also with a filter, and a large one on its thread. NULLs stay
/// last; a result not sorted by the column only takes the order.
#[test]
fn an_order_that_comes_later_sorts_again() {
    fn text(r: &ResultView, d: u64) -> Option<Cell<'_>> {
        r.row_at(d).and_then(|row| r.set.cell(row, 0))
    }
    let mut r = moods(10);
    r.cycle_sort(0);
    assert_eq!(text(&r, 0), Some(Cell::Text("happy")), "by text first");
    assert!(r.use_from_schema(&mood_order()));
    assert_eq!(text(&r, 0), Some(Cell::Text("sad")));
    assert_eq!(text(&r, r.shown_rows() - 1), Some(Cell::Null), "NULLs last");
    assert!(!r.use_from_schema(&mood_order()), "the same order again changes nothing");
    r.cycle_sort(0);
    assert_eq!(text(&r, 0), Some(Cell::Text("happy")), "descending by the order");

    let mut filtered = moods(10);
    filtered.filter.set_text("a");
    filtered.rebuild();
    filtered.cycle_sort(0);
    assert!(filtered.use_from_schema(&mood_order()));
    let shown: Vec<Option<Cell>> = (0..filtered.shown_rows()).map(|d| text(&filtered, d)).collect();
    let (sad, happy) = (Some(Cell::Text("sad")), Some(Cell::Text("happy")));
    assert_eq!(shown, [sad, sad, sad, happy, happy, happy]);

    let mut unsorted = moods(10);
    assert!(!unsorted.use_from_schema(&mood_order()), "nothing shows differently");
    unsorted.cycle_sort(0);
    assert_eq!(text(&unsorted, 0), Some(Cell::Text("sad")), "the order is kept for the next sort");

    let now = Instant::now();
    let mut large = moods(BACKGROUND_ROWS + 10);
    large.cycle_sort(0);
    wait_view(&mut large, now);
    assert_eq!(text(&large, 0), Some(Cell::Text("happy")));
    assert!(large.use_from_schema(&mood_order()));
    assert_eq!(large.view_work(), Some("sorting…"), "sorted again on its thread");
    assert_eq!(text(&large, 0), Some(Cell::Text("happy")), "the old view shows meanwhile");
    wait_view(&mut large, now);
    assert_eq!(text(&large, 0), Some(Cell::Text("sad")));
    assert_eq!(text(&large, large.shown_rows() - 1), Some(Cell::Null));
}

/// A result of `rows` rows of one integer column, counting down, complete.
fn countdown(rows: u64) -> ResultView {
    let mut set = ResultSet::new(vec![Column::new("n", "integer", ColumnKind::Integer)]);
    let mut b = ChunkBuilder::new(1);
    for i in 0..rows {
        b.push_i64((rows - i) as i64);
        b.end_row();
        if b.is_full() {
            set.push(b.take().unwrap());
        }
    }
    if let Some(c) = b.take() {
        set.push(c);
    }
    set.set_state(ResultState::Complete);
    ResultView::new(set, ResultOrigin::of_sql("SELECT n FROM t"))
}

fn wait_view(r: &mut ResultView, now: Instant) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while r.view_work().is_some() {
        assert!(Instant::now() < deadline, "the view was not made");
        r.poll_view(now);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A large result sorts on a thread (the grid keeps the old view until it is done), and a
/// filter typed into it waits for a pause in the typing.
#[test]
fn large_results_sort_and_filter_off_the_window_thread() {
    let mut r = countdown(BACKGROUND_ROWS + 10);
    let now = Instant::now();
    assert_eq!(r.cycle_sort(0), Asked::Now);
    assert_eq!(r.view_work(), Some("sorting…"));
    assert!(!r.is_viewed(), "the old view shows meanwhile");
    wait_view(&mut r, now);
    assert_eq!(r.row_at(0), Some(BACKGROUND_ROWS + 9), "ascending: the last row holds 1");
    r.filter.set_text("777");
    assert_eq!(r.filter_changed(now), Asked::Now);
    assert_eq!(r.view_work(), Some("filtering…"));
    assert!(!r.poll_view(now), "typing has not paused yet");
    assert!(r.poll_view(now + FILTER_DELAY));
    wait_view(&mut r, now + FILTER_DELAY);
    let want = (1..=BACKGROUND_ROWS + 10).filter(|n| n.to_string().contains("777")).count() as u64;
    assert_eq!(r.shown_rows(), want);
    assert_eq!(r.row_at(0).and_then(|row| r.set.cell(row, 0)), Some(Cell::Int(777)), "in the sorted order");
    // A small result is done at once.
    let mut small = countdown(10);
    assert_eq!(small.cycle_sort(0), Asked::Now);
    assert_eq!((small.view_work(), small.row_at(0)), (None, Some(9)));
}

/// Typing on from one filter to another shows what the second shows on its own: `k` then
/// KELVIN SIGN narrows to the rows `k` found, so `k` must find the KELVIN SIGN rows too.
#[test]
fn a_narrowed_filter_matches_the_same_filter_typed_fresh() {
    let kelvin = || {
        let mut set = ResultSet::new(vec![Column::new("v", "text", ColumnKind::Text)]);
        let mut b = ChunkBuilder::new(1);
        for v in ["k", "\u{212A}", "\u{212A}a", "x"] {
            b.push_text(v);
            b.end_row();
        }
        set.push(b.take().unwrap());
        set.set_state(ResultState::Complete);
        ResultView::new(set, ResultOrigin::of_sql("SELECT v FROM t"))
    };
    let mut typed_on = kelvin();
    typed_on.filter.set_text("k");
    typed_on.rebuild();
    assert_eq!(typed_on.shown_rows(), 3);
    typed_on.filter.set_text("\u{212A}");
    typed_on.rebuild();
    let mut fresh = kelvin();
    fresh.filter.set_text("\u{212A}");
    fresh.rebuild();
    assert_eq!((typed_on.shown_rows(), fresh.shown_rows()), (3, 3));
}

/// M20: a newer sort or filter stops the one under way, whose order is never applied, and
/// dropping the result (closing the tab, a new run) stops its sort too.
#[test]
fn a_newer_sort_or_a_dropped_result_stops_the_running_one() {
    let rows = BACKGROUND_ROWS * 4;
    let mut r = countdown(rows);
    let now = Instant::now();
    assert_eq!(r.cycle_sort(0), Asked::Now);
    let first = r.view.job_wanted().expect("a sort on its thread");
    assert_eq!(r.cycle_sort(0), Asked::Now);
    assert!(!first(), "the ascending sort was stopped");
    let second = r.view.job_wanted().expect("the descending sort");
    assert!(second());
    assert_eq!(r.sort(), Some((0, true)));
    wait_view(&mut r, now);
    assert_eq!(r.row_at(0), Some(0), "descending: the first row holds the largest value");
    assert_eq!(r.row_at(rows - 1), Some(rows - 1));
    // A filter typed while a sort runs stops it, and the next one sorts and filters.
    assert_eq!(r.cycle_sort(0), Asked::Now);
    assert!(r.view.job_wanted().is_none() && !r.is_viewed(), "back to the result's order");
    assert_eq!(r.cycle_sort(0), Asked::Now);
    let sorting = r.view.job_wanted().unwrap();
    r.filter.set_text("12345");
    assert_eq!(r.filter_changed(now), Asked::Now);
    r.poll_view(now + FILTER_DELAY);
    assert!(!sorting(), "the sort was stopped by the filter");
    wait_view(&mut r, now + FILTER_DELAY);
    assert_eq!(r.sort(), Some((0, false)));
    let want: Vec<u64> = (0..rows).rev().filter(|&i| (rows - i).to_string().contains("12345")).collect();
    assert!(!want.is_empty());
    assert_eq!((0..r.shown_rows()).map(|d| r.row_at(d).unwrap()).collect::<Vec<_>>(), want, "ascending");
    // Dropping the result stops its sort.
    assert_eq!(r.cycle_sort(0), Asked::Now);
    let running = r.view.job_wanted().unwrap();
    drop(r);
    assert!(!running());
}

/// Rebuilding a large sorted result (clearing its filter or cycling its sort) disarms any
/// pending filter debounce timer, so polling later does not cancel and restart the same job.
#[test]
fn rebuild_clears_a_pending_filter_timer_on_a_large_sorted_result() {
    let rows = BACKGROUND_ROWS + 10;
    let mut r = countdown(rows);
    let now = Instant::now();
    assert_eq!(r.cycle_sort(0), Asked::Now);
    wait_view(&mut r, now);
    assert_eq!(r.sort(), Some((0, false)));

    // Clearing the filter while the debounce timer is armed on a sorted result starts a rebuild
    // right away and disarms the timer.
    r.filter.set_text("777");
    assert_eq!(r.filter_changed(now), Asked::Now);
    assert!(r.view.filter_pending());
    r.clear_filter();
    assert!(!r.view.filter_pending(), "clearing the filter disarms filter_due");
    wait_view(&mut r, now);
    assert_eq!(r.shown_rows(), rows);
    assert_eq!(r.row_at(0), Some(rows - 1), "still sorted ascending");

    // Clicking a column header while the debounce timer is armed rebuilds for the current filter
    // right away and disarms the timer so polling at FILTER_DELAY does not restart it.
    r.filter.set_text("777");
    assert_eq!(r.filter_changed(now), Asked::Now);
    assert!(r.view.filter_pending());
    assert_eq!(r.cycle_sort(0), Asked::Now);
    assert!(!r.view.filter_pending(), "cycling sort disarms filter_due");
    assert!(r.view.job_wanted().is_some());
    wait_view(&mut r, now);
    let want = (1..=rows).filter(|n| n.to_string().contains("777")).count() as u64;
    assert_eq!(r.shown_rows(), want);
    assert_eq!(r.sort(), Some((0, true)));
    assert_eq!(r.row_at(0).and_then(|row| r.set.cell(row, 0)), Some(Cell::Int(49777)), "descending");
}

/// Turning a result into a [`StaleResult`] stops its background view job, clears any pending
/// filter timer, and forgets any sort or filter waiting on a paused result.
#[test]
fn stale_result_stops_view_work_timers_and_waiting() {
    let now = Instant::now();
    let mut running = countdown(BACKGROUND_ROWS * 4);
    assert_eq!(running.cycle_sort(0), Asked::Now);
    let wanted = running.view.job_wanted().expect("a background job");
    let stale = StaleResult::new(running);
    assert!(!wanted(), "the background job was stopped");
    assert!(!stale.0.view.busy() && stale.0.view_work().is_none());

    let mut debouncing = countdown(BACKGROUND_ROWS + 10);
    debouncing.filter.set_text("777");
    assert_eq!(debouncing.filter_changed(now), Asked::Now);
    assert!(debouncing.view.filter_pending());
    let stale = StaleResult::new(debouncing);
    assert!(!stale.0.view.filter_pending() && !stale.0.view.busy());

    let mut paused = view("SELECT id FROM t", 30, ResultState::Paused);
    assert_eq!(paused.cycle_sort(0), Asked::Waits { first: true });
    paused.filter.set_text("2");
    assert_eq!(paused.filter_changed(now), Asked::Waits { first: false });
    let mut stale = StaleResult::new(paused);
    stale.0.set.set_state(ResultState::Complete);
    assert!(!stale.0.settle() && !stale.0.is_viewed(), "waiting work was cleared");
}

/// Copying a multi-column selection as a SQL or KQL list takes only the cursor's column.
#[test]
fn copy_as_list_uses_only_the_cursor_column() {
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let cols = vec![Column::new("id", "int", ColumnKind::Integer), Column::new("name", "text", ColumnKind::Text)];
    let mut set = ResultSet::new(cols);
    let mut b = ChunkBuilder::new(2);
    for (id, name) in [(1, "alpha"), (2, "beta")] {
        b.push_i64(id);
        b.push_text(name);
        b.end_row();
    }
    set.push(b.take().unwrap());
    set.set_state(ResultState::Complete);
    let mut r = ResultView::new(set, ResultOrigin::of_sql("T"));
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
    let mut buf = vec![0u32; 300 * 120];
    let mut c = Canvas::new(&mut buf, 300, 120);
    r.draw_body(&mut c, &mut ui, Rect::default(), Rect::new(0, 0, 300, 120), true);
    r.grid.select_all();
    assert_eq!(r.grid.cursor().col, 1);
    assert_eq!(r.copy_as(&RowFormat::SqlList(kvero_core::sql::Dialect::Postgres)).as_deref(), Some("('alpha','beta')"));
    assert_eq!(r.copy_as(&RowFormat::KqlList).as_deref(), Some("('alpha','beta')"));
}
