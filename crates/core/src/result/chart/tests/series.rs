//! Rows into series: their points, the categories of a text x, combining, ordering, running
//! totals, headings and folding small categories into Other.

use super::*;

/// Times in ticks since 0001-01-01: KQL's text with its fraction trimmed, SQL's with an offset
/// by its instant, without one as UTC.
#[test]
fn times_in_ticks() {
    let tz = |s| time_ticks(K::TimestampTz, t(s));
    assert_eq!(tz("0001-01-01T00:00:00Z"), Some(0));
    assert_eq!(tz("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH_TICKS));
    // .NET's DateTime.MaxValue.
    assert_eq!(tz("9999-12-31T23:59:59.9999999Z"), Some(3_155_378_975_999_999_999));
    assert_eq!(tz("2018-02-01T17:33:09.788Z"), tz("2018-02-01T17:33:09.7880000Z"));
    assert_eq!(tz("2017-08-24T06:59:59.5Z").unwrap() - tz("2017-08-24T06:59:59Z").unwrap(), 5_000_000);
    assert_eq!(tz("2024-02-29 14:00:00+01"), tz("2024-02-29T13:00:00Z"));
    assert_eq!(tz("2024-02-29 13:00:00"), tz("2024-02-29T13:00:00Z"));
    // A timestamp without a time zone is its wall-clock time, a date its midnight.
    assert_eq!(time_ticks(K::Timestamp, t("2024-02-29 14:00:00+01")), tz("2024-02-29T14:00:00Z"));
    assert_eq!(time_ticks(K::Date, t("2024-02-29")), tz("2024-02-29T00:00:00Z"));
    assert_eq!(time_ticks(K::Date, t("0001-01-01 BC")), Some(-366 * 86_400 * TICKS_PER_SECOND));
    for (kind, cell) in [
        (K::TimestampTz, t("infinity")),
        (K::TimestampTz, t("nonsense")),
        (K::TimestampTz, t("99999-01-01")),
        (K::TimestampTz, Cell::Int(5)),
        (K::TimestampTz, Cell::Null),
        (K::Text, t("2024-02-29")),
    ] {
        assert_eq!(time_ticks(kind, cell), None, "{kind:?} {cell:?}");
    }
}

/// Each series × y column is one line, named by both; a second text column is ignored.
#[test]
fn several_y_columns_by_series() {
    let rows = [
        vec![t("2026-01-01T00:00:00Z"), t("a"), t("x"), Cell::Int(1), Cell::Float(10.0)],
        vec![t("2026-01-01T00:00:00Z"), t("b"), t("y"), Cell::Int(2), Cell::Null],
        vec![t("2026-01-01T01:00:00Z"), t("a"), t("z"), Cell::Int(3), Cell::Float(f64::NAN)],
    ];
    let rs = result(&[("t", K::TimestampTz), ("name", K::Text), ("other", K::Text), ("n", K::Integer), ("avg", K::Float)], &rows);
    let c = draw(&rs);
    assert_eq!(
        lines(&c),
        [
            ("a: n", vec![(0.0, Some(1.0)), (H, Some(3.0))]),
            ("a: avg", vec![(0.0, Some(10.0)), (H, None)]),
            ("b: n", vec![(0.0, Some(2.0))]),
            ("b: avg", vec![(0.0, None)]),
        ]
    );
    assert_eq!(c.series.iter().map(|s| s.y_column).collect::<Vec<_>>(), [3, 4, 3, 4]);
    // Each series knows the values of its series columns, which a filter looks for: "a", not
    // the legend's "a: n", which no cell holds.
    assert_eq!(c.series.iter().map(|s| s.values.clone()).collect::<Vec<_>>(), [["a"], ["a"], ["b"], ["b"]]);
    let two = build(&rs, None, Choice { series: Some(vec!["name".into(), "other".into()]), y_columns: Some(vec!["n".into()]), ..Choice::default() }).unwrap();
    assert_eq!(two.series[0].name, "a, x");
    assert_eq!(two.series[0].values, ["a", "x"]);
    assert!(draw(&result(&[("t", K::TimestampTz), ("n", K::Integer)], &[vec![t("2026-01-01T00:00:00Z"), Cell::Int(1)]])).series[0].values.is_empty());
}

/// Line, time and area charts draw their points in the order of x, unless the query sorted
/// them (`isQuerySorted`); other charts keep the result's order.
#[test]
fn sorted_by_x_unless_the_query_sorted() {
    let rows = [vec![Cell::Int(3), Cell::Int(30)], vec![Cell::Int(1), Cell::Int(10)], vec![Cell::Int(2), Cell::Int(20)]];
    let rs = result(&[("x", K::Integer), ("y", K::Integer)], &rows);
    assert_eq!(default_kind(&rs), Kind::Line);
    let sorted = vec![(1.0, Some(10.0)), (2.0, Some(20.0)), (3.0, Some(30.0))];
    let as_given = vec![(3.0, Some(30.0)), (1.0, Some(10.0)), (2.0, Some(20.0))];
    for kind in [Kind::Line, Kind::Area, Kind::Column, Kind::Scatter] {
        let want = if kind == Kind::Column || kind == Kind::Scatter { &as_given } else { &sorted };
        assert_eq!(lines(&draw_as(&rs, kind).unwrap()), [("y", want.clone())], "{kind:?}");
    }
    let by_query = rendered(rs, r#"{"visualization":"linechart","isQuerySorted":true}"#);
    assert_eq!(lines(&draw(&by_query)), [("y", as_given)]);
}

/// Rows are grouped by their values, not by the text the legend shows: values with a `, `
/// whose joined names read alike, a NULL and the text `NULL`, and a number and the text of its
/// digits are series of their own, and so are categories and slices.
#[test]
fn series_and_categories_are_told_by_their_values() {
    let rows = [
        vec![t("2026-01-01T00:00:00Z"), t("a, b"), t("c"), Cell::Int(1)],
        vec![t("2026-01-01T00:00:00Z"), t("a"), t("b, c"), Cell::Int(2)],
        vec![t("2026-01-01T01:00:00Z"), t("a, b"), t("c"), Cell::Int(3)],
    ];
    let rs = result(&[("t", K::TimestampTz), ("s1", K::Text), ("s2", K::Text), ("n", K::Integer)], &rows);
    let c = draw(&rendered(rs, r#"{"visualization":"timechart","series":["s1","s2"]}"#));
    assert_eq!(lines(&c), [("a, b, c", vec![(0.0, Some(1.0)), (H, Some(3.0))]), ("a, b, c", vec![(0.0, Some(2.0))])]);

    // A SQLite column holds any type in any row.
    let rows = [
        vec![t("2026-01-01T00:00:00Z"), Cell::Null, Cell::Int(1)],
        vec![t("2026-01-01T00:00:00Z"), t("NULL"), Cell::Int(2)],
        vec![t("2026-01-01T01:00:00Z"), Cell::Null, Cell::Int(3)],
        vec![t("2026-01-01T01:00:00Z"), Cell::Int(7), Cell::Int(4)],
        vec![t("2026-01-01T01:00:00Z"), t("7"), Cell::Int(5)],
    ];
    let rs = result(&[("t", K::TimestampTz), ("s", K::Text), ("n", K::Integer)], &rows);
    let c = draw(&rs);
    assert_eq!(
        lines(&c),
        [("NULL", vec![(0.0, Some(1.0)), (H, Some(3.0))]), ("NULL", vec![(0.0, Some(2.0))]), ("7", vec![(H, Some(4.0))]), ("7", vec![(H, Some(5.0))])]
    );

    let rows = [vec![Cell::Null, Cell::Int(1)], vec![t("NULL"), Cell::Int(2)], vec![Cell::Null, Cell::Int(3)]];
    let rs = result(&[("k", K::Text), ("n", K::Integer)], &rows);
    let c = draw_as(&rs, Kind::Column).unwrap();
    assert_eq!(c.categories, ["NULL", "NULL"]);
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(1.0)), (1.0, Some(2.0)), (0.0, Some(3.0))])]);
    let c = draw_as(&rs, Kind::Pie).unwrap();
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(4.0)), (1.0, Some(2.0))])]);
}

