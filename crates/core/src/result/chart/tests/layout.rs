//! Which columns a chart draws from, by the rules of its kind and the columns named; the kinds
//! that fit a result and the roles each column can take.

use super::*;

/// A PostgreSQL `GROUP BY date_trunc('hour', t)` draws as a KQL `bin(t, 1h)`: a timestamp
/// column and a count; a value with an offset is placed by its instant; a decimal sent as text
/// is a number.
#[test]
fn a_sql_result_draws_as_kql_does() {
    let rows = [vec![t("2024-02-29 13:00:00"), Cell::Int(4), t("1.50")], vec![t("2024-02-29 12:00:00"), Cell::Int(2), t("-0.5")]];
    let rs = result(&[("hour", K::Timestamp), ("count", K::Integer), ("avg", K::Decimal)], &rows);
    assert_eq!(default_kind(&rs), Kind::Time);
    let c = draw(&rs);
    assert_eq!(lines(&c), [("count", vec![(0.0, Some(2.0)), (H, Some(4.0))]), ("avg", vec![(0.0, Some(-0.5)), (H, Some(1.5))])]);
    assert_eq!(c.time_base, time_ticks(K::TimestampTz, t("2024-02-29T12:00:00Z")).unwrap());

    let tz = result(
        &[("at", K::TimestampTz), ("n", K::Integer)],
        &[vec![t("2024-02-29 14:00:00+01"), Cell::Int(1)], vec![t("2024-02-29 12:30:00+00"), Cell::Int(2)]],
    );
    assert_eq!(lines(&draw(&tz)), [("n", vec![(0.0, Some(2.0)), (0.5 * H, Some(1.0))])]);

    // SQLite's expressions have no declared type: their values tell what they hold.
    let sqlite = result(&[("d", K::Other), ("n", K::Other)], &[vec![t("2024-01-02"), Cell::Int(3)], vec![t("2024-01-01"), Cell::Float(1.5)]]);
    assert_eq!(default_kind(&sqlite), Kind::Column);
    let c = draw(&sqlite);
    assert_eq!((c.x_kind, c.categories.clone()), (XKind::Text, vec!["2024-01-02".to_string(), "2024-01-01".into()]));
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(3.0)), (1.0, Some(1.5))])]);
}

