//! The render hint: as the service sends it and as a SQL comment writes it, the properties the
//! chart takes from it and those it says it does not draw, and the hint a chart writes back.

use super::*;

#[test]
fn render_objects_as_the_service_sends_them() {
    let r = Render::from_json(&serde_json::from_str(RENDER_LA).unwrap()).unwrap();
    assert_eq!(
        r,
        Render {
            visualization: "timechart".into(),
            title: Some("T".into()),
            kind: Some(Ok(Stacking::Stacked)),
            series: vec!["s".into()],
            y_split: Some(Ok(YSplit::Panels)),
            ..Render::default()
        }
    );
    assert_eq!(r.kind(), Some(Kind::Time));
    assert_eq!(r.stacking(), Some(Stacking::Stacked));
    // Without `render` the object is there, all null: no hint.
    assert_eq!(Render::from_json(&serde_json::from_str(NO_RENDER).unwrap()), None);
    for other in ["null", "[]", "\"timechart\"", "{}", r#"{"visualization":"  "}"#] {
        assert_eq!(Render::from_json(&serde_json::from_str(other).unwrap()), None, "{other}");
    }
}

/// Unknown keys, wrong types and numbers or flags as text do not fail the object: a property of
/// the wrong type counts as not set.
#[test]
fn render_objects_read_leniently() {
    let r = Render::from_json(&serde_json::json!({
        "visualization": "ColumnChart",
        "title": 5,
        "accumulate": "true",
        "isQuerySorted": 1,
        "series": "a, b",
        "yMin": "10",
        "yMax": 5.5,
        "xColumn": ["x"],
        "ycolumns": ["c", 7, "d"],
        "legend": "hidden",
        "anomalyColumns": {"a": 1},
        "somethingNew": [1, 2],
    }))
    .unwrap();
    assert_eq!(
        r,
        Render {
            visualization: "ColumnChart".into(),
            title: Some("5".into()),
            accumulate: true,
            is_query_sorted: true,
            series: vec!["a".into(), "b".into()],
            y_min: Some(10.0),
            y_max: Some(5.5),
            y_columns: vec!["c".into(), "d".into()],
            legend: Some(Ok(Legend::Hidden)),
            ..Render::default()
        }
    );
    assert_eq!(r.kind(), Some(Kind::Column));
    for (v, kind, stacking) in [
        ("stackedareachart", Some(Kind::Area), Some(Stacking::Stacked)),
        ("anomalychart", Some(Kind::Time), None),
        ("table", Some(Kind::Table), None),
        ("card", None, None),
        ("treemap", None, None),
    ] {
        let r = Render { visualization: v.into(), ..Render::default() };
        assert_eq!((r.kind(), r.stacking()), (kind, stacking), "{v}");
    }
}

#[test]
fn kinds_and_stackings_by_name() {
    for k in Kind::CHARTS.into_iter().chain([Kind::Table]) {
        assert_eq!(Kind::parse(&k.key().to_uppercase()), Some(k));
    }
    assert_eq!(Kind::parse("card"), None);
    assert_eq!(Stacking::parse("default"), Some(Stacking::Unstacked));
    for s in Stacking::ALL {
        assert_eq!(Stacking::parse(s.key()), Some(s));
    }
    assert_eq!(Stacking::parse("map"), None);
    assert_eq!(Kind::ALL.len(), Kind::CHARTS.len() + 1, "the charts and the table");
    assert_eq!((Kind::Area.a_words(), Kind::Pie.a_words_capital()), ("an area chart".to_string(), "A pie chart".to_string()));
}