/// A pie: the first column names the slices, in the order they first appear, the second is
/// their size; the rows of one name add up.
#[test]
fn pie_slices() {
    let rows = [("POST /checkout", 314), ("POST /orders", 286), ("GET /orders/{id}", 72), ("POST /orders", 14), ("GET /orders", 237)];
    let rows: Vec<Vec<Cell>> = rows.iter().map(|(n, c)| vec![t(n), Cell::Int(*c)]).collect();
    // `q-data` (A1), with `render piechart` added.
    let rs = rendered(result(&[("Name", K::Text), ("count_", K::Integer)], &rows), r#"{"visualization":"piechart"}"#);
    let c = draw(&rs);
    assert_eq!((c.kind, c.x_kind), (Kind::Pie, XKind::Text));
    assert_eq!(c.categories, ["POST /checkout", "POST /orders", "GET /orders/{id}", "GET /orders"]);
    assert_eq!(lines(&c), [("count_", vec![(0.0, Some(314.0)), (1.0, Some(300.0)), (2.0, Some(72.0)), (3.0, Some(237.0))])]);
    assert_eq!(c.series[0].points.iter().map(|p| p.row).collect::<Vec<_>>(), [0, 1, 2, 4]);
    // With xColumn, the first column of numbers besides it is the size.
    let rs = rendered(
        result(&[("n", K::Integer), ("Name", K::Text)], &[vec![Cell::Int(1), t("a")], vec![Cell::Null, t("b")]]),
        r#"{"visualization":"piechart","xColumn":"Name"}"#,
    );
    assert_eq!(lines(&draw(&rs)), [("n", vec![(0.0, Some(1.0)), (1.0, None)])]);
}

/// A column chart's text x is categories in the order they first appear, shared by every
/// series; a NULL is a category of its own.
#[test]
fn categories_in_the_order_they_appear() {
    let rows =
        [vec![t("b"), t("x"), Cell::Int(1)], vec![t("a"), t("y"), Cell::Int(2)], vec![Cell::Null, t("x"), Cell::Int(3)], vec![t("a"), t("x"), Cell::Int(4)]];
    let rs = result(&[("k", K::Text), ("s", K::Text), ("n", K::Integer)], &rows);
    assert_eq!(default_kind(&rs), Kind::Column);
    let c = draw(&rs);
    assert_eq!(c.categories, ["b", "a", "NULL"]);
    assert_eq!(lines(&c), [("x", vec![(0.0, Some(1.0)), (2.0, Some(3.0)), (1.0, Some(4.0))]), ("y", vec![(1.0, Some(2.0))])]);
}

/// Only the rows the grid's filter lets through are drawn, in the result's order whatever order
/// they come in; a row without an x is not drawn, and the chart says how many.
#[test]
fn the_rows_given_and_rows_without_x() {
    let rows = [
        vec![t("2026-01-01T00:00:00Z"), Cell::Int(1)],
        vec![t("infinity"), Cell::Int(2)],
        vec![Cell::Null, Cell::Int(3)],
        vec![t("2026-01-01T03:00:00Z"), Cell::Int(4)],
        vec![t("2026-01-01T02:00:00Z"), Cell::Int(5)],
    ];
    let rs = rendered(result(&[("t", K::TimestampTz), ("n", K::Integer)], &rows), r#"{"visualization":"timechart","isQuerySorted":true}"#);
    let c = draw(&rs);
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(1.0)), (3.0 * H, Some(4.0)), (2.0 * H, Some(5.0))])]);
    assert_eq!(c.notes, ["2 rows have no x value and are not drawn."]);
    let c = build(&rs, Some(&[4, 1, 3, 99]), Choice::default()).unwrap();
    assert_eq!(lines(&c), [("n", vec![(H, Some(4.0)), (0.0, Some(5.0))])]);
    assert_eq!(c.time_base, time_ticks(K::TimestampTz, t("2026-01-01T02:00:00Z")).unwrap());
    assert_eq!(c.notes, ["1 row has no x value and is not drawn."]);
    // No rows: an empty chart, not an error.
    let c = build(&rs, Some(&[]), Choice::default()).unwrap();
    assert!(c.series.is_empty() && c.notes.is_empty());
}