/// `make-series … on timestamp step 1h by Name`: a row per series, with arrays of times and of
/// values; each row is a series per y column, its points zipped from the arrays.
#[test]
fn make_series_arrays() {
    let times = r#"["2026-01-01T00:00:00.0000000Z","2026-01-01T01:00:00.0000000Z","2026-01-01T02:00:00.0000000Z"]"#;
    let rows = [vec![t("a"), t("[1,2,null]"), t("[0.5,0.5,0.5]"), t(times)], vec![t("b"), t(r#"[3,"NaN",5]"#), t("[1]"), t(times)]];
    let rs = rendered(result(&[("Name", K::Text), ("count_", K::Json), ("avg_", K::Json), ("timestamp", K::Json)], &rows), r#"{"visualization":"timechart"}"#);
    let c = draw(&rs);
    assert_eq!((c.kind, c.x_kind, c.x_column), (Kind::Time, XKind::Time, 3));
    assert_eq!(c.time_base, time_ticks(K::TimestampTz, t("2026-01-01T00:00:00Z")).unwrap());
    assert_eq!(
        lines(&c),
        [
            ("a: count_", vec![(0.0, Some(1.0)), (H, Some(2.0)), (2.0 * H, None)]),
            ("a: avg_", vec![(0.0, Some(0.5)), (H, Some(0.5)), (2.0 * H, Some(0.5))]),
            ("b: count_", vec![(0.0, Some(3.0)), (H, None), (2.0 * H, Some(5.0))]),
            ("b: avg_", vec![(0.0, Some(1.0)), (H, None), (2.0 * H, None)]),
        ]
    );
    assert!(c.series[2].points.iter().all(|p| p.row == 1));
    assert_eq!(default_kind(&result(&[("Name", K::Text), ("count_", K::Json), ("timestamp", K::Json)], &[vec![t("a"), t("[1]"), t(times)]])), Kind::Time);
    // Without a series column, a series per y column; yColumns picks among the arrays.
    let one = rendered(
        result(&[("count_", K::Json), ("timestamp", K::Json)], &[vec![t("[1,2,3]"), t(times)]]),
        r#"{"visualization":"areachart","yColumns":["count_"]}"#,
    );
    assert_eq!(lines(&draw(&one)), [("count_", vec![(0.0, Some(1.0)), (H, Some(2.0)), (2.0 * H, Some(3.0))])]);
    // An x array of numbers, named by xColumn.
    let numbers = rendered(result(&[("x", K::Json), ("y", K::Json)], &[vec![t("[1, 2.5]"), t("[4, 5]")]]), r#"{"visualization":"linechart","xColumn":"x"}"#);
    let c = draw(&numbers);
    assert_eq!((c.x_kind, lines(&c)), (XKind::Number, vec![("y", vec![(1.0, Some(4.0)), (2.5, Some(5.0))])]));
}

/// A result without an x or a y for the kind is an explanation of which column is missing.
#[test]
fn no_x_or_no_y_says_which() {
    let text_count = result(&[("Name", K::Text), ("count_", K::Integer)], &[vec![t("a"), Cell::Int(1)]]);
    let err = draw_as(&text_count, Kind::Time).unwrap_err();
    assert_eq!(err, "This result has no time column: a time chart draws over times.");
    assert!(draw_as(&text_count, Kind::Area).unwrap_err().starts_with("An area chart takes x"));
    for kind in [Kind::Area, Kind::Line, Kind::Scatter] {
        let err = draw_as(&text_count, kind).unwrap_err();
        assert_eq!(err, format!("{} takes x from the first column, Name, which holds text: it needs numbers or times.", kind.a_words_capital()));
    }
    let texts = result(&[("Name", K::Text), ("Other", K::Text)], &[vec![t("a"), t("b")]]);
    assert_eq!(draw_as(&texts, Kind::Column).unwrap_err(), "No column besides Name holds numbers.");
    let times = result(&[("t", K::TimestampTz), ("ok", K::Bool)], &[vec![t("2026-01-01T00:00:00Z"), Cell::Bool(true)]]);
    assert_eq!(default_kind(&times), Kind::Time);
    assert_eq!(build(&times, None, Choice::default()).unwrap_err(), "No column besides t holds numbers.");
    let one = result(&[("Name", K::Text)], &[vec![t("a")]]);
    assert_eq!(draw_as(&one, Kind::Pie).unwrap_err(), "The result has one column: a pie chart takes the slices' sizes from a second one.");
    assert_eq!(draw_as(&texts, Kind::Pie).unwrap_err(), "Other holds text, not numbers for the slices' sizes.");
    assert_eq!(draw_as(&result(&[], &[]), Kind::Column).unwrap_err(), "The result has no columns.");

    let named = |json: &str| build(&rendered(text_count.clone(), json), None, Choice::default()).unwrap_err();
    assert_eq!(named(r#"{"visualization":"columnchart","xColumn":"Nope"}"#), "The result has no column Nope, which xColumn names.");
    assert_eq!(named(r#"{"visualization":"columnchart","yColumns":["count_","Nope"]}"#), "The result has no column Nope, which yColumns names.");
    assert_eq!(named(r#"{"visualization":"columnchart","series":["Nope"]}"#), "The result has no column Nope, which series names.");
    assert_eq!(named(r#"{"visualization":"columnchart","yColumns":["Name"]}"#), "Name holds text, not numbers.");
    assert_eq!(named(r#"{"visualization":"linechart","xColumn":"Name"}"#), "A line chart needs numbers or times along x, and Name holds text.");
    assert_eq!(named(r#"{"visualization":"timechart","xColumn":"count_"}"#), "A time chart needs times along x, and count_ holds numbers.");
}

/// `xColumn`, `yColumns` and `series` override the rules; several series columns join into
/// one name.
#[test]
fn named_columns_override_the_rules() {
    // Azure Data Explorer's sine and cosine: x is not the first column.
    let rows: Vec<Vec<Cell>> = [-1.0f64, 0.0, 1.0].iter().map(|&x| vec![Cell::Float(x.sin()), Cell::Float(x.cos()), Cell::Float(x)]).collect();
    let rs = result(&[("sin", K::Float), ("cos", K::Float), ("x", K::Float)], &rows);
    let c = draw(&rendered(rs.clone(), r#"{"visualization":"linechart","xColumn":"x","yColumns":["cos"]}"#));
    assert_eq!((c.x_column, c.x_kind), (2, XKind::Number));
    assert_eq!(lines(&c), [("cos", vec![(-1.0, Some(1f64.cos())), (0.0, Some(1.0)), (1.0, Some(1f64.cos()))])]);
    let c = draw(&rendered(rs, r#"{"visualization":"linechart","xColumn":"x"}"#));
    assert_eq!(c.series.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["sin", "cos"]);

    let rows = [
        vec![t("2026-01-01T00:00:00Z"), t("eu"), Cell::Int(200), Cell::Int(1)],
        vec![t("2026-01-01T00:00:00Z"), t("us"), Cell::Int(500), Cell::Int(2)],
        vec![t("2026-01-01T01:00:00Z"), t("eu"), Cell::Int(200), Cell::Int(3)],
    ];
    let rs = result(&[("t", K::TimestampTz), ("region", K::Text), ("status", K::Integer), ("n", K::Integer)], &rows);
    // Without names, the status is a y column of its own.
    assert_eq!(draw(&rs).series.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["eu: status", "eu: n", "us: status", "us: n"]);
    let c = draw(&rendered(rs, r#"{"visualization":"timechart","series":["region","status"]}"#));
    assert_eq!(lines(&c), [("eu, 200", vec![(0.0, Some(1.0)), (H, Some(3.0))]), ("us, 500", vec![(0.0, Some(2.0))])]);
}

/// A column of no declared type (SQLite's `count(*)`) and a JSON column are read by their
/// first value in the whole result, not among the rows given: a filter that leaves no row, or
/// only rows where they are NULL, draws the same columns as x and y, with no points.
#[test]
fn untyped_columns_by_the_whole_result() {
    let rows = [vec![t("2026-12-03 08:00:00"), Cell::Null, t("[1, 2]")], vec![t("2026-12-03 09:00:00"), Cell::Int(5), Cell::Null]];
    let rs = result(&[("ts", K::Timestamp), ("count(*)", K::Other), ("arr", K::Json)], &rows);
    assert_eq!(default_kind(&rs), Kind::Time);
    let c = build(&rs, Some(&[]), Choice::default()).unwrap();
    assert_eq!((c.kind, c.x_kind, c.series.len()), (Kind::Time, XKind::Time, 0));
    let c = build(&rs, Some(&[0]), Choice::default()).unwrap();
    assert_eq!(lines(&c), [("count(*)", vec![(0.0, None)])], "the NULL is a gap");
}

/// A column holding JSON arrays of timestamps does not switch the chart into `make-series`
/// array mode unless there are also numeric array y columns.
#[test]
fn timestamp_array_column_does_not_hijack_scalar_charts() {
    let rows = [
        vec![t("api"), Cell::Int(12), t(r#"["2026-01-01T00:00:00Z","2026-01-01T01:00:00Z"]"#)],
        vec![t("web"), Cell::Int(7), t(r#"["2026-01-01T02:00:00Z"]"#)],
    ];
    let rs = result(&[("Name", K::Text), ("Count", K::Integer), ("Seen", K::Json)], &rows);
    assert_eq!(default_kind(&rs), Kind::Column);
    let c = build(&rs, None, Choice::default()).unwrap();
    assert_eq!((c.kind, c.x_column), (Kind::Column, 0));
    assert_eq!(lines(&c), [("Count", vec![(0.0, Some(12.0)), (1.0, Some(7.0))])]);
}

/// The choice's columns and running total win over the hint's `xColumn`, `yColumns`, `series`
/// and `accumulate`, property by property; an empty list of series columns draws none.
#[test]
fn the_choice_names_columns_over_the_hint() {
    let sales = sales();
    let c = draw_as(&sales, Kind::Column).unwrap();
    assert_eq!((names(&c), c.categories.clone()), (vec!["q1", "q2", "q3", "q4"], strings(&["North", "South", "East"])));
    assert_eq!((c.y_columns.clone(), c.series_columns.clone(), c.named.clone()), (vec![1, 2, 3, 4], vec![], Named::default()));

    let pick = Choice { y_columns: Some(strings(&["q4", "q2"])), ..Choice::default() };
    let c = build(&sales, None, pick.clone()).unwrap();
    assert_eq!((names(&c), c.y_columns.clone()), (vec!["q4", "q2"], vec![4, 2]));
    assert_eq!(c.named, Named { ys: strings(&["q4", "q2"]), ..Named::default() });
    // Over the hint's yColumns, which still holds where the choice names nothing.
    let hinted = rendered(sales.clone(), r#"{"visualization":"columnchart","yColumns":["q1"],"accumulate":true}"#);
    assert_eq!(names(&draw(&hinted)), ["q1"]);
    let c = build(&hinted, None, pick).unwrap();
    assert_eq!(names(&c), ["q4", "q2"]);
    assert_eq!(lines(&c)[0].1, [(0.0, Some(40.0)), (1.0, Some(45.0)), (2.0, Some(45.0))], "the hint's running total");
    let c = build(&hinted, None, Choice { accumulate: Some(false), ..Choice::default() }).unwrap();
    assert_eq!((c.accumulate, lines(&c)[0].1.clone()), (false, vec![(0.0, Some(10.0)), (1.0, Some(5.0)), (2.0, Some(50.0))]));
    let c = build(&sales, None, Choice { accumulate: Some(true), y_columns: Some(strings(&["q1"])), ..Choice::default() }).unwrap();
    assert_eq!((c.accumulate, lines(&c)[0].1.clone()), (true, vec![(0.0, Some(10.0)), (1.0, Some(15.0)), (2.0, Some(65.0))]));

    // x by name: q1 along x, the region names the lines.
    let c =
        build(&sales, None, Choice { kind: Some(Kind::Line), x_column: Some("q1".into()), y_columns: Some(strings(&["q4"])), ..Choice::default() }).unwrap();
    assert_eq!((c.x_column, c.x_kind, c.series_columns.clone()), (1, XKind::Number, vec![0]));
    assert_eq!(lines(&c), [("North", vec![(10.0, Some(40.0))]), ("South", vec![(5.0, Some(5.0))]), ("East", vec![(50.0, Some(0.0))])]);

    // Series: none at all, or by name.
    let hits = hits();
    assert_eq!(names(&draw(&hits)), ["web-1", "web-2"]);
    let c = build(&hits, None, Choice { series: Some(Vec::new()), ..Choice::default() }).unwrap();
    assert_eq!((names(&c), c.series_columns.clone()), (vec!["n"], vec![]));
    let hinted = rendered(hits.clone(), r#"{"visualization":"timechart","series":["n"]}"#);
    let c = build(&hinted, None, Choice { series: Some(strings(&["host"])), ..Choice::default() }).unwrap();
    assert_eq!((names(&c), c.series_columns.clone()), (vec!["web-1", "web-2"], vec![1]));

    // A column the choice names that is not there, or that does not fit, says so.
    let nope = |choice: Choice| build(&sales, None, choice).unwrap_err();
    assert_eq!(nope(Choice { x_column: Some("Nope".into()), ..Choice::default() }), "The result has no column Nope, which xColumn names.");
    assert_eq!(nope(Choice { y_columns: Some(strings(&["region"])), ..Choice::default() }), "region holds text, not numbers.");
    assert_eq!(
        nope(Choice { kind: Some(Kind::Time), x_column: Some("region".into()), ..Choice::default() }),
        "A time chart needs times along x, and region holds text."
    );
}

/// Which kinds draw a result, with the reason for those that do not, the default first; and
/// which columns can take which part.
#[test]
fn the_kinds_that_fit() {
    let sales = sales();
    let fits = fits(&sales, &Choice::default());
    let kinds: Vec<Kind> = fits.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, [Kind::Column, Kind::Bar, Kind::Pie, Kind::Time, Kind::Line, Kind::Area, Kind::Scatter]);
    assert!(fits[..3].iter().all(|(_, f)| f.is_ok()));
    assert_eq!(fits[3].1, Err("This result has no time column: a time chart draws over times.".to_string()));
    assert_eq!(fits[4].1, Err("A line chart takes x from the first column, region, which holds text: it needs numbers or times.".to_string()));
    // The kind offered instead draws the four quarters per region.
    let c = draw_as(&sales, fits[0].0).unwrap();
    assert_eq!((c.series.len(), c.categories.len()), (4, 3));
    // The pie draws one of them, and says what it leaves out.
    assert_eq!(draw_as(&sales, Kind::Pie).unwrap().notes, ["A pie chart shows one number column (q1); q2, q3 and q4 are left out."]);
    // The choice's columns count.
    let fits_q = super::fits(&sales, &Choice { x_column: Some("q1".into()), ..Choice::default() });
    assert_eq!(fits_q.iter().find(|(k, _)| *k == Kind::Time).unwrap().1, Err("A time chart needs times along x, and q1 holds numbers.".to_string()));
    assert_eq!(fits_q.iter().filter(|(_, f)| f.is_ok()).count(), 6);

    let hits = hits();
    let fits = super::fits(&hits, &Choice::default());
    assert_eq!(fits.iter().map(|(k, _)| *k).collect::<Vec<_>>(), [Kind::Time, Kind::Line, Kind::Area, Kind::Column, Kind::Bar, Kind::Scatter, Kind::Pie]);
    assert_eq!(fits[6].1, Err("host holds text, not numbers for the slices' sizes.".to_string()));
    // The hint's kind comes first.
    let hinted = rendered(hits.clone(), r#"{"visualization":"barchart"}"#);
    assert_eq!(super::fits(&hinted, &Choice::default())[0].0, Kind::Bar);

    let r = roles(&hits, Kind::Time);
    assert_eq!(
        r.x,
        [
            Ok(()),
            Err("A time chart needs times along x, and host holds text.".to_string()),
            Err("A time chart needs times along x, and n holds numbers.".to_string())
        ]
    );
    assert_eq!(r.y, [Err("ts holds times, not numbers.".to_string()), Err("host holds text, not numbers.".to_string()), Ok(())]);
    assert_eq!(r.series, [Ok(()), Ok(()), Ok(())]);
    let r = roles(&sales, Kind::Line);
    assert_eq!(r.x[0], Err("A line chart needs numbers or times along x, and region holds text.".to_string()));
    assert!(r.x[1..].iter().all(Result::is_ok));
    let r = roles(&sales, Kind::Pie);
    assert!(r.x.iter().all(Result::is_ok));
    assert_eq!(r.series[0], Err("A pie chart has no series: its slices are the values of x.".to_string()));
    assert_eq!(r.y[0], Err("region holds text, not numbers for the slices' sizes.".to_string()));
}

/// The chart setup greys out a column for x or for y with the sentence the chart itself gives
/// when that column is named for it: one rule, so the setup never refuses a column the chart
/// would draw, or offers one it would not.
#[test]
fn the_setup_and_the_chart_follow_one_rule() {
    let hits = hits();
    let times = r#"["2026-01-01T00:00:00Z","2026-01-01T01:00:00Z"]"#;
    let made = result(&[("Name", K::Text), ("count_", K::Json), ("timestamp", K::Json)], &[vec![t("a"), t("[1,2]"), t(times)]]);
    // Of `make-series` arrays, the y columns named decide whether the rows are arrays at all,
    // which the setup cannot know column by column: x only.
    for (rs, scalar) in [(&hits, true), (&sales(), true), (&made, false)] {
        for kind in Kind::CHARTS {
            let r = roles(rs, kind);
            // A y named is checked once x is found: only where the kind draws the result.
            let draws = scalar && draw_as(rs, kind).is_ok();
            for (i, column) in rs.columns().iter().enumerate() {
                let name = Some(column.name.clone());
                if let Err(why) = &r.x[i] {
                    let built = build(rs, None, Choice { kind: Some(kind), x_column: name.clone(), ..Choice::default() });
                    assert_eq!(built.as_ref().err(), Some(why), "x {} of {kind:?}", column.name);
                }
                if let (true, Err(why)) = (draws, &r.y[i]) {
                    let built = build(rs, None, Choice { kind: Some(kind), y_columns: Some(vec![column.name.clone()]), ..Choice::default() });
                    assert_eq!(built.as_ref().err(), Some(why), "y {} of {kind:?}", column.name);
                }
            }
        }
    }
    // A pie's slices are values: arrays name none, also when the query names them for x.
    let pie = |x: &str| build(&made, None, Choice { kind: Some(Kind::Pie), x_column: Some(x.into()), ..Choice::default() });
    assert_eq!(pie("timestamp").unwrap_err(), "A pie chart names its slices by values, and timestamp holds arrays.");
    assert_eq!(roles(&made, Kind::Pie).x[2], Err("A pie chart names its slices by values, and timestamp holds arrays.".to_string()));
}

/// A pie chart without a named x column takes column 0, and rejects it when it holds arrays,
/// matching what `roles` reports.
#[test]
fn unnamed_pie_x_holding_arrays_matches_roles() {
    let rs = result(&[("arr", K::Json), ("n", K::Integer)], &[vec![t("[1, 2]"), Cell::Int(5)]]);
    let want = Err("A pie chart names its slices by values, and arr holds arrays.".to_string());
    assert_eq!(roles(&rs, Kind::Pie).x[0], want);
    assert_eq!(draw_as(&rs, Kind::Pie).map(|_| ()), want);
    let pie_fit = fits(&rs, &Choice::default()).into_iter().find(|(k, _)| *k == Kind::Pie).unwrap().1;
    assert_eq!(pie_fit, want);
}
