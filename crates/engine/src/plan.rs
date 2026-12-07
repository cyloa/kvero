//! Estimated plans for the client's `explain` (PLAN-MCP section 3), reduced to an allow-list of
//! fields: node type, relation, index, estimated rows and cost. Everything else a plan holds is
//! dropped unread: conditions, sort and group keys, output lists, messages ("Impossible WHERE
//! noticed after reading const tables"), the statement's text and SQL Server's compiled
//! parameter values. Any of them can carry literals from a view's body.
//!
//! A node's type is matched against each engine's fixed vocabulary and kept as one of those
//! words; one the list does not know becomes "other". Relation and index names are names from
//! the catalog.
//!
//! The servers' formats: PostgreSQL `EXPLAIN (FORMAT JSON, VERBOSE)` (VERBOSE for the schema of
//! each relation), MySQL `EXPLAIN FORMAT=JSON` in its first JSON format, SQL Server's showplan
//! XML, SQLite's `EXPLAIN QUERY PLAN` rows. Each driver sends its own plan statement
//! ([`Driver::explain`](crate::driver::Driver::explain)) and names its reader here for what that
//! returns ([`Driver::read_plan`](crate::driver::Driver::read_plan)). Every engine's plan is then
//! kept and read alike ([`crate::driver::explained`]): [`PlanTee`] keeps the cells of the plan
//! statement's output as text on their way to the run's sink, which for the client's `explain`
//! is the tab's grid, where the user sees the whole plan the client gets a part of.

use kvero_core::assist::shape::PlanStep;
use kvero_core::driver::{Column, Engine, Flow, Message, RunNote, Sink, Summary};
use kvero_core::result::Chunk;
use kvero_core::value::Cell;
use serde_json::Value;

/// What `explain` says for an engine without plans: Azure Monitor Logs has no plan API, and the
/// statistics of each run take its place (PLAN-APPINSIGHTS sections 1 and 9).
pub(crate) const NO_PLANS: &str = "the engine has no plans";

/// [`NO_PLANS`], with the engine that has none.
pub(crate) fn no_plans(engine: Engine) -> String {
    format!("{NO_PLANS}: {} has no plan API", engine.label())
}

/// The most of a plan's text kept for reading it.
const PLAN_LIMIT: usize = 16 * 1024 * 1024;

/// Passes a plan statement's output on to the run's sink (the tab's grid, or nothing for an
/// estimate no grid shows) and keeps its cells as text, up to [`PLAN_LIMIT`], for the driver's
/// reader.
pub(crate) struct PlanTee<'a> {
    inner: &'a mut dyn Sink,
    rows: Vec<Vec<Option<String>>>,
    bytes: usize,
    truncated: bool,
}

impl<'a> PlanTee<'a> {
    pub(crate) fn new(inner: &'a mut dyn Sink) -> PlanTee<'a> {
        PlanTee { inner, rows: Vec::new(), bytes: 0, truncated: false }
    }

    /// The cells kept, row by row.
    pub(crate) fn kept(&self) -> &[Vec<Option<String>>] {
        &self.rows
    }

    /// Whether the plan exceeded [`PLAN_LIMIT`] and stopped being kept.
    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    fn keep(&mut self, chunk: &Chunk) {
        if self.truncated {
            return;
        }
        for r in 0..chunk.rows() {
            let row_bytes: usize = (0..chunk.columns())
                .map(|c| match chunk.cell(r, c) {
                    Cell::Null => 0,
                    Cell::Text(s) => s.len(),
                    Cell::Bytes(b) => b.len(),
                    Cell::Bool(_) => 5,
                    Cell::Int(_) | Cell::Float(_) => 24,
                })
                .sum();
            if self.bytes.saturating_add(row_bytes) > PLAN_LIMIT {
                self.truncated = true;
                break;
            }
            let row: Vec<Option<String>> = (0..chunk.columns()).map(|c| cell_text(chunk.cell(r, c))).collect();
            self.bytes += row.iter().flatten().map(String::len).sum::<usize>();
            self.rows.push(row);
        }
    }
}

impl Sink for PlanTee<'_> {
    fn columns(&mut self, cols: &[Column]) {
        self.inner.columns(cols);
    }