/// Running totals and pie slice sums that overflow `f64::MAX` become gaps (`None`), never
/// `Some(Infinity)`; `-0.0` and `0.0` group into the same category and series.
#[test]
fn overflow_sums_stay_finite_and_negative_zero_groups_with_zero() {
    let rows = [vec![Cell::Int(1), Cell::Float(1e308)], vec![Cell::Int(2), Cell::Float(1e308)]];
    let rs = rendered(result(&[("x", K::Integer), ("y", K::Float)], &rows), r#"{"visualization":"linechart","accumulate":true}"#);
    let c = draw(&rs);
    assert_eq!(lines(&c), [("y", vec![(1.0, Some(1e308)), (2.0, None)])]);

    let pie_rows = [vec![t("big"), Cell::Float(1e308)], vec![t("big"), Cell::Float(1e308)], vec![t("ok"), Cell::Float(5.0)]];
    let pie = draw_as(&result(&[("k", K::Text), ("v", K::Float)], &pie_rows), Kind::Pie).unwrap();
    assert_eq!(lines(&pie), [("v", vec![(0.0, None), (1.0, Some(5.0))])]);

    let zero_rows = [vec![Cell::Float(-0.0), Cell::Int(3)], vec![Cell::Float(0.0), Cell::Int(4)]];
    let pie_zero = draw_as(&result(&[("k", K::Float), ("v", K::Integer)], &zero_rows), Kind::Pie).unwrap();
    assert_eq!(pie_zero.categories, ["0"]);
    assert_eq!(lines(&pie_zero), [("v", vec![(0.0, Some(7.0))])]);
}

/// Points of one series at one x stay separate points until asked to combine; each way of
/// combining keeps one point per x, with the row of the first; a count counts values, not
/// NULLs.
#[test]
fn combining_points_at_one_x() {
    let hits = hits();
    let c = draw(&hits);
    assert!(c.x_repeats);
    assert_eq!(c.combine, None);
    assert_eq!(lines(&c)[0], ("web-1", vec![(0.0, Some(3.0)), (0.0, Some(5.0)), (H, Some(4.0))]));
    for (how, one, two) in [
        (Combine::Sum, [8.0, 4.0], [Some(2.0), Some(6.0)]),
        (Combine::Avg, [4.0, 4.0], [Some(2.0), Some(6.0)]),
        (Combine::Count, [2.0, 1.0], [Some(1.0), Some(1.0)]),
        (Combine::Min, [3.0, 4.0], [Some(2.0), Some(6.0)]),
        (Combine::Max, [5.0, 4.0], [Some(2.0), Some(6.0)]),
    ] {
        let c = build(&hits, None, Choice { combine: Some(how), ..Choice::default() }).unwrap();
        assert_eq!((c.x_repeats, c.combine), (true, Some(how)));
        assert_eq!(lines(&c), [("web-1", vec![(0.0, Some(one[0])), (H, Some(one[1]))]), ("web-2", vec![(0.0, two[0]), (H, two[1])])], "{how:?}");
        assert_eq!(c.series.iter().map(|s| s.points.iter().map(|p| p.row).collect::<Vec<_>>()).collect::<Vec<_>>(), [vec![0, 3], vec![2, 4]]);
        assert_eq!(Combine::parse(&how.key().to_uppercase()), Some(how));
    }
    // A group of NULLs alone is a gap, and counts none.
    let nulls = result(&[("x", K::Integer), ("n", K::Integer)], &[vec![Cell::Int(1), Cell::Null], vec![Cell::Int(1), Cell::Null]]);
    let combine = |how| lines(&build(&nulls, None, Choice { combine: Some(how), ..Choice::default() }).unwrap())[0].1.clone();
    assert_eq!((combine(Combine::Sum), combine(Combine::Count)), (vec![(1.0, None)], vec![(1.0, Some(0.0))]));
    // Without series, every host's points at a time combine into one.
    let c = build(&hits, None, Choice { series: Some(Vec::new()), combine: Some(Combine::Sum), ..Choice::default() }).unwrap();
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(10.0)), (H, Some(10.0))])]);
    // From the hint, read leniently; one Kvero does not know is said.
    let c = draw(&rendered(hits.clone(), r#"{"visualization":"timechart","combine":"Average"}"#));
    assert_eq!((c.combine, lines(&c)[0].1.clone()), (Some(Combine::Avg), vec![(0.0, Some(4.0)), (H, Some(4.0))]));
    let c = draw(&rendered(hits.clone(), r#"{"visualization":"timechart","combine":"median"}"#));
    assert_eq!((c.combine, c.notes.clone()), (None, vec!["combine=median is not drawn.".to_string()]));
    // A result without a repeated x has nothing to combine.
    let c = build(&sales(), None, Choice { combine: Some(Combine::Avg), ..Choice::default() }).unwrap();
    assert_eq!((c.x_repeats, c.combine), (false, Some(Combine::Avg)));
    // A pie adds up a slice's rows, unless asked otherwise.
    let pie = result(&[("k", K::Text), ("n", K::Integer)], &[vec![t("a"), Cell::Int(1)], vec![t("b"), Cell::Int(2)], vec![t("a"), Cell::Int(5)]]);
    let c = draw_as(&pie, Kind::Pie).unwrap();
    assert_eq!((c.x_repeats, c.combine, lines(&c)[0].1.clone()), (true, Some(Combine::Sum), vec![(0.0, Some(6.0)), (1.0, Some(2.0))]));
    let c = build(&pie, None, Choice { kind: Some(Kind::Pie), combine: Some(Combine::Max), ..Choice::default() }).unwrap();
    assert_eq!(lines(&c)[0].1, [(0.0, Some(5.0)), (1.0, Some(2.0))]);
}

/// A text x's categories in the query's order, or by their total over the series; the points
/// follow their categories. Another x has no categories to order.
#[test]
fn categories_by_value() {
    let sales = sales();
    let order = |o| build(&sales, None, Choice { order: Some(o), ..Choice::default() }).unwrap();
    let c = order(Order::Query);
    assert_eq!(c.categories, ["North", "South", "East"]);
    let c = order(Order::ValueDesc);
    assert_eq!((c.categories.clone(), c.order), (strings(&["North", "East", "South"]), Order::ValueDesc));
    assert_eq!(lines(&c)[0], ("q1", vec![(0.0, Some(10.0)), (1.0, Some(50.0)), (2.0, Some(5.0))]));
    assert_eq!(c.series[0].points.iter().map(|p| p.row).collect::<Vec<_>>(), [0, 2, 1]);
    let c = order(Order::ValueAsc);
    assert_eq!(c.categories, ["South", "East", "North"]);
    assert_eq!(lines(&c)[3], ("q4", vec![(0.0, Some(5.0)), (1.0, Some(0.0)), (2.0, Some(40.0))]));
    // From the hint; the choice wins.
    let hinted = rendered(sales.clone(), r#"{"visualization":"piechart","order":"asc"}"#);
    let c = draw(&hinted);
    assert_eq!(
        (c.categories.clone(), lines(&c)[0].1.clone()),
        (strings(&["South", "North", "East"]), vec![(0.0, Some(5.0)), (1.0, Some(10.0)), (2.0, Some(50.0))])
    );
    assert_eq!(build(&hinted, None, Choice { order: Some(Order::Query), ..Choice::default() }).unwrap().categories, ["North", "South", "East"]);
    for o in [Order::Query, Order::ValueDesc, Order::ValueAsc] {
        assert_eq!(Order::parse(o.key()), Some(o));
    }
    assert_eq!(Order::parse("Descending"), Some(Order::ValueDesc));
    // A time x keeps its times.
    let c = build(&hits(), None, Choice { order: Some(Order::ValueDesc), ..Choice::default() }).unwrap();
    assert!(c.categories.is_empty());
    assert_eq!(lines(&c)[0].1[0].0, 0.0);
}

/// An untitled chart's heading from its columns.
#[test]
fn headings_from_the_columns() {
    let hits = hits();
    let heading_of = |rs: &ResultSet, choice: Choice| heading(&build(rs, None, choice).unwrap(), rs.columns());
    assert_eq!(heading_of(&hits, Choice::default()), "n by ts, per host");
    assert_eq!(heading_of(&hits, Choice { combine: Some(Combine::Sum), series: Some(Vec::new()), ..Choice::default() }), "sum of n by ts");
    assert_eq!(heading_of(&hits, Choice { combine: Some(Combine::Avg), ..Choice::default() }), "average of n by ts, per host");
    assert_eq!(heading_of(&hits, Choice { accumulate: Some(true), ..Choice::default() }), "running total of n by ts, per host");
    assert_eq!(heading_of(&sales(), Choice::default()), "q1, q2, q3, q4 by region");
    // Asked to combine where no x repeats, nothing was combined.
    assert_eq!(heading_of(&sales(), Choice { combine: Some(Combine::Max), ..Choice::default() }), "q1, q2, q3, q4 by region");
    let pie = result(&[("k", K::Text), ("n", K::Integer)], &[vec![t("a"), Cell::Int(1)], vec![t("a"), Cell::Int(2)]]);
    assert_eq!(heading_of(&pie, Choice { kind: Some(Kind::Pie), ..Choice::default() }), "sum of n by k");
}

/// Top N and Other: the largest categories by their total over the series stay in their order,
/// the rest fold into Other, last, one point per series that stands for no row; a pie keeps
/// its slices of at least a share.
#[test]
fn small_categories_fold_into_other() {
    let rows: Vec<Vec<Cell>> = [("a", 1, 1), ("b", 50, 50), ("c", 2, 3), ("d", 40, 0), ("e", 4, 0), ("f", 30, 30)]
        .iter()
        .map(|(k, x, y)| vec![t(k), Cell::Int(*x), Cell::Int(*y)])
        .collect();
    let rs = result(&[("k", K::Text), ("x", K::Integer), ("y", K::Integer)], &rows);
    let mut c = draw_as(&rs, Kind::Column).unwrap();
    assert_eq!(fold_other(&mut c, Fold::Top(3)), 3);
    assert_eq!((c.other, c.categories.clone()), (3, strings(&["b", "d", "f", "Other"])));
    assert_eq!(
        lines(&c),
        [
            ("x", vec![(0.0, Some(50.0)), (1.0, Some(40.0)), (2.0, Some(30.0)), (3.0, Some(7.0))]),
            ("y", vec![(0.0, Some(50.0)), (1.0, Some(0.0)), (2.0, Some(30.0)), (3.0, Some(4.0))])
        ]
    );
    assert_eq!(c.series[0].points.iter().map(|p| p.row).collect::<Vec<_>>(), [1, 3, 5, NO_ROW]);
    // Once is enough; too few to fold leaves the chart.
    assert_eq!(fold_other(&mut c, Fold::Top(1)), 3);
    let mut c = draw_as(&rs, Kind::Column).unwrap();
    assert_eq!((fold_other(&mut c, Fold::Top(5)), c.categories.len()), (0, 6));
    // A pie's slices under 1.5 %.
    let rows: Vec<Vec<Cell>> = [("a", 1000), ("b", 10), ("c", 500), ("d", 5), ("e", 3)].iter().map(|(k, n)| vec![t(k), Cell::Int(*n)]).collect();
    let pie = result(&[("k", K::Text), ("n", K::Integer)], &rows);
    let mut c = draw_as(&pie, Kind::Pie).unwrap();
    assert_eq!(fold_other(&mut c, Fold::Share(0.015)), 3);
    assert_eq!(
        (c.categories.clone(), lines(&c)[0].1.clone()),
        (strings(&["a", "c", "Other"]), vec![(0.0, Some(1000.0)), (1.0, Some(500.0)), (2.0, Some(18.0))])
    );
    let mut c = draw_as(&pie, Kind::Pie).unwrap();
    assert_eq!(fold_other(&mut c, Fold::Share(0.003)), 0, "one small slice stays");
    // Other combines as the chart did: here the mean.
    let mut c = build(&pie, None, Choice { kind: Some(Kind::Bar), combine: Some(Combine::Avg), ..Choice::default() }).unwrap();
    fold_other(&mut c, Fold::Top(2));
    assert_eq!(lines(&c)[0].1.last(), Some(&(2.0, Some(6.0))));
    // Not on another x, nor on running totals.
    let mut c = draw(&hits());
    assert_eq!(fold_other(&mut c, Fold::Top(1)), 0);
    let mut c = build(&rs, None, Choice { accumulate: Some(true), ..Choice::default() }).unwrap();
    assert_eq!(fold_other(&mut c, Fold::Top(1)), 0);
}
