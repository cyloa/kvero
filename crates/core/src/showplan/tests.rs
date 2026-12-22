//! The reader on plans SQL Server 2022 wrote (`fixtures/`, taken from a container through
//! Kvero's engine: Query Store's plans, an actual plan and an `IF` batch), and on parts written
//! here for what those do not show.

use super::*;

fn plan(xml: &str) -> Plan {
    Plan::read(xml).expect("a showplan")
}

fn fixture(name: &str) -> Plan {
    let xml = match name {
        "seek_and_lookup" => include_str!("fixtures/seek_and_lookup.xml"),
        "missing_index" => include_str!("fixtures/missing_index.xml"),
        "batch_mode_join" => include_str!("fixtures/batch_mode_join.xml"),
        "implicit_conversion" => include_str!("fixtures/implicit_conversion.xml"),
        "top_n_sort" => include_str!("fixtures/top_n_sort.xml"),
        "actual_sort_spill" => include_str!("fixtures/actual_sort_spill.xml"),
        "if_then_else" => include_str!("fixtures/if_then_else.xml"),
        _ => unreachable!(),
    };
    plan(xml)
}

/// Each step as one line: its depth, operator, what it reads and its details.
fn outline(s: &Statement) -> Vec<String> {
    s.steps
        .iter()
        .map(|p| {
            let mut line = format!("{} {}", p.depth, p.physical);
            if p.lookup {
                line.push_str(" (lookup)");
            }
            if let Some(o) = &p.object {
                line.push_str(&format!(" {}.{}", o.table.as_deref().unwrap_or("?"), o.index.as_deref().unwrap_or("?")));
            }
            for d in &p.details {
                line.push_str(&format!(" | {}: {}", d.kind.word(), d.text));
            }
            line
        })
        .collect()
}

