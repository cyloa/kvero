//! The control socket's messages: one JSON object per line. The bridge sends
//! `{"call": n, "tool": "...", "args": {...}}`; the app answers `{"call": n, "result": {...}}`.
//!
//! [`encode_response`] is the only way an answer becomes bytes: it takes a [`Response`], whose
//! types have no field a value could go into, and writes nothing but their fields.
//!
//! [`TOOLS`] is the one list of the MCP tools, and [`is_error`] the one rule for which answers
//! are failures; the bridge (`kvero mcp`) uses both.

use serde_json::{Map, Value, json};

use crate::driver::TimeRange;

use super::{
    ColumnDesc, ColumnShape, ConnectionEntry, Description, ErrorCode, IndexPartDesc, Outcome, PlanNode, PlanRelation, Request, Response, RunShape, SafeError,
    TableDesc, refusal,
};

/// A request line, for the bridge to send.
pub fn encode_request(call: u64, r: &Request) -> String {
    let args = match r {
        Request::Hello { project, client } => json!({ "project": project, "client": client }),
        Request::ListConnections => json!({}),
        Request::Describe { connection, filter, page } => json!({ "conn": connection, "filter": filter, "page": page }),
        Request::CheckSql { connection, sql } => json!({ "conn": connection, "sql": sql }),
        Request::Explain { connection, sql, note } => json!({ "conn": connection, "sql": sql, "note": note }),
        Request::Propose { connection, sql, note, timespan } | Request::Run { connection, sql, note, timespan } => {
            json!({ "conn": connection, "sql": sql, "note": note, "timespan": timespan.map(|t| t.key()) })
        }
        Request::Cancel { call } => json!({ "call": call }),
    };
    let line = json!({ "call": call, "tool": r.tool(), "args": args });
    line.to_string()
}

/// A request line as the app reads it: the call's number and the request, or why it cannot be
/// read (with the call's number when it was there).
pub fn decode_request(line: &str) -> Result<(u64, Request), (Option<u64>, &'static str)> {
    let v: Value = serde_json::from_str(line).map_err(|_| (None, refusal::UNKNOWN_CALL))?;
    let call = v.get("call").and_then(Value::as_u64).ok_or((None, refusal::UNKNOWN_CALL))?;
    let tool = v.get("tool").and_then(Value::as_str).ok_or((Some(call), refusal::UNKNOWN_CALL))?;
    let empty = Value::Object(Map::new());
    let args = v.get("args").unwrap_or(&empty);
    let r = match tool {
        "hello" => Request::Hello { project: string(args, "project").unwrap_or_default(), client: string(args, "client") },
        "cancel" => Request::Cancel { call: args.get("call").and_then(Value::as_u64).ok_or((Some(call), refusal::BAD_ARGUMENTS))? },
        other => request_from_tool(other, args).map_err(|e| (Some(call), e))?,
    };
    Ok((call, r))
}

fn string(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

/// A tool the MCP client can call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    ListConnections,
    Describe,
    CheckSql,
    Propose,
    Explain,
    Run,
}

/// The MCP tools, in the order `tools/list` gives them. The bridge describes each, the settings
/// it prints for the client allow each, and [`request_from_tool`] reads a call of each.
pub const TOOLS: [Tool; 6] = [Tool::ListConnections, Tool::Describe, Tool::CheckSql, Tool::Propose, Tool::Explain, Tool::Run];

impl Tool {
    /// The name the client calls it by, and the request line carries.
    pub fn name(self) -> &'static str {
        match self {
            Tool::ListConnections => "list_connections",
            Tool::Describe => "describe",
            Tool::CheckSql => "check_sql",
            Tool::Propose => "propose",
            Tool::Explain => "explain",
            Tool::Run => "run",
        }
    }

    /// The tool called `name`, if there is one.
    pub fn named(name: &str) -> Option<Tool> {
        TOOLS.into_iter().find(|t| t.name() == name)
    }
}