    fn rows(&mut self, chunk: Chunk) -> Flow {
        self.keep(&chunk);
        self.inner.rows(chunk)
    }

    fn message(&mut self, m: Message) {
        self.inner.message(m);
    }

    fn done(&mut self, summary: &mut Summary) {
        self.inner.done(summary);
    }

    fn note(&mut self, note: RunNote) {
        self.inner.note(note);
    }
}

/// A cell as text, for reading a plan.
fn cell_text(v: Cell<'_>) -> Option<String> {
    match v {
        Cell::Null => None,
        Cell::Text(t) => Some(t.to_string()),
        Cell::Int(i) => Some(i.to_string()),
        Cell::Float(f) => Some(f.to_string()),
        Cell::Bool(b) => Some(b.to_string()),
        Cell::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

/// The first cell of the plan statement's rows, which holds the whole plan in PostgreSQL, MySQL
/// and SQL Server.
fn first(rows: &[Vec<Option<String>>]) -> Result<String, &'static str> {
    rows.first().and_then(|r| r.first().cloned().flatten()).ok_or("the server returned no plan")
}

/// [`first`] read as JSON.
fn json(rows: &[Vec<Option<String>>]) -> Result<Value, &'static str> {
    serde_json::from_str(&first(rows)?).map_err(|_| "the plan could not be read")
}

/// PostgreSQL's plan: the JSON of `EXPLAIN (FORMAT JSON, VERBOSE)`.
pub(crate) fn postgres(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
    postgres_json(&json(rows)?)
}

/// MySQL's plan: the JSON of `EXPLAIN FORMAT=JSON` in its first format.
pub(crate) fn mysql(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
    mysql_json(&json(rows)?)
}

/// SQL Server's plan: the showplan XML.
pub(crate) fn mssql(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
    Ok(showplan(&first(rows)?))
}

/// SQLite's plan: the rows of `EXPLAIN QUERY PLAN`.
pub(crate) fn sqlite(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
    Ok(sqlite_rows(rows))
}