/// A property that takes one of a few words is read once, in any case, into its value; one
/// that is none of them keeps its text, which the chart's note names and the comment writes
/// back as it was.
#[test]
fn word_properties_are_read_once() {
    let r = Render::from_json(&serde_json::json!({
        "visualization": "linechart",
        "kind": "Stacked100",
        "legend": "HIDDEN",
        "xAxis": " log ",
        "yAxis": "linear",
        "ySplit": "Panels",
        "combine": "Average",
        "order": "sideways",
    }))
    .unwrap();
    assert_eq!((r.kind.clone(), r.legend.clone()), (Some(Ok(Stacking::Stacked100)), Some(Ok(Legend::Hidden))));
    assert_eq!((r.x_axis.clone(), r.y_axis.clone(), r.y_split.clone()), (Some(Ok(Axis::Log)), Some(Ok(Axis::Linear)), Some(Ok(YSplit::Panels))));
    assert_eq!((r.combine.clone(), r.order.clone()), (Some(Ok(Combine::Avg)), Some(Err("sideways".to_string()))));
    assert_eq!(
        r.to_comment(),
        "-- render linechart with (kind=stacked100, combine=avg, order=sideways, legend=hidden, xAxis=log, yAxis=linear, ySplit=panels)"
    );
    let mut rs = hits();
    rs.set_render(Some(Arc::new(r)));
    let c = draw(&rs);
    assert_eq!((c.legend_hidden, c.panels, c.combine), (true, true, Some(Combine::Avg)));
    assert_eq!(
        c.notes,
        [
            "kind=stacked100 stacks area, column and bar charts only: this line chart is not stacked.",
            "order=sideways is not drawn.",
            "xAxis=log needs numbers along x: the x axis is linear."
        ]
    );
}

/// `render-la`: a time chart of `v` by `t`, a line per value of `s`, sorted by x; `kind=stacked`
/// does not stack a time chart, which the chart says, and `ySplit=panels` asks for panels.
#[test]
fn the_recorded_render_answer() {
    let rows = [
        ("2026-01-01T00:00:00Z", "am", 0),
        ("2026-01-01T06:00:00Z", "am", 6),
        ("2026-01-01T12:00:00Z", "pm", 12),
        ("2026-01-01T18:00:00Z", "pm", 18),
        ("2026-01-02T00:00:00Z", "am", 0),
    ];
    let rows: Vec<Vec<Cell>> = rows.iter().map(|(a, b, c)| vec![t(a), t(b), Cell::Int(*c)]).collect();
    let rs = rendered(result(&[("t", K::TimestampTz), ("s", K::Text), ("v", K::Integer)], &rows), RENDER_LA);
    let c = draw(&rs);
    assert_eq!((c.kind, c.stacking, c.x_kind, c.x_column, c.x_name.as_str()), (Kind::Time, Stacking::Unstacked, XKind::Time, 0, "t"));
    assert_eq!(c.time_base, UNIX_EPOCH_TICKS + 1_767_225_600 * TICKS_PER_SECOND);
    assert_eq!(c.ticks(6.0 * H), time_ticks(K::TimestampTz, t("2026-01-01T06:00:00Z")).unwrap());
    assert_eq!(
        lines(&c),
        [("am", vec![(0.0, Some(0.0)), (6.0 * H, Some(6.0)), (24.0 * H, Some(0.0))]), ("pm", vec![(12.0 * H, Some(12.0)), (18.0 * H, Some(18.0))])]
    );
    assert_eq!(c.series[1].points.iter().map(|p| p.row).collect::<Vec<_>>(), [2, 3]);
    assert!(c.series.iter().all(|s| s.y_column == 2));
    assert_eq!(c.title.as_deref(), Some("T"));
    assert_eq!((c.y_min, c.y_max, c.legend_hidden), (None, None, false));
    assert_eq!(c.notes, ["kind=stacked stacks area, column and bar charts only: this time chart is not stacked."]);
    assert!(c.panels);
    assert_eq!((c.y_columns.clone(), c.series_columns.clone(), c.x_repeats), (vec![2], vec![1], false));
    // The user's choice of stacking says nothing of the query's.
    let c = build(&rs, None, Choice { kind: Some(Kind::Area), stacking: None, ..Choice::default() }).unwrap();
    assert_eq!((c.kind, c.stacking), (Kind::Area, Stacking::Stacked));
    assert!(c.notes.is_empty());
    // ySplit=axes is not drawn.
    let axes = rendered(
        result(&[("t", K::TimestampTz), ("v", K::Integer)], &[vec![t("2026-01-01T00:00:00Z"), Cell::Int(1)]]),
        r#"{"visualization":"timechart","ySplit":"axes"}"#,
    );
    let c = draw(&axes);
    assert_eq!((c.panels, c.notes.clone()), (false, vec!["ySplit=axes is not drawn: the series share one y axis.".to_string()]));
}