/// The request for a call of one of the MCP tools, from its arguments as the client gave them.
pub fn request_from_tool(tool: &str, args: &Value) -> Result<Request, &'static str> {
    let need = |key: &str| string(args, key).ok_or(refusal::BAD_ARGUMENTS);
    let note = || string(args, "note").unwrap_or_default();
    // The time range of an Azure Monitor Logs query, in the form a profile's `timespan` takes.
    let timespan = || match args.get("timespan") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => TimeRange::parse(s).map(Some).ok_or(refusal::BAD_TIMESPAN),
        Some(_) => Err(refusal::BAD_TIMESPAN),
    };
    Ok(match Tool::named(tool).ok_or(refusal::UNKNOWN_CALL)? {
        Tool::ListConnections => Request::ListConnections,
        Tool::Describe => {
            let page = match args.get("page") {
                None | Some(Value::Null) => 0,
                Some(p) => p.as_u64().and_then(|p| u32::try_from(p).ok()).ok_or(refusal::BAD_ARGUMENTS)?,
            };
            Request::Describe { connection: need("conn")?, filter: string(args, "filter"), page }
        }
        Tool::CheckSql => Request::CheckSql { connection: need("conn")?, sql: need("sql")? },
        Tool::Propose => Request::Propose { connection: need("conn")?, sql: need("sql")?, note: note(), timespan: timespan()? },
        Tool::Explain => Request::Explain { connection: need("conn")?, sql: need("sql")?, note: note() },
        Tool::Run => Request::Run { connection: need("conn")?, sql: need("sql")?, note: note(), timespan: timespan()? },
    })
}

/// The answer line for call `call`. The one function the app's socket server writes with.
pub fn encode_response(call: u64, r: &Response) -> String {
    json!({ "call": call, "result": response_value(r) }).to_string()
}

/// The keys [`response_value`] writes at the top of an answer that reports that the call did
/// not do what it asked: a rejection, a cancellation, an error, a refusal. No other answer has
/// one of them there.
const FAILURES: [&str; 4] = ["rejected", "cancelled", "error", "refused"];

/// Whether an answer, as [`response_value`] wrote it, reports that the call did not do what it
/// asked, for MCP's `isError`. It reads the JSON because that is what the bridge gets from the
/// app; a line without an answer is no failure.
pub fn is_error(answer: &Value) -> bool {
    FAILURES.iter().any(|k| answer.get(k).is_some())
}

/// The JSON of an answer, as the bridge hands it to the client.
pub fn response_value(r: &Response) -> Value {
    match r {
        Response::Welcome => json!({ "welcome": true }),
        Response::Connections(list) => json!({ "connections": list.iter().map(connection).collect::<Vec<_>>() }),
        Response::Description(d) => description(d),
        Response::Checked(cols) => json!({ "ok": true, "columns": columns(cols) }),
        Response::Proposed => json!({
            "proposed": true,
            "note": "The SQL is in a new tab in Kvero, with the note on top; nothing ran. The user runs it there."
        }),
        Response::Plan(nodes) => json!({ "estimated": true, "plan": nodes.iter().map(plan_node).collect::<Vec<_>>() }),
        Response::Ran(run) => ran(run),
        Response::Rejected { reason } => json!({ "rejected": true, "reason": reason.as_ref().map(|r| r.as_str()) }),
        Response::Cancelled => json!({ "cancelled": true }),
        Response::Error(e) => json!({ "error": error(e) }),
        Response::Refused(why) => json!({ "refused": why }),
    }
}

fn connection(c: &ConnectionEntry) -> Value {
    json!({ "name": c.name.as_str(), "engine": c.engine, "env": c.env, "access": c.access })
}

fn columns(cols: &[ColumnShape]) -> Vec<Value> {
    cols.iter().map(|c| json!({ "name": c.name.as_str(), "type": c.type_name.as_str() })).collect()
}

fn column_desc(c: &ColumnDesc) -> Value {
    let mut o = Map::new();
    o.insert("name".into(), c.name.as_str().into());
    o.insert("type".into(), c.type_name.as_str().into());
    o.insert("nullable".into(), c.nullable.into());
    if let Some(k) = c.key {
        o.insert("key".into(), k.into());
    }
    if let Some(d) = &c.default {
        o.insert("default".into(), d.as_str().into());
    }
    if let Some(d) = &c.comment {
        o.insert("comment".into(), d.as_str().into());
    }
    if !c.enum_values.is_empty() {
        o.insert("enum_values".into(), c.enum_values.iter().map(|v| Value::from(v.as_str())).collect());
    }
    Value::Object(o)
}