#[test]
fn only_a_showplan_is_read() {
    assert!(is_showplan(r#"<?xml version="1.0" encoding="utf-16"?><ShowPlanXML xmlns="x">"#));
    assert!(is_showplan("\u{feff}  <!-- a --><ShowPlanXML>"));
    assert!(!is_showplan("<ShowPlanXMLx>"));
    assert!(!is_showplan("<order><ShowPlanXML/></order>"));
    assert!(!is_showplan(r#"{"ShowPlanXML": 1}"#));
    assert_eq!(Plan::read("<a/>"), None);
}

#[test]
fn a_seek_and_a_key_lookup() {
    let p = fixture("seek_and_lookup");
    assert_eq!(p.statements.len(), 1);
    let s = &p.statements[0];
    assert_eq!(s.kind, "SELECT");
    assert_eq!(s.text.as_deref(), Some("SELECT o.amount, o.note FROM dbo.orders AS o WHERE o.customer = @c AND o.note <> 'q'"));
    assert_eq!(s.level.as_deref(), Some("FULL"));
    assert_eq!(s.stopped_early, None, "a good enough plan is no warning");
    assert_eq!(s.cost, Some(0.00657038));
    assert_eq!(
        outline(s),
        [
            "0 Nested Loops",
            "1 Index Seek orders.ix_customer | seek: o.customer = @c",
            "1 Clustered Index Seek (lookup) orders.PK__orders__3213E83F619C6F1B | seek: o.id = o.id | where: o.note<'q' OR o.note>'q'",
        ]
    );
    assert_eq!(s.steps[0].logical, "Inner Join");
    assert_eq!(s.steps[1].object.as_ref().and_then(|o| o.alias.as_deref()), Some("o"));
    assert_eq!(s.parameters, [Parameter { name: "@c".into(), data_type: Some("int".into()), compiled: Some("(17)".into()), runtime: None }]);
    assert!(!p.is_actual());
}

/// Each step's own cost is its subtree's less its children's, so they add up to the statement's;
/// where its children's subtrees cost more than its own (an adaptive join, which counts only the
/// way to join it expects, a hash join or a seek for each row), its own cost is nothing rather
/// than below.
#[test]
fn own_costs_add_up() {
    for name in ["seek_and_lookup", "batch_mode_join", "top_n_sort", "if_then_else", "actual_sort_spill"] {
        for s in fixture(name).statements {
            assert!(s.steps.iter().all(|p| p.own_cost.is_some_and(|c| c >= 0.0)), "{name}");
            if name == "batch_mode_join" {
                continue;
            }
            let own: f64 = s.steps.iter().filter_map(|p| p.own_cost).sum();
            let root = s.steps.first().and_then(|p| p.subtree_cost).unwrap();
            assert!((own - root).abs() < 1e-9, "{name}: {own} against {root}");
        }
    }
}

#[test]
fn a_missing_index_and_a_scan_that_reads_more_than_it_gives() {
    let p = fixture("missing_index");
    let s = &p.statements[0];
    assert_eq!(
        s.missing,
        [MissingIndex { impact: Some(99.9047), table: "dbo.orders".into(), equality: vec!["amount".into()], inequality: vec![], include: vec![] }]
    );
    assert_eq!(outline(s), ["0 Clustered Index Scan orders.PK__orders__3213E83F619C6F1B | where: orders.amount=(4711)"]);
    assert_eq!(s.steps[0].rows, Some(4.81618));
    assert_eq!(s.steps[0].rows_read, Some(300000.0));
    assert_eq!(
        s.parameters,
        [Parameter { name: "@1".into(), data_type: Some("smallint".into()), compiled: Some("(4711)".into()), runtime: None }],
        "the server made a parameter of the literal, and Query Store keeps the value it compiled for"
    );
}

#[test]
fn an_implicit_conversion() {
    let s = &fixture("implicit_conversion").statements[0];
    assert_eq!(s.warnings, ["An implicit conversion may keep the plan from seeking: CONVERT_IMPLICIT(nvarchar(20),orders.code,0)=@code"]);
}

#[test]
fn batch_mode_joins_keys_order_and_grouping() {
    let s = &fixture("batch_mode_join").statements[0];
    let o = outline(s);
    assert!(o.iter().any(|l| l.contains("Adaptive Join") && l.contains("on: o.customer = c.id")), "{o:#?}");
    assert!(o.iter().any(|l| l.contains("Sort") && l.contains("order by: c.name")), "{o:#?}");
    assert!(o.iter().any(|l| l.contains("Hash Match") && l.contains("group by: o.customer")), "{o:#?}");
    assert!(s.steps.iter().any(|p| p.batch), "batch mode on a rowstore");
    assert!(s.steps.iter().any(|p| !p.batch));
    assert_eq!(s.memory.desired_kb, Some(137608));
}

/// A join's keys are its own where another join or a hash aggregate is above it: the keys come
/// before the inputs, which hold the inner step's keys.
#[test]
fn nested_joins_keep_their_own_keys() {
    let col = |t: &str, c: &str| format!(r#"<ColumnReference Table="[{t}]" Alias="[{t}]" Column="{c}"/>"#);
    let scan = |id: u32, t: &str| {
        format!(
            r#"<RelOp NodeId="{id}" PhysicalOp="Table Scan" LogicalOp="Table Scan" EstimateRows="1" EstimatedTotalSubtreeCost="0.1"><TableScan><Object Table="[{t}]"/></TableScan></RelOp>"#
        )
    };
    let xml = format!(
        r#"<ShowPlanXML><BatchSequence><Batch><Statements><StmtSimple StatementType="SELECT"><QueryPlan>
        <RelOp NodeId="0" PhysicalOp="Hash Match" LogicalOp="Aggregate" EstimateRows="1" EstimatedTotalSubtreeCost="1">
          <Hash><HashKeysBuild>{g}</HashKeysBuild>
            <RelOp NodeId="1" PhysicalOp="Hash Match" LogicalOp="Inner Join" EstimateRows="1" EstimatedTotalSubtreeCost="0.8">
              <Hash><HashKeysBuild>{ax}</HashKeysBuild><HashKeysProbe>{bx}</HashKeysProbe>
                {a}
                <RelOp NodeId="3" PhysicalOp="Merge Join" LogicalOp="Inner Join" EstimateRows="1" EstimatedTotalSubtreeCost="0.4">
                  <Merge><InnerSideJoinColumns>{cy}</InnerSideJoinColumns><OuterSideJoinColumns>{by}</OuterSideJoinColumns>{b}{c}</Merge>
                </RelOp>
              </Hash>
            </RelOp>
          </Hash>
        </RelOp>
        </QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#,
        g = col("a", "g"),
        ax = col("a", "x"),
        bx = col("b", "x"),
        cy = col("c", "y"),
        by = col("b", "y"),
        a = scan(2, "a"),
        b = scan(4, "b"),
        c = scan(5, "c"),
    );
    let o = outline(&plan(&xml).statements[0]);
    assert_eq!(
        o,
        [
            "0 Hash Match | group by: a.g", "1 Hash Match | on: a.x = b.x", "2 Table Scan a.?", "2 Merge Join | on: b.y = c.y", "3 Table Scan b.?",
            "3 Table Scan c.?"
        ]
    );
}

#[test]
fn top_and_a_descending_sort() {
    let s = &fixture("top_n_sort").statements[0];
    let o = outline(s);
    assert!(o.iter().any(|l| l.contains("Top") || l.contains("Sort")), "{o:#?}");
    assert!(o.iter().any(|l| l.contains("DESC")), "{o:#?}");
}

#[test]
fn an_actual_plan_with_a_spill() {
    let p = fixture("actual_sort_spill");
    assert!(p.is_actual());
    let s = &p.statements[0];
    assert_eq!(s.ran, Some(Ran { elapsed_ms: 3073, cpu_ms: 1485 }));
    assert_eq!(s.serial_because.as_deref(), Some("MAXDOP is 1"));
    assert_eq!(s.threads, None);
    assert_eq!(s.memory, Memory { desired_kb: Some(62832), granted_kb: Some(512), used_kb: Some(512) });
    assert_eq!(s.waits.first().map(|w| (w.kind.as_str(), w.ms)), Some(("ASYNC_NETWORK_IO", 1532)), "longest first");
    let sort = &s.steps[0];
    assert_eq!(sort.physical, "Sort");
    assert_eq!(sort.warnings, ["Spilled to tempdb, level 2", "The sort did not fit its memory, 106 pages written to tempdb"]);
    assert_eq!(sort.actual.map(|a| (a.rows, a.executions)), Some((293391, 1)));
    assert_eq!(sort.details, [Detail { kind: DetailKind::OrderBy, text: "orders.note, orders.amount".into() }]);
    let scan = &s.steps[1];
    assert_eq!(scan.actual.and_then(|a| a.rows_read), Some(300000));
    assert_eq!(scan.actual.and_then(|a| a.elapsed_ms), Some(29));
}

/// The serial memory estimate differs from the parallel plan's desired grant. An operator
/// expected to run in batches can fall back to rows when the plan runs.
#[test]
fn actual_memory_and_execution_mode_take_precedence() {
    let p = plan(
        r#"<ShowPlanXML><StmtSimple><QueryPlan DegreeOfParallelism="4">
        <MemoryGrantInfo SerialDesiredMemory="1000" DesiredMemory="1500" GrantedMemory="1100"/>
        <RelOp EstimatedExecutionMode="Batch"><RunTimeInformation>
          <RunTimeCountersPerThread Thread="1" ActualExecutionMode="Row" ActualExecutions="1"/>
          <RunTimeCountersPerThread Thread="2" ActualExecutionMode="Batch" ActualExecutions="0"/>
        </RunTimeInformation></RelOp>
        <RelOp EstimatedExecutionMode="Row"><RunTimeInformation>
          <RunTimeCountersPerThread Thread="1" ActualExecutionMode="Batch" ActualExecutions="1"/>
        </RunTimeInformation></RelOp>
        <RelOp EstimatedExecutionMode="Batch"><RunTimeInformation>
          <RunTimeCountersPerThread Thread="1" ActualExecutions="1"/>
        </RunTimeInformation></RelOp>
    </QueryPlan></StmtSimple></ShowPlanXML>"#,
    );
    let s = &p.statements[0];
    assert_eq!(s.memory.desired_kb, Some(1500));
    assert_eq!(s.steps.iter().map(|p| p.batch).collect::<Vec<_>>(), [false, true, true]);
}

/// An `IF` is a statement, and so is each statement in its branches; steps nested in a scalar
/// expression's own `Condition` and `Then` stay steps of their statement.
#[test]
fn an_if_and_its_branches() {
    let p = fixture("if_then_else");
    let kinds: Vec<&str> = p.statements.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, ["COND WITH QUERY", "UPDATE", "SELECT"]);
    assert_eq!(p.statements[0].steps.iter().map(|s| s.depth).collect::<Vec<_>>(), [0, 1, 2, 2]);
    let update = &p.statements[1];
    assert_eq!(update.steps[0].physical, "Clustered Index Update");
    assert_eq!(update.steps[0].object.as_ref().and_then(|o| o.table.as_deref()), Some("orders"));
    assert_eq!(update.steps[0].depth, 0);
    assert_eq!(p.statements[2].text.as_deref(), Some("ELSE SELECT COUNT(*) FROM dbo.customers"));
}

/// Parallel plans, warnings as attributes and as elements, statistics, and an optimizer that
/// gave up: what the fixtures do not show.
#[test]
fn what_a_plan_can_say_besides() {
    let xml = r#"<ShowPlanXML><BatchSequence><Batch><Statements>
        <StmtSimple StatementText="SELECT 1&#xD;&#xA;FROM t" StatementType="SELECT" StatementOptmEarlyAbortReason="TimeOut">
        <QueryPlan DegreeOfParallelism="8" CompileTime="12">
          <Warnings><MemoryGrantWarning GrantWarningKind="Excessive Grant" RequestedMemory="9000" GrantedMemory="9000" MaxUsedMemory="40"/></Warnings>
          <RelOp NodeId="0" PhysicalOp="Parallelism" LogicalOp="Gather Streams" EstimateRows="10" EstimatedTotalSubtreeCost="2" EstimateRebinds="0" EstimateRewinds="0">
            <Parallelism>
              <RelOp NodeId="1" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="10" EstimatedTotalSubtreeCost="1.5">
                <Warnings NoJoinPredicate="true"><ColumnsWithNoStatistics><ColumnReference Table="[t]" Column="a b"/><ColumnReference Table="[t]" Column="c"/></ColumnsWithNoStatistics></Warnings>
                <NestedLoops>
                  <RelOp NodeId="2" PhysicalOp="Table Scan" LogicalOp="Table Scan" EstimateRows="2" EstimatedTotalSubtreeCost="0.5" EstimateRebinds="3" EstimateRewinds="1"><TableScan><Object Schema="[dbo]" Table="[t]"/></TableScan></RelOp>
                  <RelOp NodeId="3" PhysicalOp="Index Seek" LogicalOp="Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="0.25">
                    <IndexScan><Object Table="[u]" Index="[ix]"/>
                      <SeekPredicates>
                        <SeekPredicateNew><SeekKeys><StartRange ScanType="GE"><RangeColumns><ColumnReference Column="k"/></RangeColumns><RangeExpressions><ScalarOperator ScalarString="(1)"/></RangeExpressions></StartRange>
                          <EndRange ScanType="LT"><RangeColumns><ColumnReference Column="k"/></RangeColumns><RangeExpressions><ScalarOperator ScalarString="(9)"/></RangeExpressions></EndRange></SeekKeys></SeekPredicateNew>
                        <SeekPredicateNew><SeekKeys><Prefix ScanType="EQ"><RangeColumns><ColumnReference Column="k"/><ColumnReference Column="m"/></RangeColumns><RangeExpressions><ScalarOperator ScalarString="(20)"/><ScalarOperator ScalarString="N'x'"/></RangeExpressions></Prefix></SeekKeys></SeekPredicateNew>
                      </SeekPredicates>
                    </IndexScan>
                  </RelOp>
                </NestedLoops>
              </RelOp>
            </Parallelism>
          </RelOp>
        </QueryPlan></StmtSimple>
        <StmtSimple StatementText="SET NOCOUNT ON" StatementType="SET ON/OFF"/>
        </Statements></Batch></BatchSequence></ShowPlanXML>"#;
    let p = plan(xml);
    let s = &p.statements[0];
    assert_eq!(s.text.as_deref(), Some("SELECT 1\r\nFROM t"));
    assert_eq!(s.stopped_early.as_deref(), Some("TimeOut"));
    assert_eq!(s.threads, Some(8));
    assert_eq!(s.compile_ms, Some(12));
    assert_eq!(s.warnings, ["Memory grant: excessive grant: 9000 KB granted, 40 KB used"]);
    assert_eq!(s.steps[1].warnings, ["No join predicate: every row is joined with every row", "No statistics on t.[a b], t.c"]);
    assert_eq!(s.steps[2].executions, 5.0, "once and again for each rebind and rewind");
    assert_eq!(s.steps[2].all_rows(), Some(10.0));
    assert_eq!(s.steps[2].object.as_ref().and_then(|o| o.schema.as_deref()), Some("dbo"));
    assert_eq!(s.steps[3].details, [Detail { kind: DetailKind::Seek, text: "(k >= (1) AND k < (9)) OR (k = (20) AND m = N'x')".into() }]);
    assert_eq!(s.steps.iter().map(|p| p.own_cost.unwrap()).collect::<Vec<_>>(), [0.5, 0.75, 0.5, 0.25]);
    assert_eq!(p.statements[1].kind, "SET ON/OFF");
    assert!(p.statements[1].steps.is_empty());
}

#[test]
fn names_read_short() {
    assert_eq!(readable("[shop].[dbo].[orders].[note] as [o].[note]<'q'"), "o.note<'q'");
    assert_eq!(readable("[shop].[dbo].[orders].[amount]=(4711)"), "orders.amount=(4711)");
    assert_eq!(readable("[@c]"), "@c");
    assert_eq!(readable("[Expr1002]*(2)"), "Expr1002*(2)");
    assert_eq!(readable("[db].[s].[my table].[a]]b]>N'[x].[y]'"), "[my table].[a]]b]>N'[x].[y]'");
    assert_eq!(readable("'it''s [a]' + [t].[c]"), "'it''s [a]' + t.c");
    assert_eq!(readable("[unclosed"), "unclosed");
    assert_eq!(readable("[1st]"), "[1st]");
}

#[test]
fn server_names_in_words() {
    assert_eq!(words("SpillToTempDb"), "Spill to temp db");
    assert_eq!(serial_reason("MaxDOPSetToOne"), "MAXDOP is 1");
    assert_eq!(serial_reason("SomeNewReason"), "some new reason");
    assert_eq!(words("NoParallelDOPReason"), "No parallel DOP reason");
}

/// Warnings that a plan repeats are told once, where they first stand.
#[test]
fn a_repeated_warning_is_told_once() {
    let p = plan(concat!(
        r#"<ShowPlanXML><StmtSimple><QueryPlan><Warnings NoJoinPredicate="1" UnmatchedIndexes="true" SpatialGuess="0"/>"#,
        r#"<RelOp PhysicalOp="Sort"><Warnings NoJoinPredicate="true"><SpillToTempDb SpillLevel="1"/><SpillOccurred/>"#,
        r#"<SpillToTempDb SpillLevel="1"/></Warnings></RelOp></QueryPlan></StmtSimple></ShowPlanXML>"#
    ));
    let join = "No join predicate: every row is joined with every row";
    assert_eq!(p.statements[0].warnings, [join, "A filtered index could not be used, as the statement has parameters"]);
    assert_eq!(p.statements[0].steps[0].warnings, [join, "Spilled to tempdb, level 1", "Spilled to tempdb"]);
}

/// A closing tag ends the elements open inside its own; one that none is open for ends nothing.
#[test]
fn closing_tags_that_do_not_fit() {
    let p = plan(concat!(
        r#"<ShowPlanXML><StmtSimple StatementText="a"><QueryPlan></x></StmtCond><RelOp PhysicalOp="Sort"><Sort></RelOp></RelOp>"#,
        r#"<RelOp PhysicalOp="Top"/></StmtSimple></QueryPlan><StmtSimple StatementText="b"/></ShowPlanXML>"#
    ));
    let steps: Vec<(u32, &str)> = p.statements[0].steps.iter().map(|s| (s.depth, s.physical.as_str())).collect();
    assert_eq!((steps, p.statements.len()), (vec![(0, "Sort"), (0, "Top")], 2));
}

/// Text that only begins as a plan does takes time in proportion to its length, whatever goes
/// on repeating in it: the window waits for a cell of up to 1 MB. Looking again through what was
/// read, once for each part, most of these took seconds to minutes, and the nested ranges more
/// memory than a machine has. The bound is generous for a slow machine and a debug build.
#[test]
fn a_text_like_a_plan_costs_its_length() {
    const LEN: usize = 1 << 20;
    // `part` as often as fits into `LEN`, `#` in it a number of its own each time.
    let many = |part: &str, len: usize| {
        let mut out = String::with_capacity(len + 64);
        let mut n = 0;
        while out.len() < len {
            out.push_str(&part.replace('#', &n.to_string()));
            n += 1;
        }
        out
    };
    let long = "x".repeat(LEN / 2);
    let step = r#"<ShowPlanXML><StmtSimple><QueryPlan><RelOp PhysicalOp="Sort">"#;
    let texts = [
        ("entities without an end", format!(r#"<ShowPlanXML a="{}"/>"#, "&".repeat(LEN))),
        ("attributes that say yes", format!(r#"{step}<Warnings {}/>"#, many(r#"a#="1" "#, LEN))),
        ("warnings", format!("{step}<Warnings>{}", many(r#"<PlanAffectingConvert Expression="e#"/>"#, LEN))),
        ("closing tags that none is open for", format!("<ShowPlanXML>{}{}", "<a>".repeat(LEN / 6), "</b>".repeat(LEN / 8))),
        ("elements in one of a long name", format!("<ShowPlanXML><{long}>{}", "<b/>".repeat(LEN / 8))),
        (
            "keys of nested ranges",
            format!(
                "{step}<Sort><SeekPredicates>{}<RangeColumns>{}</RangeColumns><RangeExpressions>{}</RangeExpressions>{}",
                "<Prefix>".repeat(LEN / 48),
                "<ColumnReference/>".repeat(LEN / 72),
                "<ScalarOperator/>".repeat(LEN / 72),
                "</Prefix>".repeat(LEN / 48),
            ),
        ),
        (
            "keys of a step with a long name",
            format!(r#"<ShowPlanXML><StmtSimple><QueryPlan><RelOp LogicalOp="{long}"><Hash><HashKeysBuild>{}"#, "<ColumnReference/>".repeat(LEN / 36)),
        ),
        (
            "lists after many details",
            format!(
                "{step}<Sort>{}<GroupBy>{}",
                many("<Predicate><ScalarOperator ScalarString='#'/></Predicate>", LEN / 2),
                "<ColumnReference/>".repeat(LEN / 36)
            ),
        ),
    ];
    for (what, text) in texts {
        let started = std::time::Instant::now();
        assert!(Plan::read(&text).is_some(), "{what}");
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{what}: 1 MB took {took:?}");
    }
}