/// The render page's example: `summarize avg(Val) by Computer, bin(TimeGenerated, 1h) | render
/// timechart`. x is the first column of times, wherever it stands; the text column names the
/// lines; the rows of each are sorted by x.
#[test]
fn the_render_page_example() {
    let rows = [
        ("DC00", "2026-01-01T02:00:00Z", 3.5),
        ("DC00", "2026-01-01T00:00:00Z", 1.5),
        ("DC01", "2026-01-01T00:00:00Z", 10.0),
        ("DC00", "2026-01-01T01:00:00Z", 2.5),
        ("DC01", "2026-01-01T01:00:00Z", 20.0),
    ];
    let rows: Vec<Vec<Cell>> = rows.iter().map(|(a, b, c)| vec![t(a), t(b), Cell::Float(*c)]).collect();
    let rs = rendered(result(&[("Computer", K::Text), ("TimeGenerated", K::TimestampTz), ("avg_Val", K::Float)], &rows), r#"{"visualization":"timechart"}"#);
    let c = draw(&rs);
    assert_eq!((c.kind, c.x_column), (Kind::Time, 1));
    assert_eq!(lines(&c), [("DC00", vec![(0.0, Some(1.5)), (H, Some(2.5)), (2.0 * H, Some(3.5))]), ("DC01", vec![(0.0, Some(10.0)), (H, Some(20.0))])]);
    assert_eq!(c.series[0].points.iter().map(|p| p.row).collect::<Vec<_>>(), [1, 3, 0]);
    assert!(c.notes.is_empty());
    // F4 without a hint draws the same.
    let plain = result(&[("Computer", K::Text), ("TimeGenerated", K::TimestampTz), ("avg_Val", K::Float)], &rows);
    assert_eq!(default_kind(&plain), Kind::Time);
    assert_eq!(lines(&draw(&plain)), lines(&c));
}

/// Each property the chart takes: titles, legend, the y range, running totals, stacking; and
/// what it does not draw, which it says.
#[test]
fn the_render_properties() {
    let rows = [vec![t("a"), Cell::Int(1), Cell::Int(5)], vec![t("b"), Cell::Null, Cell::Int(6)], vec![t("c"), Cell::Int(3), Cell::Int(7)]];
    let rs = result(&[("Name", K::Text), ("n", K::Integer), ("m", K::Integer)], &rows);
    let c = build(
        &rendered(
            rs.clone(),
            r#"{"visualization":"columnchart","title":"Count","xTitle":"Name","yTitle":"Requests","legend":"hidden","yMin":"0","yMax":10,"kind":"stacked100","accumulate":true,
                "xAxis":"log","yAxis":"log","ySplit":"none","anomalyColumns":["m"]}"#,
        ),
        None,
        Choice::default(),
    )
    .unwrap();
    assert_eq!((c.kind, c.stacking), (Kind::Column, Stacking::Stacked100));
    assert_eq!((c.title.as_deref(), c.x_title.as_deref(), c.y_title.as_deref()), (Some("Count"), Some("Name"), Some("Requests")));
    assert_eq!((c.legend_hidden, c.y_min, c.y_max), (true, Some(0.0), Some(10.0)));
    assert_eq!(lines(&c), [("n", vec![(0.0, Some(1.0)), (1.0, None), (2.0, Some(4.0))]), ("m", vec![(0.0, Some(5.0)), (1.0, Some(11.0)), (2.0, Some(18.0))])]);
    assert_eq!((c.x_log, c.y_log), (false, true), "x holds names");
    assert_eq!(c.notes, ["xAxis=log needs numbers along x: the x axis is linear.", "anomalyColumns (m) is not drawn."]);
    // Log scales: x on a line over numbers; not on columns over numbers; y on no pie.
    let numbers = result(&[("size", K::Integer), ("n", K::Integer)], &[vec![Cell::Int(10), Cell::Int(1)], vec![Cell::Int(1000), Cell::Int(5)]]);
    let both = r#"{"visualization":"linechart","xAxis":"log","yAxis":"Log"}"#;
    let c = draw(&rendered(numbers.clone(), both));
    assert_eq!((c.x_log, c.y_log, c.notes.len()), (true, true, 0));
    let c = build(&rendered(numbers.clone(), both), None, Choice { kind: Some(Kind::Column), stacking: None, ..Choice::default() }).unwrap();
    assert_eq!((c.x_log, c.y_log), (false, true));
    assert_eq!(c.notes, ["xAxis=log is drawn on line, area and scatter charts: this column chart has a linear x axis."]);
    let c = build(&rendered(numbers, both), None, Choice { kind: Some(Kind::Pie), stacking: None, ..Choice::default() }).unwrap();
    assert_eq!((c.kind, c.x_kind, c.x_log, c.y_log), (Kind::Pie, XKind::Text, false, false));
    assert_eq!(c.notes, ["xAxis=log has no axis to draw on in a pie chart.", "yAxis=log has no axis to draw on in a pie chart."]);
    // The user's stacking wins; `map` is not drawn.
    let map = rendered(rs.clone(), r#"{"visualization":"barchart","kind":"map"}"#);
    let c = build(&map, None, Choice { kind: None, stacking: Some(Stacking::Stacked), ..Choice::default() }).unwrap();
    assert_eq!((c.kind, c.stacking), (Kind::Bar, Stacking::Stacked));
    assert!(c.notes.is_empty());
    assert_eq!(draw(&map).notes, ["kind=map is not drawn."]);
    assert_eq!(draw(&map).stacking, Stacking::Unstacked);
}

/// A hint Kvero does not draw gives the default kind and says so; `table` and the user's
/// choice of a table give the default kind without a word.
#[test]
fn hints_that_are_not_drawn() {
    let rs = result(&[("Name", K::Text), ("n", K::Integer)], &[vec![t("a"), Cell::Int(1)]]);
    let c = draw(&rendered(rs.clone(), r#"{"visualization":"card"}"#));
    assert_eq!((c.kind, c.notes.clone()), (Kind::Column, vec!["card is not drawn here: shown as a column chart.".to_string()]));
    let c = draw(&rendered(rs.clone(), r#"{"visualization":"table"}"#));
    assert_eq!((c.kind, c.notes.len()), (Kind::Column, 0));
    assert_eq!(draw_as(&rs, Kind::Table).unwrap().kind, Kind::Column);
    let c =
        build(&rendered(rs.clone(), r#"{"visualization":"stackedareachart"}"#), None, Choice { kind: Some(Kind::Bar), stacking: None, ..Choice::default() })
            .unwrap();
    assert_eq!((c.kind, c.stacking), (Kind::Bar, Stacking::Stacked));
    let times = result(&[("t", K::TimestampTz), ("n", K::Integer)], &[vec![t("2026-01-01T00:00:00Z"), Cell::Int(1)]]);
    let c = draw(&rendered(times, r#"{"visualization":"anomalychart","anomalyColumns":["n"]}"#));
    assert_eq!(c.kind, Kind::Time);
    assert_eq!(c.notes, ["anomalychart is drawn as a time chart, without its anomalies.", "anomalyColumns (n) is not drawn."]);
}

fn hint(sql: &str) -> Option<Render> {
    Render::from_sql(Engine::Postgres, sql)
}

/// A SQL statement's chart hint: the last comment on a line of its own that reads `render`, as
/// a `--` or a `/* */` comment; one beside code, inside a string or that only starts with the
/// word is none.
#[test]
fn chart_hints_in_sql_comments() {
    let r = hint("SELECT region, q1, q2, q3, q4 FROM sales\n-- render columnchart with (kind=stacked, title=\"Sales by quarter\")").unwrap();
    assert_eq!(
        r,
        Render { visualization: "columnchart".into(), kind: Some(Ok(Stacking::Stacked)), title: Some("Sales by quarter".into()), ..Render::default() }
    );
    assert_eq!(hint("  /* render piechart */  \nSELECT 1").unwrap().visualization, "piechart");
    let r = hint("SELECT 1\n/* render timechart with (\n  yColumns=(a, b),\n  series = host,\n  title='it\\'s'\n) */\n").unwrap();
    assert_eq!((r.y_columns.clone(), r.series.clone(), r.title.as_deref()), (strings(&["a", "b"]), strings(&["host"]), Some("it's")));
    // KQL's lists after commas, and `with` in any case.
    let r = hint("SELECT 1\n--RENDER TimeChart WITH (ycolumns=a, b, Title='x', ymin=0)").unwrap();
    assert_eq!((r.kind(), r.y_columns.clone(), r.title.clone(), r.y_min), (Some(Kind::Time), strings(&["a", "b"]), Some("x".into()), Some(0.0)));
    // Not on a line of its own.
    assert_eq!(hint("SELECT 1 -- render piechart"), None);
    assert_eq!(hint("/* render piechart */ SELECT 1"), None);
    assert_eq!(hint("SELECT 1\n/* render piechart */ /* more */"), None);
    // Several: the last that reads render.
    assert_eq!(hint("-- render piechart\nSELECT 1\n-- render barchart\n-- a note").unwrap().visualization, "barchart");
    assert_eq!(hint("-- render piechart\nSELECT 1\n-- render barchart\n/* render areachart */").unwrap().visualization, "areachart");
    // In a string, and comments that are no hint.
    assert_eq!(hint("SELECT '\n-- render piechart\n'"), None);
    assert_eq!(hint("SELECT $$\n-- render piechart\n$$"), None);
    for no in [
        "-- render this later",
        "-- rendering",
        "-- render",
        "-- render piechart with",
        "-- render piechart with (title=\"x\"",
        "-- render piechart with (title=)",
    ] {
        assert_eq!(hint(&format!("SELECT 1\n{no}")), None, "{no}");
    }
    // MySQL's `#`; nothing for KQL, whose render the service reads.
    assert_eq!(Render::from_sql(Engine::Mysql, "SELECT 1\n# render barchart").unwrap().visualization, "barchart");
    // MSSQL nests block comments, as its server does.
    assert_eq!(Render::from_sql(Engine::Mssql, "SELECT 1\n/* render barchart with (title=\"a /* b */ c\") */").unwrap().title.as_deref(), Some("a /* b */ c"));
    assert_eq!(Render::from_sql(Engine::AzureLogs, "T\n-- render barchart"), None);
    // `series=()`: no series column.
    let r = hint("SELECT 1\n-- render timechart with (series=())").unwrap();
    assert!(r.no_series && r.series.is_empty());
    // Kvero's own properties draw.
    let r = hint("SELECT 1\n-- render columnchart with (combine=avg, order=desc)").unwrap();
    assert_eq!((r.combine.clone(), r.order.clone()), (Some(Ok(Combine::Avg)), Some(Ok(Order::ValueDesc))));
    let mut rs = hits();
    rs.set_render(Some(Arc::new(r)));
    let c = draw(&rs);
    assert_eq!((c.kind, c.combine, c.order), (Kind::Column, Some(Combine::Avg), Order::ValueDesc));
    let mut rs = hits();
    rs.set_render(hint("SELECT 1\n-- render timechart with (series=())").map(Arc::new));
    assert_eq!(names(&draw(&rs)), ["n"]);
}

/// The comment a render writes reads back as the same render.
#[test]
fn hint_comments_round_trip() {
    let r = Render { visualization: "columnchart".into(), kind: Some(Ok(Stacking::Stacked)), title: Some("Sales by quarter".into()), ..Render::default() };
    assert_eq!(r.to_comment(), r#"-- render columnchart with (kind=stacked, title="Sales by quarter")"#);
    assert_eq!(Render { visualization: "piechart".into(), ..Render::default() }.to_comment(), "-- render piechart");
    let every = Render {
        visualization: "areachart".into(),
        title: Some("a \"quoted\" \\ title\nover two lines".into()),
        accumulate: true,
        is_query_sorted: false,
        kind: Some(Ok(Stacking::Stacked100)),
        legend: Some(Ok(Legend::Hidden)),
        series: strings(&["host", "region name"]),
        y_min: Some(-1.5),
        y_max: Some(1e6),
        x_axis: Some(Ok(Axis::Log)),
        x_column: Some("ts".into()),
        x_title: Some("time".into()),
        y_title: Some("requests, per hour".into()),
        y_axis: Some(Ok(Axis::Log)),
        y_columns: strings(&["n"]),
        y_split: Some(Ok(YSplit::Panels)),
        anomaly_columns: strings(&["a", "b"]),
        combine: Some(Ok(Combine::Max)),
        order: Some(Ok(Order::ValueAsc)),
        no_series: false,
    };
    let none = Render { series: Vec::new(), no_series: true, ..every.clone() };
    for r in [every, none] {
        let comment = r.to_comment();
        assert!(!comment.contains('\n'), "{comment}");
        for engine in [Engine::Postgres, Engine::Mssql, Engine::Mysql, Engine::Sqlite] {
            assert_eq!(Render::from_sql(engine, &format!("SELECT 1\n{comment}")), Some(r.clone()), "{engine:?}: {comment}");
        }
    }
}

/// The render that writes a chart into its query: what the chart draws and the choice names.
#[test]
fn the_render_of_a_chart() {
    let sales = sales();
    let choice = Choice {
        kind: Some(Kind::Column),
        stacking: Some(Stacking::Stacked),
        y_columns: Some(strings(&["q1", "q2"])),
        order: Some(Order::ValueDesc),
        ..Choice::default()
    };
    let c = build(&sales, None, choice.clone()).unwrap();
    let r = Render::of(&c, &choice, true, false);
    assert_eq!(r.to_comment(), "-- render columnchart with (kind=stacked, yColumns=(q1, q2), order=desc, yAxis=log)");
    // Drawn again from it, the chart is the same.
    let mut again = sales.clone();
    again.set_render(Some(Arc::new(r)));
    assert_eq!(lines(&draw(&again)), lines(&c));

    // The hint's columns, title and panels stay; combining is written, a pie's sum is not.
    let hits = rendered(hits(), r#"{"visualization":"timechart","title":"Hits","series":["host"],"ySplit":"panels"}"#);
    let choice = Choice { combine: Some(Combine::Sum), accumulate: Some(true), ..Choice::default() };
    let c = build(&hits, None, choice.clone()).unwrap();
    assert_eq!(
        Render::of(&c, &choice, false, c.panels).to_comment(),
        "-- render timechart with (title=\"Hits\", series=host, accumulate=true, combine=sum, ySplit=panels)"
    );
    let choice = Choice { series: Some(Vec::new()), ..Choice::default() };
    let c = build(&hits, None, choice.clone()).unwrap();
    assert_eq!(Render::of(&c, &choice, false, false).to_comment(), "-- render timechart with (title=\"Hits\", series=())");
    let pie = result(&[("k", K::Text), ("n", K::Integer)], &[vec![t("a"), Cell::Int(1)], vec![t("a"), Cell::Int(2)]]);
    let choice = Choice { kind: Some(Kind::Pie), ..Choice::default() };
    let c = build(&pie, None, choice.clone()).unwrap();
    assert_eq!(Render::of(&c, &choice, false, false).to_comment(), "-- render piechart");
}