fn table(t: &TableDesc) -> Value {
    let mut o = Map::new();
    if let Some(s) = &t.schema {
        o.insert("schema".into(), s.as_str().into());
    }
    o.insert("name".into(), t.name.as_str().into());
    o.insert("kind".into(), t.kind.into());
    if let Some(n) = t.estimated_rows {
        o.insert("estimated_rows".into(), n.into());
    }
    if let Some(cols) = &t.columns {
        o.insert("columns".into(), cols.iter().map(column_desc).collect());
        o.insert(
            "foreign_keys".into(),
            t.foreign_keys
                .iter()
                .map(|f| {
                    json!({
                        "columns": f.columns.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                        "references": {
                            "schema": f.target_schema.as_ref().map(|s| s.as_str()),
                            "table": f.target_table.as_str(),
                            "columns": f.target_columns.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                        }
                    })
                })
                .collect(),
        );
        o.insert(
            "indexes".into(),
            t.indexes
                .iter()
                .map(|i| {
                    let parts: Vec<Value> = i
                        .parts
                        .iter()
                        .map(|p| match p {
                            IndexPartDesc::Column(c) => Value::from(c.as_str()),
                            IndexPartDesc::Expression(Some(e)) => json!({ "expression": e.as_str() }),
                            IndexPartDesc::Expression(None) => json!({ "expression": null }),
                        })
                        .collect();
                    let mut ix = Map::new();
                    ix.insert("name".into(), i.name.as_str().into());
                    ix.insert("columns".into(), parts.into());
                    ix.insert("unique".into(), i.unique.into());
                    if i.primary {
                        ix.insert("primary".into(), true.into());
                    }
                    if i.partial {
                        ix.insert("partial".into(), true.into());
                    }
                    if let Some(p) = &i.predicate {
                        ix.insert("where".into(), p.as_str().into());
                    }
                    Value::Object(ix)
                })
                .collect(),
        );
    }
    if let Some(c) = &t.comment {
        o.insert("comment".into(), c.as_str().into());
    }
    if !t.checks.is_empty() {
        o.insert("checks".into(), t.checks.iter().map(|c| Value::from(c.as_str())).collect());
    }
    if let Some(d) = &t.definition {
        o.insert("definition".into(), d.as_str().into());
    }
    Value::Object(o)
}

fn description(d: &Description) -> Value {
    let mut o = Map::new();
    o.insert("tables".into(), d.tables.iter().map(table).collect());
    o.insert("matching_tables".into(), d.total.into());
    o.insert("page".into(), d.page.into());
    if let Some(n) = d.next_page {
        o.insert("next_page".into(), n.into());
    }
    if d.schemas_limited {
        o.insert("schemas_limited".into(), true.into());
    }
    Value::Object(o)
}

fn plan_node(n: &PlanNode) -> Value {
    let mut o = Map::new();
    o.insert("depth".into(), n.depth.into());
    o.insert("node".into(), n.op.into());
    match &n.relation {
        Some(PlanRelation::Named { schema, name }) => {
            let mut r = Map::new();
            if let Some(s) = schema {
                r.insert("schema".into(), s.as_str().into());
            }
            r.insert("name".into(), name.as_str().into());
            o.insert("relation".into(), Value::Object(r));
        }
        Some(PlanRelation::Hidden) => {
            o.insert("relation".into(), "hidden".into());
        }
        None => {}
    }
    if let Some(i) = &n.index {
        o.insert("index".into(), i.as_str().into());
    }
    if let Some(r) = n.rows {
        o.insert("estimated_rows".into(), r.into());
    }
    if let Some(c) = n.cost {
        o.insert("estimated_cost".into(), c.into());
    }
    Value::Object(o)
}

