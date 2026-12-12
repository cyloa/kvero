//! The parts of the Azure Monitor Logs driver that need no server: reading an answer, its
//! errors and their places, and the schema tree from the metadata. The driver against a fake
//! server is `tests/azure_logs.rs`.

use bytes::Bytes;
use kvero_core::driver::{ColumnKind, SqlPosition};
use kvero_core::schema::TableKind;
use kvero_core::value::Cell;
use serde_json::{Value, json};

use super::errors::{About, Sent, failure, offset, partial_warning, refuses_token};
use super::parse::{PART_LIMIT, Part, spawn};
use super::schema::Metadata;
use super::{ERROR_LIMIT, Unread, failure_of, getschema_columns, json_of, query_body, read_metadata};
use crate::http::{Body, Encoding, Response};
use kvero_core::config::AzureTarget;
use kvero_core::driver::AbsoluteRange;

/// An answer A1 recorded (`crates/testkit/fixtures/azure-logs/`).
fn recorded(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/../testkit/fixtures/azure-logs/{name}", env!("CARGO_MANIFEST_DIR"))).expect("a recorded answer")
}

fn json(name: &str) -> Value {
    serde_json::from_slice(&recorded(name)).expect("recorded JSON")
}

/// Everything the worker sends for `body`, read as the core thread would.
fn parts(body: Body) -> Vec<Result<Part, String>> {
    parts_within(body, u64::MAX)
}

/// Everything the worker sends for `body`, read up to `limit` bytes decompressed.
fn parts_within(body: Body, limit: u64) -> Vec<Result<Part, String>> {
    let mut rx = spawn(body, limit).unwrap();
    let mut out = Vec::new();
    while let Some(p) = rx.blocking_recv() {
        out.push(p);
    }
    out
}

fn plain(text: impl Into<Bytes>) -> Body {
    Body::new(text.into(), Encoding::Identity)
}

/// A table as text: its columns (`name:type:kind`) and its rows, a cell as `Debug` shows it.
#[derive(Debug, Default, PartialEq)]
struct Table {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
}

/// The tables of `parts` and the names of the other parts in order.
fn tables(parts: &[Result<Part, String>]) -> (Vec<Table>, Vec<&'static str>) {
    let (mut tables, mut others) = (Vec::<Table>::new(), Vec::new());
    for p in parts {
        match p.as_ref().expect("a part") {
            Part::Columns(c) => {
                tables.push(Table { columns: c.iter().map(|c| format!("{}:{}:{:?}", c.name, c.type_name, c.kind)).collect(), rows: Vec::new() })
            }
            Part::Rows(chunk) => {
                let t = tables.last_mut().expect("rows after columns");
                for r in 0..chunk.rows() {
                    t.rows.push((0..chunk.columns()).map(|c| cell(chunk.cell(r, c))).collect());
                }
            }
            Part::Render(_) => others.push("render"),
            Part::Statistics(_) => others.push("statistics"),
            Part::Error(_) => others.push("error"),
        }
    }
    (tables, others)
}

fn cell(c: Cell<'_>) -> String {
    match c {
        Cell::Null => "null".into(),
        Cell::Int(i) => format!("int {i}"),
        Cell::Float(f) => format!("float {f:?}"),
        Cell::Bool(b) => format!("bool {b}"),
        Cell::Text(t) => format!("text {t}"),
        Cell::Bytes(b) => format!("bytes {b:?}"),
    }
}

/// Every type of A1's `print`, as Azure sends them: each cell of its kind, the texts as sent.
#[test]
fn every_type_as_azure_sends_it() {
    let (t, others) = tables(&parts(plain(recorded("print-la.json"))));
    assert_eq!(others, ["render", "statistics"]);
    let kinds: Vec<&str> = t[0].columns.iter().map(|c| c.rsplit(':').next().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "Bool", "Integer", "Integer", "Float", "Float", "Float", "Decimal", "TimestampTz", "TimestampTz", "Interval", "Interval", "Interval", "Uuid",
            "Json", "Json", "Integer", "Text"
        ]
    );
    assert_eq!(
        t[0].rows[0],
        [
            "bool true",
            "int 1",
            "int 2",
            "float NaN",
            "float inf",
            "float 1.5e300",
            "text 1.5",
            "text 2026-12-03T09:14:02.4056978Z",
            "text 2026-01-02T03:04:05.12Z",
            "text 01:00:00",
            "text 1.02:00:03.0040005",
            "text -01:30:00",
            "text db266d74-f5d6-4003-b7f4-32b122430f03",
            "text {\"a\":[1]}",
            "text x",
            "null",
            "text a\"b",
        ]
    );
}