/// `words` holds the static spelling of `s`, ignoring case; else "other".
fn word(words: &[&'static str], s: &str) -> &'static str {
    words.iter().find(|w| w.eq_ignore_ascii_case(s)).copied().unwrap_or("other")
}

const POSTGRES_NODES: &[&str] = &[
    "Seq Scan", "Index Scan", "Index Only Scan", "Bitmap Index Scan", "Bitmap Heap Scan", "Tid Scan", "Tid Range Scan", "Subquery Scan", "Function Scan",
    "Table Function Scan", "Values Scan", "CTE Scan", "Named Tuplestore Scan", "WorkTable Scan", "Foreign Scan", "Custom Scan", "Sample Scan", "Nested Loop",
    "Merge Join", "Hash Join", "Hash", "Sort", "Incremental Sort", "Group", "Aggregate", "WindowAgg", "Unique", "SetOp", "LockRows", "Limit", "Result",
    "ProjectSet", "ModifyTable", "Append", "Merge Append", "Recursive Union", "BitmapAnd", "BitmapOr", "Gather", "Gather Merge", "Materialize", "Memoize",
];

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        // MySQL writes costs as strings.
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn name(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

fn postgres_json(v: &Value) -> Result<Vec<PlanStep>, &'static str> {
    let root = v.get(0).and_then(|q| q.get("Plan")).ok_or("the plan could not be read")?;
    let mut out = Vec::new();
    fn walk(n: &Value, depth: u32, out: &mut Vec<PlanStep>) {
        out.push(PlanStep {
            depth,
            op: word(POSTGRES_NODES, n.get("Node Type").and_then(Value::as_str).unwrap_or("")),
            schema: name(n.get("Schema")),
            relation: name(n.get("Relation Name")),
            index: name(n.get("Index Name")),
            rows: n.get("Plan Rows").and_then(num),
            cost: n.get("Total Cost").and_then(num),
        });
        if let Some(Value::Array(kids)) = n.get("Plans") {
            for k in kids {
                walk(k, depth + 1, out);
            }
        }
    }
    walk(root, 0, &mut out);
    Ok(out)
}

const MYSQL_ACCESS: &[&str] =
    &["ALL", "index", "range", "ref", "eq_ref", "const", "system", "ref_or_null", "index_merge", "fulltext", "unique_subquery", "index_subquery"];

/// MySQL's JSON plan: a tree of operations (`nested_loop`, `ordering_operation`, …) with
/// `table` objects at its leaves. Only the operations' kind and the tables' allowed fields are
/// read.
fn mysql_json(v: &Value) -> Result<Vec<PlanStep>, &'static str> {
    let root = v.get("query_block").ok_or("the plan could not be read")?;
    let mut out = Vec::new();
    mysql_block(root, 0, &mut out);
    Ok(out)
}

/// A number MySQL writes under `cost_info`, or MariaDB right on the object (`cost`, `rows`).
fn mysql_number(o: &Value, cost_info: &[&str], mariadb: &str) -> Option<f64> {
    let info = o.get("cost_info");
    cost_info.iter().find_map(|k| info.and_then(|c| c.get(*k)).and_then(num)).or_else(|| o.get(mariadb).and_then(num))
}

fn mysql_block(b: &Value, depth: u32, out: &mut Vec<PlanStep>) {
    let cost = mysql_number(b, &["query_cost"], "cost");
    out.push(PlanStep { depth, op: "query block", schema: None, relation: None, index: None, rows: None, cost });
    mysql_parts(b, depth + 1, out);
}

const MYSQL_OPERATIONS: &[(&str, &str)] = &[
    ("ordering_operation", "sort"),
    ("grouping_operation", "group"),
    ("duplicates_removal", "distinct"),
    ("windowing", "window"),
    ("buffer_result", "buffer"),
];

/// The operations inside a block or operation object, in a fixed order.
fn mysql_parts(o: &Value, depth: u32, out: &mut Vec<PlanStep>) {
    for (key, op) in MYSQL_OPERATIONS {
        if let Some(inner) = o.get(*key) {
            out.push(PlanStep { depth, op, schema: None, relation: None, index: None, rows: None, cost: None });
            mysql_parts(inner, depth + 1, out);
        }
    }
    if let Some(Value::Array(items)) = o.get("nested_loop") {
        out.push(PlanStep { depth, op: "nested loop", schema: None, relation: None, index: None, rows: None, cost: None });
        for i in items {
            mysql_parts(i, depth + 1, out);
        }
    }
    if let Some(t) = o.get("table") {
        let cost = mysql_number(t, &["prefix_cost", "read_cost"], "cost");
        out.push(PlanStep {
            depth,
            op: word(MYSQL_ACCESS, t.get("access_type").and_then(Value::as_str).unwrap_or("")),
            schema: None,
            relation: name(t.get("table_name")),
            index: name(t.get("key")),
            rows: t.get("rows_examined_per_scan").and_then(num).or_else(|| t.get("rows").and_then(num)),
            cost,
        });
        if let Some(sub) = t.get("materialized_from_subquery") {
            out.push(PlanStep { depth: depth + 1, op: "materialized subquery", schema: None, relation: None, index: None, rows: None, cost: None });
            if let Some(b) = sub.get("query_block") {
                mysql_block(b, depth + 2, out);
            }
        }
    }
    if let Some(u) = o.get("union_result") {
        out.push(PlanStep { depth, op: "union", schema: None, relation: None, index: None, rows: None, cost: None });
        if let Some(Value::Array(specs)) = u.get("query_specifications") {
            for s in specs {
                if let Some(b) = s.get("query_block") {
                    mysql_block(b, depth + 1, out);
                }
            }
        }
    }
    for key in ["attached_subqueries", "optimized_away_subqueries", "order_by_subqueries", "select_list_subqueries"] {
        if let Some(Value::Array(subs)) = o.get(key) {
            for s in subs {
                if let Some(b) = s.get("query_block") {
                    mysql_block(b, depth, out);
                }
            }
        }
    }
}

const MSSQL_OPS: &[&str] = &[
    "Adaptive Join", "Assert", "Batch Hash Table Build", "Bitmap", "Clustered Index Scan", "Clustered Index Seek", "Columnstore Index Scan", "Compute Scalar",
    "Concatenation", "Constant Scan", "Filter", "Hash Match", "Index Scan", "Index Seek", "Index Spool", "Key Lookup", "Merge Interval", "Merge Join",
    "Nested Loops", "Parallelism", "Remote Query", "Remote Scan", "RID Lookup", "Row Count Spool", "Segment", "Sequence", "Sequence Project", "Sort", "Split",
    "Stream Aggregate", "Switch", "Table Scan", "Table Spool", "Table-valued function", "Top", "Window Aggregate", "Window Spool",
];

/// One XML tag of a showplan: its name, attributes, and whether it closes or is empty.
struct Tag<'a> {
    name: &'a str,
    attrs: Vec<(&'a str, String)>,
    closing: bool,
    empty: bool,
}

/// The tags of an XML text, in order; text between them, comments and declarations skipped.
fn tags(xml: &str) -> Vec<Tag<'_>> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        if rest.starts_with("!--") {
            rest = rest.find("-->").map_or("", |e| &rest[e + 3..]);
            continue;
        }
        if rest.starts_with('?') || rest.starts_with('!') {
            rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
            continue;
        }
        let closing = rest.starts_with('/');
        let body_start = usize::from(closing);
        // The tag ends at the first `>` outside a quoted attribute value.
        let (mut end, mut quote) = (None, None);
        for (i, c) in rest.char_indices().skip(body_start) {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, '>') => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let body = &rest[body_start..end];
        rest = &rest[end + 1..];
        let empty = body.ends_with('/');
        let body = body.trim_end_matches('/');
        let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
        let name = &body[..name_end];
        let mut attrs = Vec::new();
        let mut a = &body[name_end..];
        while let Some(eq) = a.find('=') {
            let key = a[..eq].trim();
            let after = a[eq + 1..].trim_start();
            let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
            let Some(close) = after[1..].find(q) else { break };
            attrs.push((key, unescape(&after[1..1 + close])));
            a = &after[close + 2..];
        }
        out.push(Tag { name, attrs, closing, empty });
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn attr<'t>(t: &'t Tag<'_>, key: &str) -> Option<&'t str> {
    t.attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
}