fn error(e: &SafeError) -> Value {
    let mut o = Map::new();
    match e.code {
        Some(ErrorCode::SqlState(s)) => {
            o.insert("sqlstate".into(), s.as_str().into());
        }
        Some(ErrorCode::Number(n)) => {
            o.insert("code".into(), n.into());
        }
        Some(ErrorCode::Kql(k)) => {
            o.insert("code".into(), k.as_str().into());
        }
        None => {}
    }
    o.insert("message".into(), e.message.into());
    if let Some(p) = e.position {
        let mut at = Map::new();
        at.insert("line".into(), p.line.into());
        if let Some(c) = p.column {
            at.insert("column".into(), c.into());
        }
        o.insert("position".into(), Value::Object(at));
    }
    if let Some(i) = &e.ident {
        o.insert("name".into(), i.as_str().into());
    }
    Value::Object(o)
}

fn ran(r: &RunShape) -> Value {
    let statements: Vec<Value> = r
        .statements
        .iter()
        .map(|s| {
            let sets: Vec<Value> = s
                .sets
                .iter()
                .map(|set| {
                    let mut o = Map::new();
                    o.insert("columns".into(), columns(&set.columns).into());
                    if let Some(n) = set.rows {
                        o.insert("rows".into(), n.into());
                    }
                    if let Some(m) = set.more {
                        o.insert("more_rows".into(), m.into());
                    }
                    Value::Object(o)
                })
                .collect();
            let outcome = match &s.outcome {
                Outcome::Ok => Value::from("ok"),
                Outcome::Cancelled => Value::from("cancelled"),
                Outcome::Error(e) => json!({ "error": error(e) }),
            };
            json!({ "result_sets": sets, "duration": s.duration.key(), "outcome": outcome, "messages": s.messages })
        })
        .collect();
    let mut o = Map::new();
    o.insert("statements".into(), statements.into());
    // A SQL run's transaction is rolled back; a KQL query has none to roll back (it reads only),
    // and its answer carries the time range instead.
    if r.range.is_none() {
        o.insert("rolled_back".into(), true.into());
    }
    if r.edited {
        o.insert("edited_by_user".into(), true.into());
    }
    if let Some(sql) = &r.sql_ran {
        o.insert("sql_ran".into(), sql.as_str().into());
    }
    // The fixed range the query ran with, in the form the tools take it; "query" for none.
    if let Some(range) = &r.range {
        o.insert("timespan".into(), range.sent.map_or_else(|| TimeRange::Query.key(), |s| s.iso()).into());
    }
    Value::Object(o)
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    #[test]
    fn requests_go_and_come_back() {
        let reqs = [
            Request::Hello { project: "/home/me/proj".into(), client: Some("claude-code".into()) },
            Request::Hello { project: "/home/me/proj".into(), client: None },
            Request::ListConnections,
            Request::Describe { connection: "shop".into(), filter: Some("ord*".into()), page: 2 },
            Request::CheckSql { connection: "shop".into(), sql: "select 1".into() },
            Request::Propose { connection: "shop".into(), sql: "select 1".into(), note: "why".into(), timespan: None },
            Request::Propose { connection: "logs".into(), sql: "T | take 1".into(), note: String::new(), timespan: TimeRange::parse("PT30M") },
            Request::Explain { connection: "shop".into(), sql: "select 1".into(), note: String::new() },
            Request::Run { connection: "shop".into(), sql: "select \"x\"\n".into(), note: "n".into(), timespan: None },
            Request::Run { connection: "logs".into(), sql: "T".into(), note: String::new(), timespan: Some(TimeRange::Query) },
            Request::Run {
                connection: "logs".into(),
                sql: "T".into(),
                note: String::new(),
                timespan: TimeRange::parse("2026-12-01T00:00:00Z/2026-12-02T00:00:00Z"),
            },
            Request::Cancel { call: 7 },
        ];
        for (i, r) in reqs.iter().enumerate() {
            let line = encode_request(i as u64, r);
            assert!(!line.contains('\n'), "one line: {line}");
            assert_eq!(decode_request(&line), Ok((i as u64, r.clone())));
        }
        // A bridge from before the client's name, and a name that is not text.
        let hello = |args: &str| decode_request(&format!(r#"{{"call":0,"tool":"hello","args":{args}}}"#));
        assert_eq!(hello(r#"{"project":"/p"}"#), Ok((0, Request::Hello { project: "/p".into(), client: None })));
        assert_eq!(hello(r#"{"project":"/p","client":7}"#), Ok((0, Request::Hello { project: "/p".into(), client: None })));
        assert_eq!(decode_request("nonsense"), Err((None, refusal::UNKNOWN_CALL)));
        assert_eq!(decode_request(r#"{"call":3,"tool":"run","args":{"conn":"x"}}"#), Err((Some(3), refusal::BAD_ARGUMENTS)));
        assert_eq!(decode_request(r#"{"call":3,"tool":"drop_everything"}"#), Err((Some(3), refusal::UNKNOWN_CALL)));
        assert_eq!(request_from_tool("describe", &json!({"conn": "a"})), Ok(Request::Describe { connection: "a".into(), filter: None, page: 0 }));
        assert_eq!(request_from_tool("describe", &json!({"conn": "a", "page": -1})), Err(refusal::BAD_ARGUMENTS));
        // The time range as the tool takes it: a duration, two times, `query`; nothing for the
        // tab's. Anything else is refused, not guessed at.
        let run = |timespan: Value| request_from_tool("run", &json!({"conn": "logs", "sql": "T", "timespan": timespan}));
        let ran_with = |timespan: Value| match run(timespan) {
            Ok(Request::Run { timespan, .. }) => Ok(timespan),
            other => Err(other),
        };
        assert_eq!(ran_with(json!("P1D")), Ok(Some(TimeRange::default())));
        assert_eq!(ran_with(json!("query")), Ok(Some(TimeRange::Query)));
        assert_eq!(ran_with(json!(null)), Ok(None));
        assert_eq!(ran_with(json!("")), Ok(None));
        assert!(matches!(ran_with(json!("2026-12-01T00:00:00Z/2026-12-02T00:00:00Z")), Ok(Some(TimeRange::Between(_)))));
        for bad in [json!("yesterday"), json!("P1M"), json!("2026-12-02T00:00:00Z/2026-12-01T00:00:00Z"), json!(86400)] {
            assert_eq!(run(bad.clone()), Err(refusal::BAD_TIMESPAN), "{bad}");
        }
        assert_eq!(request_from_tool("propose", &json!({"conn": "logs", "sql": "T", "timespan": "soon"})), Err(refusal::BAD_TIMESPAN));
    }

    #[test]
    fn answers_encode_their_fields_only() {
        let e = SafeError {
            code: Some(ErrorCode::SqlState(SqlState::parse("42703").unwrap())),
            message: "column does not exist",
            position: Some(ErrorPosition { line: 1, column: Some(8) }),
            ident: Some(Ident::from_catalog("nope")),
        };
        let line = encode_response(4, &Response::Error(e));
        assert_eq!(
            line,
            r#"{"call":4,"result":{"error":{"message":"column does not exist","name":"nope","position":{"column":8,"line":1},"sqlstate":"42703"}}}"#
        );
        let run = RunShape {
            statements: vec![StatementShape {
                sets: vec![SetShape {
                    columns: vec![ColumnShape { name: Ident::from_catalog("id"), type_name: Ident::from_catalog("int4") }],
                    rows: Some(1000),
                    more: Some(true),
                }],
                duration: DurationStep::UnderOneSecond,
                outcome: Outcome::Ok,
                messages: 2,
            }],
            sql_ran: None,
            edited: true,
            range: None,
        };
        let v = response_value(&Response::Ran(run.clone()));
        assert_eq!(v["statements"][0]["result_sets"][0]["rows"], 1000);
        assert_eq!(v["statements"][0]["duration"], "under 1 s");
        assert_eq!(v["edited_by_user"], true);
        assert!(v.get("sql_ran").is_none());
        assert!(v.get("timespan").is_none(), "an engine without time ranges says none");
        assert_eq!(v["rolled_back"], true);
        // An Azure Monitor Logs run says the fixed range it was sent with, or "query", and has no
        // transaction to roll back.
        let sent = crate::driver::AbsoluteRange::parse("2026-12-01T00:00:00Z/2026-12-02T00:00:00Z").unwrap();
        let ranged = |range| response_value(&Response::Ran(RunShape { range: Some(range), ..run.clone() }));
        let last_day = RunRange { chosen: TimeRange::default(), sent: Some(sent) };
        assert_eq!(ranged(last_day)["timespan"], "2026-12-01T00:00:00Z/2026-12-02T00:00:00Z");
        assert_eq!(ranged(RunRange { chosen: TimeRange::Query, sent: None })["timespan"], "query");
        assert!(ranged(RunRange { chosen: TimeRange::Query, sent: None }).get("rolled_back").is_none());
        assert!(is_error(&response_value(&Response::Refused(refusal::NOT_A_READ))) && !is_error(&response_value(&Response::Proposed)));
    }

    /// `isError` is set for the answers that report a failure, and for no other: decided from
    /// the JSON the bridge gets, for an answer of every kind. A run whose statement failed or was
    /// cancelled did what it asked (it ran), so it is no failure.
    #[test]
    fn failures_are_the_rejected_cancelled_failed_and_refused_answers() {
        let failed = SafeError { code: None, message: "syntax error", position: None, ident: None };
        let statement = |outcome| StatementShape { sets: Vec::new(), duration: DurationStep::UnderOneSecond, outcome, messages: 0 };
        let answers = [
            Response::Welcome,
            Response::Connections(vec![ConnectionEntry { name: Ident::from_catalog("shop"), engine: "sqlite", env: None, access: "run" }]),
            Response::Description(Description { tables: Vec::new(), total: 0, page: 0, next_page: None, schemas_limited: true }),
            Response::Checked(Vec::new()),
            Response::Proposed,
            Response::Plan(vec![PlanNode { depth: 0, op: "scan", relation: None, index: None, rows: None, cost: None }]),
            Response::Ran(RunShape { statements: vec![statement(Outcome::Error(failed.clone()))], sql_ran: None, edited: false, range: None }),
            Response::Ran(RunShape { statements: vec![statement(Outcome::Cancelled)], sql_ran: None, edited: false, range: None }),
            Response::Rejected { reason: None },
            Response::Rejected { reason: Some(UserText::typed_for_client("not now")) },
            Response::Cancelled,
            Response::Error(failed),
            Response::Refused(refusal::UNKNOWN_CALL),
        ];
        for r in &answers {
            // Every kind of answer is decided here, so a new one has to be.
            let want = match r {
                Response::Welcome
                | Response::Connections(_)
                | Response::Description(_)
                | Response::Checked(_)
                | Response::Proposed
                | Response::Plan(_)
                | Response::Ran(_) => false,
                Response::Rejected { .. } | Response::Cancelled | Response::Error(_) | Response::Refused(_) => true,
            };
            assert_eq!(is_error(&response_value(r)), want, "{r:?}");
            let line: Value = serde_json::from_str(&encode_response(1, r)).unwrap();
            assert_eq!(is_error(&line["result"]), want, "as the bridge reads it: {r:?}");
        }
        assert!(!is_error(&Value::Null), "a line without an answer");
    }

    /// The tools by name, as the client calls them and the request line carries them.
    #[test]
    fn every_tool_is_called_by_its_name() {
        let names: Vec<&str> = TOOLS.iter().map(|t| t.name()).collect();
        assert_eq!(names, ["list_connections", "describe", "check_sql", "propose", "explain", "run"]);
        let args = json!({ "conn": "shop", "sql": "select 1" });
        for t in TOOLS {
            assert_eq!(Tool::named(t.name()), Some(t));
            let r = request_from_tool(t.name(), &args).unwrap();
            assert_eq!(r.tool(), t.name());
        }
        assert_eq!(Tool::named("hello"), None, "the bridge's own message is no tool");
        assert_eq!(request_from_tool("cancel", &json!({ "call": 1 })), Err(refusal::UNKNOWN_CALL));
    }
}