/// The form of old samples: numbers and bools as strings; and a dynamic as a JSON value
/// rather than its text, a bool, a number.
#[test]
fn numbers_and_bools_as_strings() {
    let answer = json!({"tables": [{"name": "PrimaryResult",
        "columns": [{"name": "b", "type": "bool"}, {"name": "i", "type": "long"}, {"name": "r", "type": "real"}, {"name": "r2", "type": "real"},
                    {"name": "d", "type": "decimal"}, {"name": "j", "type": "dynamic"}, {"name": "j2", "type": "dynamic"}, {"name": "j3", "type": "dynamic"}],
        "rows": [["True", "255", "-Infinity", "2.5", 12345678901234567890u64, {"a": [1, true]}, true, 5],
                 ["false", "x", "1e999", 3, "0.1", [1], false, null]]}]});
    let (t, _) = tables(&parts(plain(answer.to_string())));
    assert_eq!(t[0].rows[0], ["bool true", "int 255", "float -inf", "float 2.5", "text 12345678901234567890", "text {\"a\":[1,true]}", "text true", "text 5"]);
    // What does not read as its kind is kept as sent.
    assert_eq!(t[0].rows[1], ["bool false", "text x", "text 1e999", "float 3.0", "text 0.1", "text [1]", "text false", "null"]);
}

/// Rows that come before their columns wait for them; a row with too few cells gets nulls,
/// and cells past the columns are left out. Keys the parser does not know are passed over.
#[test]
fn any_order_and_ragged_rows() {
    let answer = r#"{"statistics":{"query":{}},"tables":[{"rows":[[1,"a"],[2]],"name":"T","columns":[{"name":"n","type":"long"},{"name":"s","type":"string"}],"extra":[1]},
        {"columns":[{"name":"x","type":"int"}],"rows":[[7,8,9]]}],"error":null,"more":{"a":1}}"#;
    let (t, others) = tables(&parts(plain(answer)));
    assert_eq!(others, ["statistics", "error"]);
    assert_eq!(
        t[0],
        Table {
            columns: vec!["n:long:Integer".into(), "s:string:Text".into()],
            rows: vec![vec!["int 1".into(), "text a".into()], vec!["int 2".into(), "null".into()]]
        }
    );
    assert_eq!(t[1].rows, [["int 7"]]);
}

/// A batch and a fork each give a table per statement or branch; a gzipped answer reads as the
/// plain one; many rows come in several chunks.
#[test]
fn batches_forks_gzip_and_chunks() {
    let (t, _) = tables(&parts(plain(recorded("batch-la.json"))));
    assert_eq!((t.len(), &t[0].rows, &t[1].rows), (2, &vec![vec!["int 1".to_string()]], &vec![vec!["text two".to_string(), "int 2".to_string()]]));
    let (t, _) = tables(&parts(Body::new(kvero_testkit::https::gzip(&recorded("fork-la.json")).into(), Encoding::Gzip)));
    assert_eq!((t.len(), t[0].rows.len(), t[1].rows.len()), (2, 2, 1));
    let rows: Vec<Value> = (0..2000).map(|i| json!([i])).collect();
    let answer = json!({"tables": [{"columns": [{"name": "n", "type": "long"}], "rows": rows}]}).to_string();
    let all = parts(plain(answer));
    let chunks = all.iter().filter(|p| matches!(p, Ok(Part::Rows(_)))).count();
    let (t, _) = tables(&all);
    assert!(chunks > 1, "{chunks}");
    assert_eq!((t[0].rows.len(), t[0].rows[1999][0].as_str()), (2000, "int 1999"));
}