/// `[name]` as SQL Server writes names in a plan, without the brackets.
fn unbracket(s: &str) -> String {
    s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).map_or_else(|| s.to_string(), |s| s.replace("]]", "]"))
}

/// SQL Server's showplan XML: each `RelOp` is a node, nested as in the plan, and the first
/// `Object` inside it (before its own child operators) names what it reads.
fn showplan(xml: &str) -> Vec<PlanStep> {
    let mut out: Vec<PlanStep> = Vec::new();
    // Indexes into `out` of the operators open around the current tag.
    let mut open: Vec<usize> = Vec::new();
    // Of each open operator, whether a child operator started (its objects are the child's).
    let mut child_seen: Vec<bool> = Vec::new();
    for t in tags(xml) {
        match (t.name, t.closing) {
            ("RelOp", false) => {
                if let Some(c) = child_seen.last_mut() {
                    *c = true;
                }
                out.push(PlanStep {
                    depth: open.len() as u32,
                    op: word(MSSQL_OPS, attr(&t, "PhysicalOp").unwrap_or("")),
                    schema: None,
                    relation: None,
                    index: None,
                    rows: attr(&t, "EstimateRows").and_then(|v| v.parse().ok()),
                    cost: attr(&t, "EstimatedTotalSubtreeCost").and_then(|v| v.parse().ok()),
                });
                if !t.empty {
                    open.push(out.len() - 1);
                    child_seen.push(false);
                }
            }
            ("RelOp", true) => {
                open.pop();
                child_seen.pop();
            }
            ("Object", false) => {
                if let (Some(&i), Some(false)) = (open.last(), child_seen.last()) {
                    let step = &mut out[i];
                    if step.relation.is_none() {
                        step.schema = attr(&t, "Schema").map(unbracket);
                        step.relation = attr(&t, "Table").map(unbracket);
                        step.index = attr(&t, "Index").map(unbracket);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// What a line of SQLite's query plan starts with, and the word it is kept as.
const SQLITE_OPS: &[(&str, &str)] = &[
    ("SCAN CONSTANT ROW", "constant row"),
    ("SCAN", "scan"),
    ("SEARCH", "search"),
    ("USE TEMP B-TREE", "temp b-tree"),
    ("CORRELATED SCALAR SUBQUERY", "subquery"),
    ("CORRELATED LIST SUBQUERY", "subquery"),
    ("SCALAR SUBQUERY", "subquery"),
    ("LIST SUBQUERY", "subquery"),
    ("MATERIALIZE", "materialize"),
    ("CO-ROUTINE", "co-routine"),
    ("COMPOUND QUERY", "compound"),
    ("LEFT-MOST SUBQUERY", "compound"),
    ("UNION", "compound"),
    ("EXCEPT", "compound"),
    ("INTERSECT", "compound"),
    ("MULTI-INDEX OR", "multi-index or"),
    ("INDEX", "index"),
    ("BLOOM FILTER", "bloom filter"),
    ("RIGHT-JOIN", "right join"),
];

/// SQLite's plan rows (`id`, `parent`, `notused`, `detail`): the tree from the parent ids, each
/// line's first words as the node's kind, and for a scan or search its table and index.
fn sqlite_rows(rows: &[Vec<Option<String>>]) -> Vec<PlanStep> {
    let cell = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten().unwrap_or_default();
    let mut depth_of: Vec<(i64, u32)> = Vec::new();
    let mut out = Vec::new();
    for r in rows {
        let id: i64 = cell(r, 0).parse().unwrap_or(0);
        let parent: i64 = cell(r, 1).parse().unwrap_or(0);
        let depth = depth_of.iter().find(|(i, _)| *i == parent).map_or(0, |(_, d)| d + 1);
        depth_of.push((id, depth));
        let detail = cell(r, 3);
        let upper = detail.to_ascii_uppercase();
        let (op, rest) = SQLITE_OPS.iter().find(|(p, _)| upper.starts_with(p)).map_or(("other", ""), |(p, w)| (*w, detail[p.len()..].trim()));
        let (relation, index) = if matches!(op, "scan" | "search" | "bloom filter") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            let table = words.first().filter(|w| !w.eq_ignore_ascii_case("ON")).or(words.get(1)).map(|w| w.to_string());
            let index = words.iter().position(|w| w.eq_ignore_ascii_case("INDEX")).and_then(|i| words.get(i + 1)).map(|w| w.to_string());
            (table, index)
        } else {
            (None, None)
        };
        out.push(PlanStep { depth, op, schema: None, relation, index, rows: None, cost: None });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[&str]) -> Vec<Option<String>> {
        cells.iter().map(|c| Some(c.to_string())).collect()
    }

    /// Only the allowed fields come out; a filter, the output list and the statement's literals
    /// do not, whatever the node holds.
    #[test]
    fn postgres_plans_keep_the_allowed_fields() {
        let json = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Inner", "Total Cost": 120.5, "Plan Rows": 40,
            "Hash Cond": "(o.cust = c.id)", "Output": ["o.id", "'CANARY-1'::text"],
            "Plans": [
              {"Node Type": "Seq Scan", "Relation Name": "orders", "Schema": "crm", "Alias": "o", "Total Cost": 35.5,
               "Plan Rows": 2550, "Filter": "(o.email = 'CANARY-2'::text)"},
              {"Node Type": "Hash", "Plans": [{"Node Type": "Index Scan", "Index Name": "customers_pkey",
               "Relation Name": "customers", "Schema": "crm", "Index Cond": "(c.id = 5)", "Plan Rows": 1}]},
              {"Node Type": "Brand New Scan CANARY-3"}]}}]"#;
        let steps = postgres(&[row(&[json])]).unwrap();
        let shown: Vec<(u32, &str, Option<&str>, Option<&str>)> = steps.iter().map(|s| (s.depth, s.op, s.relation.as_deref(), s.index.as_deref())).collect();
        assert_eq!(
            shown,
            [
                (0, "Hash Join", None, None),
                (1, "Seq Scan", Some("orders"), None),
                (1, "Hash", None, None),
                (2, "Index Scan", Some("customers"), Some("customers_pkey")),
                (1, "other", None, None),
            ]
        );
        assert_eq!((steps[1].rows, steps[1].cost, steps[1].schema.as_deref()), (Some(2550.0), Some(35.5), Some("crm")));
        assert!(!format!("{steps:?}").contains("CANARY"));
    }

    #[test]
    fn mysql_plans_keep_the_allowed_fields() {
        let json = r#"{"query_block": {"select_id": 1, "cost_info": {"query_cost": "12.75"}, "message": "CANARY-0",
            "ordering_operation": {"using_filesort": true, "nested_loop": [
              {"table": {"table_name": "o", "access_type": "ALL", "rows_examined_per_scan": 100, "key": null,
                "cost_info": {"prefix_cost": "10.25"}, "attached_condition": "(`o`.`email` = 'CANARY-1')", "used_columns": ["id"]}},
              {"table": {"table_name": "c", "access_type": "eq_ref", "key": "PRIMARY", "rows_examined_per_scan": 1,
                "cost_info": {"prefix_cost": "12.75"}}}]}}}"#;
        let steps = mysql(&[row(&[json])]).unwrap();
        let shown: Vec<(u32, &str, Option<&str>)> = steps.iter().map(|s| (s.depth, s.op, s.relation.as_deref())).collect();
        assert_eq!(shown, [(0, "query block", None), (1, "sort", None), (2, "nested loop", None), (3, "ALL", Some("o")), (3, "eq_ref", Some("c"))]);
        assert_eq!(steps[0].cost, Some(12.75));
        assert_eq!((steps[4].index.as_deref(), steps[4].rows), (Some("PRIMARY"), Some(1.0)));
        assert!(!format!("{steps:?}").contains("CANARY"));
    }

    /// MariaDB writes its costs and rows on the objects themselves.
    #[test]
    fn mariadb_plans_read_too() {
        let json = r#"{"query_block": {"select_id": 1, "cost": 0.0123, "nested_loop": [
            {"table": {"table_name": "o", "access_type": "ALL", "loops": 1, "rows": 2, "cost": 0.01, "filtered": 100,
              "attached_condition": "o.note = 'CANARY'"}}]}}"#;
        let steps = mysql(&[row(&[json])]).unwrap();
        assert_eq!(steps[0].cost, Some(0.0123));
        assert_eq!((steps[2].relation.as_deref(), steps[2].rows, steps[2].cost), (Some("o"), Some(2.0), Some(0.01)));
        assert!(!format!("{steps:?}").contains("CANARY"));
    }

    #[test]
    fn mssql_plans_keep_the_allowed_fields() {
        let xml = r#"<?xml version="1.0" encoding="utf-16"?><ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan">
            <BatchSequence><Batch><Statements><StmtSimple StatementText="SELECT * FROM o WHERE e = 'CANARY-1'" StatementEstRows="1">
            <QueryPlan><ParameterList><ColumnReference Column="@1" ParameterCompiledValue="'CANARY-2'"/></ParameterList>
            <RelOp NodeId="0" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="3" EstimatedTotalSubtreeCost="0.0066">
              <OutputList/><NestedLoops Optimized="0">
              <RelOp NodeId="1" PhysicalOp="Clustered Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="0.0032">
                <IndexScan><Object Database="[erp]" Schema="[dbo]" Table="[orders]" Index="[PK_orders]" Alias="[o]"/>
                <SeekPredicates><ScalarOperator ScalarString="'CANARY-3'"/></SeekPredicates></IndexScan>
              </RelOp>
              <RelOp NodeId="2" PhysicalOp="Key Lookup" EstimateRows="1" EstimatedTotalSubtreeCost="0.0031">
                <IndexScan Lookup="1"><Object Database="[erp]" Schema="[sales]" Table="[a]]b]" Index="[IX]"/></IndexScan>
              </RelOp></NestedLoops></RelOp></QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#;
        let steps = mssql(&[row(&[xml])]).unwrap();
        type Shown<'a> = (u32, &'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);
        let shown: Vec<Shown> = steps.iter().map(|s| (s.depth, s.op, s.schema.as_deref(), s.relation.as_deref(), s.index.as_deref())).collect();
        assert_eq!(
            shown,
            [
                (0, "Nested Loops", None, None, None),
                (1, "Clustered Index Seek", Some("dbo"), Some("orders"), Some("PK_orders")),
                (1, "Key Lookup", Some("sales"), Some("a]b"), Some("IX")),
            ]
        );
        assert_eq!((steps[0].rows, steps[0].cost), (Some(3.0), Some(0.0066)));
        assert!(!format!("{steps:?}").contains("CANARY"));
    }

    #[test]
    fn sqlite_plans_keep_the_allowed_fields() {
        let rows = [
            row(&["2", "0", "0", "SCAN orders"]),
            row(&["4", "0", "0", "SEARCH customers USING INTEGER PRIMARY KEY (rowid=?)"]),
            row(&["7", "0", "0", "SEARCH items USING INDEX items_order (order_id=?)"]),
            row(&["9", "0", "0", "CORRELATED SCALAR SUBQUERY 3"]),
            row(&["12", "9", "0", "SCAN t USING COVERING INDEX t_ab"]),
            row(&["20", "0", "0", "USE TEMP B-TREE FOR ORDER BY"]),
        ];
        let steps = sqlite(&rows).unwrap();
        let shown: Vec<(u32, &str, Option<&str>, Option<&str>)> = steps.iter().map(|s| (s.depth, s.op, s.relation.as_deref(), s.index.as_deref())).collect();
        assert_eq!(
            shown,
            [
                (0, "scan", Some("orders"), None),
                (0, "search", Some("customers"), None),
                (0, "search", Some("items"), Some("items_order")),
                (0, "subquery", None, None),
                (1, "scan", Some("t"), Some("t_ab")),
                (0, "temp b-tree", None, None),
            ]
        );
    }

    #[test]
    fn unreadable_plans_say_so() {
        assert!(postgres(&[]).is_err());
        assert!(postgres(&[row(&["not json"])]).is_err());
        assert!(mysql(&[row(&["{}"])]).is_err());
        assert!(mssql(&[vec![None]]).is_err());
        // Azure Monitor Logs has no plan API: explain says so rather than sending anything
        // (`a_driver_without_plans_says_so` in `driver.rs`).
        assert_eq!(no_plans(Engine::AzureLogs), "the engine has no plans: Azure Monitor Logs has no plan API");
    }

    /// The tee passes everything on as it came, and keeps each cell of the rows as text.
    #[test]
    fn the_tee_passes_the_plan_on_and_keeps_its_cells() {
        #[derive(Default)]
        struct Seen {
            sets: u32,
            rows: usize,
            notes: Vec<RunNote>,
            done: bool,
        }
        impl Sink for Seen {
            fn columns(&mut self, _: &[Column]) {
                self.sets += 1;
            }
            fn rows(&mut self, chunk: Chunk) -> Flow {
                self.rows += chunk.rows();
                Flow::Continue
            }
            fn message(&mut self, _: Message) {}
            fn done(&mut self, _: &mut Summary) {
                self.done = true;
            }
            fn note(&mut self, note: RunNote) {
                self.notes.push(note);
            }
        }
        let mut seen = Seen::default();
        let mut tee = PlanTee::new(&mut seen);
        tee.columns(&[]);
        let mut b = kvero_core::result::ChunkBuilder::new(3);
        b.push_i64(2);
        b.push_null();
        b.push_text("SCAN orders");
        b.end_row();
        let _ = tee.rows(b.take().unwrap());
        tee.note(RunNote::Holding(5));
        tee.done(&mut Summary::default());
        assert_eq!(tee.kept(), [vec![Some("2".to_string()), None, Some("SCAN orders".to_string())]]);
        assert!(!tee.truncated());
        assert_eq!((seen.sets, seen.rows, seen.notes.as_slice(), seen.done), (1, 1, &[RunNote::Holding(5)][..], true));

        // A row that would exceed `PLAN_LIMIT` is not kept, and truncation is recorded.
        let mut seen2 = Seen::default();
        let mut tee2 = PlanTee::new(&mut seen2);
        let mut b = kvero_core::result::ChunkBuilder::new(1);
        b.push_text(&"x".repeat(PLAN_LIMIT + 1));
        b.end_row();
        let _ = tee2.rows(b.take().unwrap());
        assert!(tee2.truncated() && tee2.kept().is_empty());
    }
}