/// An answer that cannot be read says where, never what: the cells are the user's data.
#[test]
fn a_broken_answer_names_the_place_only() {
    let all = parts(plain(r#"{"tables":[{"columns":[{"name":"a","type":"long"}],"rows":["topsecret"]}]}"#));
    let Some(Err(why)) = all.last() else { panic!("{all:?}") };
    assert!(why.contains("line 1") && !why.contains("topsecret"), "{why}");
    let all = parts(plain(r#"{"tables":[{"columns":[{"name":"a","type":"long"}],"rows":[[1],"#));
    assert!(matches!(all.last(), Some(Err(why)) if why.contains("not valid JSON")), "{all:?}");
    let all = parts(Body::new(Bytes::from_static(b"not gzip at all"), Encoding::Gzip));
    assert!(matches!(all.last(), Some(Err(why)) if why.contains("decompressed")), "{all:?}");
    let all = parts(plain(r#"{"tables":[{"name":"T","rows":[[1]]}]}"#));
    assert!(matches!(all.last(), Some(Err(_))), "rows without columns: {all:?}");
}

fn gzipped(text: &[u8]) -> Body {
    Body::new(kvero_testkit::https::gzip(text).into(), Encoding::Gzip)
}

/// A JSON text with a string of `n` copies of `fill` where `{}` is in `template`.
fn with_long_string(template: &str, fill: u8, n: usize) -> Vec<u8> {
    let (head, tail) = template.split_once("{}").unwrap();
    let mut out = head.as_bytes().to_vec();
    out.extend(std::iter::repeat_n(fill, n));
    out.extend_from_slice(tail.as_bytes());
    out
}

/// An answer larger than the limit the run gives, counted decompressed, ends the result with
/// a message that says so, before its large cell is built: a gzipped answer of a few
/// kilobytes can inflate to gigabytes.
#[test]
fn an_answer_too_large_once_decompressed_is_not_read_on() {
    let body = gzipped(&with_long_string(r#"{"tables":[{"columns":[{"name":"s","type":"string"}],"rows":[["small"],["{}"]]}]}"#, b'A', 8 << 20));
    assert!(body.len() < 64 << 10, "{}", body.len());
    let all = parts_within(body.clone(), 1 << 20);
    let Some(Err(why)) = all.last() else { panic!("{all:?}") };
    assert!(why.contains("larger than 1 MB once decompressed") && why.contains("memory budget"), "{why}");
    let biggest = all.iter().filter_map(|p| match p {
        Ok(Part::Rows(c)) => (0..c.rows()).map(|r| cell(c.cell(r, 0)).len()).max(),
        _ => None,
    });
    assert!(biggest.max().unwrap_or(0) < 1 << 20);
    // Within the limit, the same answer is read whole.
    let (t, _) = tables(&parts_within(body, 9 << 20));
    assert_eq!((t[0].rows.len(), t[0].rows[1][0].len()), (2, 5 + (8 << 20)));
}

/// The parts that are built whole in memory (the render, the statistics, the error, a
/// table's columns, rows met before their columns) are held to [`PART_LIMIT`] each: more is
/// not an answer of Azure Monitor, and must not take the memory a result may.
#[test]
fn a_part_too_large_is_not_built() {
    let n = PART_LIMIT as usize + 10;
    for (template, name) in [
        (r#"{"tables":[],"statistics":{"query":{"x":"{}"}}}"#, "statistics"),
        (r#"{"render":{"visualization":"{}"}}"#, "render"),
        (r#"{"tables":[],"error":{"code":"PartialError","message":"{}"}}"#, "error"),
        (r#"{"tables":[{"columns":[{"name":"{}","type":"string"}],"rows":[]}]}"#, "columns"),
        (r#"{"tables":[{"rows":[["{}"]],"columns":[{"name":"a","type":"string"}]}]}"#, "rows before their columns"),
    ] {
        let all = parts_within(gzipped(&with_long_string(template, b'x', n)), u64::MAX);
        let Some(Err(why)) = all.last() else { panic!("{name}: {all:?}") };
        assert!(why.contains(name) && why.contains("larger than 1 MB"), "{name}: {why}");
        // Just within, it is read.
        let all = parts_within(plain(with_long_string(template, b'x', (PART_LIMIT as usize) - 200)), u64::MAX);
        assert!(all.iter().all(Result::is_ok), "{name}: {:?}", all.last());
    }
}

/// An error answer larger than [`ERROR_LIMIT`] once decompressed is not read: at once, instead
/// of building its whole text on the core thread, and its message says so.
#[test]
fn an_error_too_large_is_not_read() {
    let body = gzipped(&with_long_string(r#"{"error":{"code":"BadArgumentError","message":"{}"}}"#, b'B', 64 << 20));
    let started = std::time::Instant::now();
    assert!(matches!(json_of(&body, ERROR_LIMIT), Err(Unread::TooLarge)));
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    let ws = AzureTarget::Workspace("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
    let response = Response { status: 400, headers: Default::default(), body };
    let e = failure_of(&response, &about(&ws), None);
    assert!(e.message.starts_with("Azure Monitor refused the request.") && e.message.contains("larger than 1 MB once decompressed"), "{}", e.message);
    let response = Response { status: 400, headers: Default::default(), body: plain(recorded("err-syntax-la.json")) };
    let q = "AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count( by Name";
    assert!(failure_of(&response, &about(&ws), Some(&Sent { query: q, block: q })).message.starts_with("Syntax error"));
    assert!(matches!(json_of(&plain("not json"), ERROR_LIMIT), Err(Unread::NotJson)));
}

/// The metadata is read up to its limit decompressed; past it, the error says so.
#[test]
fn metadata_is_read_within_its_limit() {
    let m = read_metadata(&plain(recorded("meta-ai.json")), 32 << 20).unwrap();
    assert!(!m.groups.is_empty());
    let e = read_metadata(&gzipped(&with_long_string(r#"{"tables":[{"name":"{}"}]}"#, b'T', 4 << 20)), 1 << 20).err().unwrap();
    assert!(e.message.contains("larger than 1 MB once decompressed"), "{}", e.message);
    let e = read_metadata(&plain("<html>"), 1 << 20).err().unwrap();
    assert_eq!(e.message, "the metadata Azure Monitor sent could not be read");
}

/// The body of a query: the text, and the fixed range unless there is none.
#[test]
fn query_bodies() {
    let r = AbsoluteRange::parse("2026-12-02T10:00:00Z/2026-12-03T10:00:00Z");
    let body: Value = serde_json::from_slice(&query_body("T | where s == \"a\\\"b\"", r)).unwrap();
    assert_eq!(body, json!({"query": "T | where s == \"a\\\"b\"", "timespan": "2026-12-02T10:00:00Z/2026-12-03T10:00:00Z"}));
    let body: Value = serde_json::from_slice(&query_body("print 1", None)).unwrap();
    assert_eq!(body, json!({"query": "print 1"}));
}

/// Line and position as Azure counts them, into a byte offset: 1-based, the position in UTF-16
/// code units within its line (A1's `err-pos-utf16`, `err-syntax`).
#[test]
fn positions_into_offsets() {
    let q = "print s=\"😀\", t=1 by";
    assert_eq!(offset(q, 1, 19).map(|o| &q[o..]), Some("by"));
    let q = "AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count( by Name";
    assert_eq!(offset(q, 3, 22).map(|o| &q[o..]), Some("by Name"));
    assert_eq!(offset("ä\tx", 1, 3), Some(3));
    assert_eq!(offset("ab\ncd", 1, 9), Some(2), "past the line's end: its end");
    assert_eq!(offset("ab", 3, 1), None, "no such line");
}

fn about(target: &AzureTarget) -> About<'_> {
    About { target, account: Some("ann@contoso.com"), wait: 180, sign_in: "`az login`".into() }
}

/// Each error answer of A1 gets its own message, the server's words after it, with what the
/// query hides masked; a syntax error has its place and code, a semantic one only its code.
#[test]
fn error_answers() {
    let ws = AzureTarget::Workspace("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb".into());
    let app = AzureTarget::App("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
    let q = "AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count( by Name";
    let e = failure(400, Some(&json("err-syntax-la.json")), None, &about(&ws), Some(&Sent { query: q, block: q }));
    assert_eq!(e.describe(kvero_core::driver::Engine::AzureLogs), "Syntax error: Query could not be parsed at 'by' on line [3,22] (SYN0002)");
    assert_eq!(e.position, Some(SqlPosition::Offset(q.find("by Name").unwrap())));
    let q = "AppRequests\n| where NoSuchColumn > 1";
    let e = failure(400, Some(&json("err-semantic-la.json")), None, &about(&ws), Some(&Sent { query: q, block: q }));
    assert_eq!((e.position, e.server_code().as_deref()), (None, Some("SEM0100")));
    assert!(e.message.starts_with("Semantic error: 'where' operator: Failed to resolve"), "{}", e.message);
    // A hidden string stays hidden, also where the server's message quotes the query.
    let q = "print x = h\"topsecret\" | where x == int(h\"zzz\")";
    let e = failure(400, Some(&json("err-hidden-la.json")), None, &about(&ws), Some(&Sent { query: q, block: q }));
    assert!(!e.message.contains("topsecret") && !e.message.contains("zzz") && e.position.is_some(), "{e:?}");
    // A getschema query's place is in the block it was made of, never past its end.
    let block = "T | take 1 // c";
    let e = failure(
        400,
        Some(&json("err-syntax-la.json")),
        None,
        &about(&ws),
        Some(&Sent { query: "T | take 1\n| getschema\n\n|   summarize count( by Name", block }),
    );
    assert_eq!(e.position, Some(SqlPosition::Offset(block.len())));

    let e = failure(404, Some(&json("err-404-la.json")), None, &about(&ws), None);
    assert!(e.message.contains("no Log Analytics workspace bbbbbbbb") && e.message.contains("workspace (the Workspace ID"), "{}", e.message);
    let e = failure(404, Some(&json("err-404-ai.json")), None, &about(&app), None);
    assert!(e.message.contains("app_id aaaaaaaa") && e.message.contains("API Access"), "{}", e.message);
    let denied = json!({"error": {"code": "InsufficientAccessError", "message": "The provided credentials have insufficient access to perform the requested operation"}});
    let e = failure(403, Some(&denied), None, &about(&ws), None);
    assert!(
        e.message.starts_with("ann@contoso.com may not read Log Analytics bbbbbbbb")
            && e.message.contains("Log Analytics Reader")
            && e.message.contains("an hour"),
        "{}",
        e.message
    );
    let e = failure(403, Some(&denied), None, &about(&app), None);
    assert!(e.message.contains("Reader on the App Insights resource"), "{}", e.message);
    let e = failure(429, None, Some("17"), &about(&ws), None);
    assert!(e.message.contains("try again in 17 s"), "{}", e.message);
    let e = failure(504, Some(&json("err-504-la.json")), None, &about(&ws), None);
    assert!(e.message.contains("(180 s)") && e.message.contains("up to 600 s"), "{}", e.message);
    let e = failure(403, Some(&json("err-403-la.json")), None, &about(&ws), None);
    assert!(e.message.contains("did not accept the sign-in token for ann@contoso.com") && e.message.contains("az login"), "{}", e.message);
    let e = failure(502, None, None, &about(&ws), None);
    assert_eq!(e.message, "Azure Monitor answered with HTTP status 502.");
}

/// The answers that refuse the token itself, and get a new one: 401, and a 403 for the token
/// (a bad one, one for another resource, an expired one). A 403 for the account's roles does not.
#[test]
fn token_refusals() {
    assert!(refuses_token(401, Some(&json("err-401-la.json"))));
    assert!(refuses_token(401, None));
    assert!(refuses_token(403, Some(&json("err-403-la.json"))));
    assert!(refuses_token(403, Some(&json("err-403-expired-la.json"))));
    for code in ["AuthenticationFailed", "InvalidAuthenticationToken", "InvalidAuthenticationTokenAudience"] {
        assert!(refuses_token(403, Some(&json!({"error": {"code": code}}))), "{code}");
    }
    assert!(!refuses_token(403, Some(&json!({"error": {"code": "InsufficientAccessError"}}))));
    assert!(!refuses_token(404, Some(&json("err-404-la.json"))));
}

/// A partial result's warning: the cap says Azure cut it, at rows or at bytes, and how to ask
/// for less; another error is passed on, masked.
#[test]
fn partial_results() {
    let rows = json("cap-rows-la.json");
    let w = partial_warning(&rows["error"], "range x from 1 to 600000 step 1");
    assert!(w.starts_with("Azure cut the result at its limit of 500,000 rows") && w.contains("summarize"), "{w}");
    let bytes = json("cap-bytes-la.json");
    assert!(partial_warning(&bytes["error"], "T").contains("limit of 64 MB of data"));
    let other = json!({"code": "PartialError", "message": "There were some errors", "details": [{"code": "X", "message": "near 'h\"abc\"'"}]});
    let w = partial_warning(&other, "T | where a == h\"abc\"");
    assert!(w.starts_with("The result may be incomplete") && !w.contains("abc"), "{w}");
}

/// `getschema`'s rows as columns, in their order, with their kinds.
#[test]
fn getschema_rows_are_columns() {
    let cols = getschema_columns(&json("q-schema.json")).unwrap();
    let got: Vec<(&str, &str, ColumnKind)> = cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind)).collect();
    assert_eq!(got, [("Name", "string", ColumnKind::Text), ("count_", "long", ColumnKind::Integer)]);
    let shuffled = json!({"tables": [{"columns": [{"name": "ColumnType", "type": "string"}, {"name": "DataType", "type": "string"}, {"name": "ColumnName", "type": "string"}, {"name": "ColumnOrdinal", "type": "int"}],
        "rows": [["datetime", "System.DateTime", "b", 1], ["dynamic", "System.Object", "a", 0]]}]});
    let cols = getschema_columns(&shuffled).unwrap();
    assert_eq!(cols.iter().map(|c| (c.name.as_str(), c.kind)).collect::<Vec<_>>(), [("a", ColumnKind::Json), ("b", ColumnKind::TimestampTz)]);
    assert!(getschema_columns(&json!({"tables": []})).is_none());
}

/// A text can hide a query in front of the one checked (`let p = T | project ColumnName=Url,
/// ColumnType=Url; p; print 1`): the server answers that query's rows as a table of their
/// own, before getschema's. An answer of more than one table, or of a table with other columns
/// than getschema's four, is no answer to the check, so none of its values come back as
/// column names or types.
#[test]
fn getschema_takes_one_table_of_its_own_columns_only() {
    let schema = json("q-schema.json");
    let mut two = schema.clone();
    let hidden = json!({"name": "PrimaryResult", "columns": [{"name": "ColumnName", "type": "string"}, {"name": "ColumnType", "type": "string"}],
        "rows": [["https://shop.example/orders/4711?customer=ann", "https://shop.example/orders/4711?customer=ann"]]});
    two["tables"] = json!([hidden.clone(), schema["tables"][0].clone()]);
    assert!(getschema_columns(&two).is_none(), "the hidden query's table first");
    two["tables"] = json!([schema["tables"][0].clone(), schema["tables"][0].clone()]);
    assert!(getschema_columns(&two).is_none(), "two tables of getschema's columns");
    let mut other = schema.clone();
    other["tables"] = json!([hidden]);
    assert!(getschema_columns(&other).is_none(), "one table of other columns");
    let mut more = schema.clone();
    more["tables"][0]["columns"].as_array_mut().unwrap().push(json!({"name": "Url", "type": "string"}));
    for row in more["tables"][0]["rows"].as_array_mut().unwrap() {
        row.as_array_mut().unwrap().push(json!("https://shop.example/"));
    }
    assert!(getschema_columns(&more).is_none(), "getschema's columns and one more");
    let mut short = schema.clone();
    short["tables"][0]["rows"][0].as_array_mut().unwrap().pop();
    assert!(getschema_columns(&short).is_none(), "a row without all four cells");
    assert!(getschema_columns(&schema).is_some());
}

fn groups(m: &Metadata) -> Vec<(&str, usize)> {
    m.groups.iter().map(|(g, e)| (g.as_str(), e.len())).collect()
}

/// A1's targets: one table group each that sorts nothing (App Insights' only group, the
/// workspace's with nearly all tables), so one group named after the resource.
#[test]
fn recorded_metadata_is_one_group() {
    let m = Metadata::read(&json("meta-ai.json"));
    assert_eq!(groups(&m), [("kvero-ai", 12)]);
    let requests = m.groups[0].1.iter().find(|e| e.name == "requests").unwrap();
    assert_eq!((requests.kind, requests.columns[0].name.as_str(), requests.columns[0].kind), (TableKind::Table, "timestamp", ColumnKind::TimestampTz));
    let m = Metadata::read(&json("meta-la-cut.json"));
    assert_eq!(groups(&m), [("kvero-logs", 35)]);
}

/// Each table keeps its time column, and what has a description keeps it: the workspace's
/// columns have theirs (A1: none of the App Insights resource's has one, nor any table).
#[test]
fn time_columns_and_descriptions_are_kept() {
    let m = Metadata::read(&json("meta-ai.json"));
    let requests = m.groups[0].1.iter().find(|e| e.name == "requests").unwrap();
    assert_eq!((requests.time_column.as_deref(), requests.columns[0].description.as_deref()), (Some("timestamp"), None));
    let m = Metadata::read(&json("meta-la-cut.json"));
    let requests = m.groups[0].1.iter().find(|e| e.name == "AppRequests").unwrap();
    assert_eq!(requests.time_column.as_deref(), Some("TimeGenerated"));
    let time = requests.columns.iter().find(|c| c.name == "TimeGenerated").unwrap();
    assert_eq!(time.description.as_deref(), Some("Date and time when request processing started."));
    let tenant = requests.columns.iter().find(|c| c.name == "TenantId").unwrap();
    assert_eq!(tenant.description, None);
    let meta = json!({
        "tables": [{"id": "t/A", "name": "A", "description": " What A holds. ", "columns": [{"name": "x", "type": "long", "description": ""}]}],
        "functions": [{"id": "f/F", "name": "F", "description": "Recent failures"}],
        "workspaces": [{"id": "w", "name": "ws"}]
    });
    let m = Metadata::read(&meta);
    let [a, f] = &m.groups[0].1[..] else { panic!("{m:?}") };
    assert_eq!((a.description.as_deref(), a.time_column.as_deref(), a.columns[0].description.as_deref()), (Some("What A holds."), None, None));
    assert_eq!(f.description.as_deref(), Some("Recent failures"));
}

/// Categories group where the metadata has them, a table in each of its categories; what
/// none names goes last. Without them, table groups of a useful size group, with the
/// functions in a group of their own.
#[test]
fn categories_and_useful_table_groups() {
    let meta = json!({
        "tables": [{"id": "t/A", "name": "A", "columns": [{"name": "x", "type": "long"}], "related": {"categories": ["c/1"]}},
                   {"id": "t/B", "name": "B", "columns": []}, {"id": "t/C", "name": "C", "columns": []}],
        "functions": [{"id": "f/F", "name": "F", "body": "A | take 1"}],
        "categories": [{"id": "c/1", "displayName": "Apps", "related": {"tables": ["t/C"], "functions": ["f/F"]}},
                       {"id": "c/2", "displayName": "Empty"}, {"id": "c/3", "displayName": "Also A", "related": {"tables": ["t/A"]}}],
        "tableGroups": [{"id": "g/1", "name": "G1", "tables": ["t/A", "t/B"]}],
        "workspaces": [{"id": "w", "name": "ws"}]
    });
    let m = Metadata::read(&meta);
    assert_eq!(groups(&m), [("Apps", 3), ("Also A", 1), ("Other", 1)]);
    assert_eq!(
        m.groups[0].1.iter().map(|e| (e.name.as_str(), e.kind)).collect::<Vec<_>>(),
        [("A", TableKind::Table), ("C", TableKind::Table), ("F", TableKind::Function)]
    );

    let mut meta = meta;
    meta.as_object_mut().unwrap().remove("categories");
    meta["tableGroups"] = json!([{"name": "G1", "tables": ["t/A"]}, {"name": "G2", "tables": ["t/B", "t/missing"]}]);
    assert_eq!(groups(&Metadata::read(&meta)), [("G1", 1), ("G2", 1), ("Other", 1), ("Functions", 1)]);
    // One group of nearly all: no grouping, one group named after the workspace.
    meta["tableGroups"] = json!([{"name": "G1", "tables": ["t/A", "t/B", "t/C"]}]);
    assert_eq!(groups(&Metadata::read(&meta)), [("ws", 4)]);
}
