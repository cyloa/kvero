//! The MCP client's requests on an Azure Monitor Logs connection, through the app on the real
//! engine, against a fake query API serving answers A1 recorded and a fake Azure CLI (never
//! Azure, never the user's own `az`): describe and check_sql from the metadata and `getschema`,
//! the KQL refusals before anything is sent (also of what the metadata does not list as a
//! table, and of a hidden second query), a run whose card shows its time range and whose
//! answer gives the range it was sent with, and errors that reach the client as their code and
//! place, never the server's words. No row value reaches the client.
//!
//! Unix only: the fake `az` is a shell script.
#![cfg(unix)]

use kvero_core::assist::refusal;
use kvero_core::driver::TimeRange;
use kvero_core::schema::{Lookup, SchemaRequest};
use kvero_testkit::{Answer, FakeHttps, Recorded};

use super::azure_logs::{fake_az, recorded, recorded_as};
use super::*;

const WS: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
const LOGS: &str = "Shop telemetry";

/// The query a request sent, `None` for the metadata's GET.
fn query_of(req: &Recorded) -> Option<String> {
    serde_json::from_slice::<Value>(&req.body).ok()?.get("query")?.as_str().map(str::to_string)
}

/// The fake query API: the metadata, the workspace's `Usage`, a syntax and a semantic error,
/// `getschema` for the checks, and rows for everything else.
fn fake_api() -> FakeHttps {
    FakeHttps::start(|req| {
        let Some(q) = query_of(req) else { return recorded("meta-la-cut.json") };
        if q.starts_with("Usage |") {
            recorded("usage-la.json")
        } else if q.contains("summarize count, by") {
            recorded_as(400, "err-syntax-la.json")
        } else if q.contains("NoSuchColumn") {
            recorded_as(400, "err-semantic-la.json")
        } else if q.trim_end().ends_with("getschema") {
            recorded("q-schema.json")
        } else {
            recorded("q-data.json")
        }
    })
}

/// The app with one workspace open to MCP runs (an hour by default), and a client that said
/// hello.
fn logs_rig(fake: &FakeHttps, az_dir: &std::path::Path) -> Option<Rig> {
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"{LOGS}\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\nmcp = \"run\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir)), ..Settings::default() };
    Rig::builder().connections(&logs).settings(settings).mcp("/home/me/shop-backend").start()
}

/// Neither a row value nor a word of the server's own errors reached the client.
fn nothing_of_the_server(r: &Rig) {
    for line in r.answer_lines() {
        for word in
            ["/checkout", "/orders", "/customers", "could not be parsed", "recognition error", "Failed to resolve", "semantic error", "invalid properties"]
        {
            assert!(!line.contains(word), "{word:?} reached the client: {line}");
        }
    }
}

#[test]
fn schema_tools_and_checks_on_kql() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let c = r.request(Request::ListConnections);
    assert_eq!(r.answer(c)["connections"][0]["name"], LOGS);

    // describe: a table's columns and types from the metadata.
    let c = r.request(Request::Describe { connection: LOGS.into(), filter: Some("AppRequests".into()), page: 0 });
    let v = r.answer(c);
    let t = &v["tables"][0];
    assert_eq!(t["name"], "AppRequests", "{v}");
    let cols = t["columns"].as_array().unwrap();
    assert!(cols.iter().any(|c| c["name"] == "TimeGenerated" && c["type"] == "datetime"), "{v}");

    // check_sql: the columns `getschema` gives, without the query running.
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: "AppRequests | summarize count() by Name".into() });
    let v = r.answer(c);
    let cols: Vec<(&str, &str)> = v["columns"].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap(), c["type"].as_str().unwrap())).collect();
    assert_eq!(cols, [("Name", "string"), ("count_", "long")], "{v}");
    let sent = fake.requests().into_iter().filter_map(|r| query_of(&r)).find(|q| q.contains("summarize count() by Name")).unwrap();
    assert!(sent.trim_end().ends_with("getschema"), "{sent}");

    // Errors: the code, the place in the client's text and the app's own words. (An open
    // parenthesis would not get this far: the check refuses brackets that do not pair up.)
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: "AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count, by Name".into() });
    let e = &r.answer(c)["error"];
    assert_eq!(e["code"], "SYN0002", "{e}");
    assert_eq!((e["position"]["line"].as_u64(), e["position"]["column"].as_u64()), (Some(3), Some(22)), "{e}");
    assert_eq!(e["message"], "syntax error: the query could not be read from the position on");
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: "AppRequests\n| where NoSuchColumn > 1".into() });
    let e = &r.answer(c)["error"];
    assert_eq!((e["code"].as_str(), e["name"].as_str()), (Some("SEM0100"), Some("NoSuchColumn")), "{e}");
    assert!(e.get("position").is_none(), "a semantic error has no place: {e}");

    // Refused from the text, before anything is sent: whatever reaches past the target, more
    // than one query, the branches of fork, and plans.
    let before = fake.requests().len();
    for (kql, why) in [
        ("workspace('other').AppRequests | take 1", refusal::KQL_OTHER_RESOURCES),
        ("union AppRequests, app('shop').requests | take 1", refusal::KQL_OTHER_RESOURCES),
        ("externaldata (a:string) [h@'https://example.com/x'] | take 1", refusal::KQL_EXTERNAL_DATA),
        (".show tables", refusal::KQL_MANAGEMENT),
        ("AppRequests | fork (take 1) (count)", refusal::KQL_FORK),
        ("AppRequests | take 1\n\nAppTraces | take 1", refusal::KQL_BLOCKS),
        // Found by the review of 2026-12-03: plugins that name columns after values or make
        // requests, also behind a hint or by a bracketed name, and functions by theirs.
        ("AppRequests | evaluate pivot(Name)", refusal::KQL_PLUGIN),
        ("AppRequests | evaluate hint.distribution = single ['http_request']('https://example.com')", refusal::KQL_PLUGIN),
        ("['workspace']('other').AppRequests | take 1", refusal::KQL_OTHER_RESOURCES),
        // Found by the second review of 2026-12-03: saved functions and views, whose code the
        // check cannot see, by a call, through a wildcard, or by a name the metadata does not
        // list as a table (told once its columns came, empty).
        ("ShopPivot() | take 1", refusal::KQL_FUNCTION),
        ("table('ShopPivot') | take 1", refusal::KQL_FUNCTION),
        ("union * | take 1", refusal::KQL_WILDCARD),
        ("search 'checkout'", refusal::KQL_WILDCARD),
        ("ShopPivot | take 1", refusal::KQL_NOT_A_TABLE),
        ("AppRequests | join kind=inner ShopPivot on Name", refusal::KQL_NOT_A_TABLE),
    ] {
        let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: kql.into() });
        assert_eq!(r.answer(c)["refused"], why, "check_sql {kql}");
        let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
        assert_eq!(r.answer(c)["refused"], why, "run {kql}");
        let c = r.request(Request::Propose { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
        assert_eq!(r.answer(c)["refused"], why, "propose {kql}");
    }
    let c = r.request(Request::Explain { connection: LOGS.into(), sql: "AppRequests | take 1".into(), note: String::new() });
    assert_eq!(r.answer(c)["refused"], refusal::NO_PLANS);
    assert_eq!(fake.requests().len(), before, "nothing refused reached the server");
    assert!(r.card().is_none() && r.mcp_waiting() == 0, "nothing waits for the user");

    // propose: a tab with the note in KQL's comments and the range the client named.
    let day = TimeRange::Last(Duration::from_secs(86_400));
    let c = r.request(Request::Propose { connection: LOGS.into(), sql: "AppRequests | take 10".into(), note: "The latest".into(), timespan: Some(day) });
    assert_eq!(r.answer(c)["proposed"], true);
    let t = r.tabs().last().unwrap();
    assert!(t.editor().text().starts_with("// Proposed over MCP (/home/me/shop-backend)\n// The latest\nAppRequests | take 10"), "{}", t.editor().text());
    assert_eq!(t.time_range(), Some(day));
    nothing_of_the_server(&r);
}

#[test]
fn a_run_shows_its_range_and_answers_shapes_only() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let posts = |fake: &FakeHttps| -> Vec<Value> {
        fake.requests()
            .into_iter()
            .filter(|r| query_of(r).is_some_and(|q| q.contains("summarize count() by Name") && !q.trim_end().ends_with("getschema")))
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    };

    // The client names a day: the card says so, and the answer gives the range sent.
    let day = TimeRange::Last(Duration::from_secs(86_400));
    let kql = "AppRequests | summarize count() by Name";
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: "Requests per name".into(), timespan: Some(day) });
    // It waits for the columns of AppRequests first, which tell the check it is a table.
    assert_eq!(r.mcp_waiting(), 0);
    r.pump_until("the request to wait for the user", |r| r.mcp_waiting() == 1);
    r.open_card();
    let card = &r.card().unwrap().card;
    assert!(card.title.contains("run a query"), "{}", card.title);
    let range = card.facts.iter().find(|f| f.label == "Time range").expect("the card shows the range");
    assert_eq!(range.value, format!("{} (asked by the client)", day.label()));
    let verdict = card.verdict.as_ref().unwrap();
    assert!(!verdict.detail.contains("rolled back"), "a KQL query has no transaction: {}", verdict.detail);
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let set = &v["statements"][0]["result_sets"][0];
    assert_eq!((set["rows"].as_u64(), set["columns"][0]["name"].as_str()), (Some(5), Some("Name")), "{v}");
    let sent = posts(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let timespan = sent[0]["timespan"].as_str().expect("sent with a fixed range");
    assert_eq!(v["timespan"], timespan, "the answer gives the range the query was sent with");
    assert!(timespan.contains('/') && timespan.ends_with('Z'), "{timespan}");
    let mcp_tab = r.tabs().iter().find(|t| t.is_mcp()).expect("an MCP tab");
    assert_eq!(mcp_tab.results()[0].set.rows(), 5, "the user sees the rows in the grid");

    // Without one: the MCP tab's, the profile's hour.
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
    r.open_card();
    let hour = TimeRange::Last(Duration::from_secs(3600));
    let range = r.card().unwrap().card.facts.iter().find(|f| f.label == "Time range").map(|f| f.value.clone());
    assert_eq!(range, Some(format!("{} (the tab's)", hour.label())));
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let sent = posts(&fake);
    assert_eq!(v["timespan"], sent[1]["timespan"]);

    // "Set in query" sends none, and the answer says so.
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: Some(TimeRange::Query) });
    r.open_card();
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(c)["timespan"], "query");
    assert!(posts(&fake)[2].get("timespan").is_none());
    nothing_of_the_server(&r);
}

/// A query that filters on its own time runs set in query when the client names no range, as
/// in the user's tabs: the card says so and why, the request goes without a `timespan`, and
/// the answer says `query`. A range the client names is sent as it is, filter or not.
#[test]
fn a_query_that_filters_on_time_runs_set_in_query() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let kql = "AppRequests | where TimeGenerated > ago(7d) | summarize count() by Name";
    let posts = |fake: &FakeHttps| -> Vec<Value> {
        fake.requests().into_iter().filter(|r| query_of(r).is_some_and(|q| q == kql)).map(|r| serde_json::from_slice(&r.body).unwrap()).collect()
    };
    let time_range = |r: &Rig| r.card().unwrap().card.facts.iter().find(|f| f.label == "Time range").map(|f| f.value.clone());

    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
    r.pump_until("the request to wait for the user", |r| r.mcp_waiting() == 1);
    r.open_card();
    assert_eq!(time_range(&r).as_deref(), Some("set in query (the query filters on TimeGenerated; the tab's is last hour)"));
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(c)["timespan"], "query");
    let sent = posts(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].get("timespan").is_none(), "{}", sent[0]);

    // Named by the client: sent, though the query filters on its own time.
    let day = TimeRange::Last(Duration::from_secs(86_400));
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: Some(day) });
    r.open_card();
    assert_eq!(time_range(&r), Some(format!("{} (asked by the client)", day.label())));
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let timespan = posts(&fake)[1]["timespan"].as_str().map(str::to_string).expect("sent with the client's range");
    assert_eq!(v["timespan"], timespan.as_str());
    nothing_of_the_server(&r);
}

/// The review of 2026-12-03 found that a KQL query can name its columns after values of the
/// data (`evaluate pivot()`), and `getschema` and a run handed those names on. The check
/// refuses the plugins that do, and anything that is not a table, KQL's own function or the
/// query's own; should a query get past it anyway, the client gets only the names it wrote,
/// the target's metadata has, or the query's predicted shape has, and the others as
/// withheld, and only KQL's own type names. Here the server answers a plain query with two
/// values as column names and one as a type, to `getschema` and to the run.
#[test]
fn column_names_made_of_values_are_withheld() {
    let fake = FakeHttps::start(|req| {
        let Some(q) = query_of(req) else { return recorded("meta-la-cut.json") };
        let body = if q.trim_end().ends_with("getschema") {
            let rows = r#"[["TimeGenerated",0,"System.DateTime","datetime"],["alice@example.com",1,"System.Int64","long"],["hunter2",2,"System.Int64","long"],["Name",3,"System.String","id-one"]]"#;
            format!(
                r#"{{"tables":[{{"name":"getschema","columns":[{{"name":"ColumnName","type":"string"}},{{"name":"ColumnOrdinal","type":"int"}},{{"name":"DataType","type":"string"}},{{"name":"ColumnType","type":"string"}}],"rows":{rows}}}]}}"#
            )
        } else {
            r#"{"tables":[{"name":"PrimaryResult","columns":[{"name":"TimeGenerated","type":"datetime"},{"name":"alice@example.com","type":"long"},{"name":"hunter2","type":"long"},{"name":"Name","type":"id-one"}],"rows":[["2026-12-03T10:00:00Z",1,2,"x"]]}]}"#.to_string()
        };
        Answer::json(200, body)
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let names = |v: &Value| -> Vec<String> { v["columns"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect() };
    let types = |v: &Value| -> Vec<String> { v["columns"].as_array().unwrap().iter().map(|c| c["type"].as_str().unwrap().to_string()).collect() };
    let kql = "AppRequests | where TimeGenerated > ago(1d)";

    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: kql.into() });
    let v = r.answer(c);
    assert_eq!(names(&v), ["TimeGenerated", "(withheld)", "(withheld)", "Name"], "{v}");
    assert_eq!(types(&v), ["datetime", "long", "long", "(withheld)"], "{v}");
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
    r.open_card();
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let set = &v["statements"][0]["result_sets"][0];
    assert_eq!(names(set), ["TimeGenerated", "(withheld)", "(withheld)", "Name"], "{v}");
    assert_eq!(types(set), ["datetime", "long", "long", "(withheld)"], "{v}");
    let mcp_tab = r.tabs().iter().find(|t| t.is_mcp()).expect("an MCP tab");
    assert_eq!(mcp_tab.results()[0].set.rows(), 1, "the user sees the rows and their names in the grid");
    for line in r.answer_lines() {
        assert!(!["alice@example.com", "hunter2", "id-one"].iter().any(|v| line.contains(v)), "a value reached the client: {line}");
    }
    // The names were told by the metadata, which the engine reads once per session: the
    // workspace's `Usage` was not asked for.
    assert!(!fake.requests().iter().filter_map(query_of).any(|q| q.starts_with("Usage")), "no Usage query");
}

/// The second review of 2026-12-03: a `let` named like a statement word (`pattern`) and a
/// statement of that name alone are a query the server runs in full before the checked one,
/// and the engine read its rows as `getschema`'s, values in the column types; `check_sql`,
/// which no one approves, handed them to the client. The check now reads the statements by
/// their grammar and refuses the text as two queries before anything is sent. The fake
/// answers as Kustainer does to the same text, should it get there.
#[test]
fn a_hidden_second_query_is_refused_before_it_is_sent() {
    let fake = FakeHttps::start(|req| {
        let Some(q) = query_of(req) else { return recorded("meta-la-cut.json") };
        if q.starts_with("let pattern") && q.trim_end().ends_with("getschema") {
            let hidden = r#"{"name":"PrimaryResult","columns":[{"name":"ColumnName","type":"string"},{"name":"ColumnType","type":"string"}],"rows":[["TimeGenerated","alice@example.com"],["TimeGenerated","hunter2"]]}"#;
            let schema = r#"{"name":"PrimaryResult","columns":[{"name":"ColumnName","type":"string"},{"name":"ColumnOrdinal","type":"int"},{"name":"DataType","type":"string"},{"name":"ColumnType","type":"string"}],"rows":[["x",0,"System.Int64","long"]]}"#;
            return Answer::json(200, format!(r#"{{"tables":[{hidden},{schema}]}}"#));
        }
        recorded("q-schema.json")
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let kql = "let pattern = AppRequests | project ColumnName = 'TimeGenerated', ColumnType = Name;\npattern;\nprint x = 1";
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: kql.into() });
    let v = r.answer(c);
    assert_eq!(v["refused"], refusal::KQL_BATCH, "{v}");
    let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
    assert_eq!(r.answer(c)["refused"], refusal::KQL_BATCH);
    assert!(r.card().is_none() && r.mcp_waiting() == 0, "nothing waits for the user");
    assert!(!fake.requests().iter().filter_map(query_of).any(|q| q.starts_with("let pattern")), "nothing of it was sent");
    for line in r.answer_lines() {
        assert!(!line.contains("alice@example.com") && !line.contains("hunter2"), "a value reached the client unapproved: {line}");
    }
}

/// Every kind of request that checks, proposes or runs KQL comes in through one entry, and with
/// it through the check of the tables its text reads: when it comes back from waiting for their
/// columns (nothing is loaded on a new session), and as it comes once they are loaded. A name
/// that is no table of the target is refused either way, and a table goes on to what the kind
/// does. An `explain` is refused before its text is read: Azure Monitor Logs has no plans.
#[test]
fn each_kind_checks_its_tables_as_it_comes_and_when_it_comes_back() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let kinds = |sql: &str| {
        [
            ("check_sql", Request::CheckSql { connection: LOGS.into(), sql: sql.into() }),
            ("run", Request::Run { connection: LOGS.into(), sql: sql.into(), note: String::new(), timespan: None }),
            ("propose", Request::Propose { connection: LOGS.into(), sql: sql.into(), note: String::new(), timespan: None }),
        ]
    };
    let refused = |r: &Rig, c: u64| r.answer_to(c).and_then(|v| v["refused"].as_str().map(str::to_string));

    // Not a table: each waits for the columns of what it reads, and is refused when they come;
    // then refused as it comes.
    let waiting: Vec<(&str, u64)> = kinds("ShopPivot | take 1").into_iter().map(|(kind, q)| (kind, r.request(q))).collect();
    for (kind, c) in &waiting {
        assert!(r.answer_to(*c).is_none(), "{kind} waits for its tables");
    }
    for (kind, c) in waiting {
        assert_eq!(r.answer(c)["refused"], refusal::KQL_NOT_A_TABLE, "{kind} when its tables came");
    }
    for (kind, q) in kinds("ShopPivot | take 1") {
        let c = r.request(q);
        assert_eq!(refused(&r, c).as_deref(), Some(refusal::KQL_NOT_A_TABLE), "{kind} as it came");
    }

    // A table: each waits for its columns, then goes on: prepared, waiting for the user, a tab.
    let waiting: Vec<u64> = kinds("AppTraces | take 3").into_iter().map(|(_, q)| r.request(q)).collect();
    assert!(waiting.iter().all(|c| r.answer_to(*c).is_none()) && r.mcp_waiting() == 0, "each waits for its tables");
    assert!(r.answer(waiting[0])["columns"].is_array(), "check_sql when its tables came");
    r.pump_until("the run to wait for the user", |r| r.mcp_waiting() == 1);
    assert_eq!(r.answer(waiting[2])["proposed"], true, "propose when its tables came");
    // And as it comes, its tables loaded.
    let [(_, check), (_, run), (_, propose)] = kinds("AppTraces | take 3");
    let c = r.request(propose);
    assert_eq!(r.answer_to(c).map(|v| v["proposed"].clone()), Some(Value::Bool(true)), "propose as it came");
    r.request(run);
    assert_eq!(r.mcp_waiting(), 2, "run as it came");
    let c = r.request(check);
    assert!(r.answer(c)["columns"].is_array(), "check_sql as it came");

    let c = r.request(Request::Explain { connection: LOGS.into(), sql: "AppTraces | take 3".into(), note: String::new() });
    assert_eq!(refused(&r, c).as_deref(), Some(refusal::NO_PLANS));
    nothing_of_the_server(&r);
}

/// A KQL request waits for the columns of the names it reads tables by, which tell a table
/// from a saved function; when they cannot be loaded (the metadata refused here), it is
/// refused rather than sent unchecked, and nothing of it reaches the server.
#[test]
fn a_query_whose_tables_cannot_be_read_is_refused() {
    let fake = FakeHttps::start(|req| match query_of(req) {
        None => Answer::json(403, r#"{"error":{"code":"InsufficientAccessError","message":"no access to the metadata"}}"#.to_string()),
        Some(_) => recorded("q-schema.json"),
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: "AppRequests | take 1".into() });
    assert_eq!(r.answer(c)["refused"], refusal::KQL_TABLES_UNREAD);
    // The functions, asked for with the columns, fail in an event of their own just after. A
    // request that comes before it waits for that answer too, and is refused for the functions
    // instead (the test below); this one is to find both failed.
    let functions = SchemaRequest::Routines { path: schema(&r, "logs").cache.default_path() };
    r.pump_until("the functions to fail too", |r| matches!(schema(r, "logs").cache.lookup(&functions), Lookup::Missing));
    let c = r.request(Request::Run { connection: LOGS.into(), sql: "AppRequests | take 1".into(), note: String::new(), timespan: None });
    assert_eq!(r.answer(c)["refused"], refusal::KQL_TABLES_UNREAD);
    assert!(r.card().is_none() && r.mcp_waiting() == 0, "nothing waits for the user");
    assert!(fake.requests().iter().all(|q| query_of(q).is_none()), "no query was sent");
    nothing_of_the_server(&r);
}

/// The columns of a text's tables and the target's functions are asked for together and fail one
/// after the other. A request that comes between the two failures asks for the columns again and
/// waits for the functions asked for before it, so whichever failure comes next refuses it, each
/// with its own words. Either way it gets one answer, and nothing of it is sent.
#[test]
fn a_request_between_two_failures_is_refused_for_the_next() {
    let logs = format!("[[connection]]\nid = \"logs\"\nname = \"{LOGS}\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nmcp = \"run\"\n");
    for functions_first in [true, false] {
        let Some(mut r) = Rig::builder().connections(&logs).mcp("/home/me/shop-backend").scripted() else { return };
        let run = |r: &mut Rig| r.request(Request::Run { connection: LOGS.into(), sql: "AppRequests | take 1".into(), note: String::new(), timespan: None });
        let refused = |r: &Rig, c: u64| r.answer_to(c).map(|v| v["refused"].clone());
        let fails = |r: &mut Rig, request: &SchemaRequest| {
            let e = DbError::new(Stage::Schema, "no access to the metadata");
            r.event(Event::Schema { connection: "logs".into(), request: request.clone(), result: Err(e) });
        };

        let first = run(&mut r);
        let path = schema(&r, "logs").cache.default_path();
        let columns = SchemaRequest::Columns { path: path.clone(), table: "AppRequests".into() };
        let functions = SchemaRequest::Routines { path };
        fails(&mut r, &columns);
        assert_eq!(refused(&r, first), Some(refusal::KQL_TABLES_UNREAD.into()));

        let second = run(&mut r);
        assert_eq!(refused(&r, second), None, "it waits for its tables and the functions");
        let (next, why) = if functions_first { (&functions, refusal::KQL_FUNCTIONS_UNREAD) } else { (&columns, refusal::KQL_TABLES_UNREAD) };
        fails(&mut r, next);
        assert_eq!(refused(&r, second), Some(why.into()), "functions first: {functions_first}");
        fails(&mut r, if functions_first { &columns } else { &functions });

        assert_eq!((r.answers_to(first), r.answers_to(second)), (1, 1));
        assert!(r.card().is_none() && r.mcp_waiting() == 0, "nothing waits for the user");
        for kind in ["Check", "Run"] {
            assert_eq!(commands(&r.rec, kind), Vec::<String>::new(), "no query was sent");
        }
        assert_eq!(commands(&r.rec, "LoadSchema").len(), 3, "the columns twice, the functions once");
    }
}

/// The hardening review of 2026-12-03 (F4): the server calls a saved function without parameters
/// by its bare name where a value goes as well as where a table goes (`where ShopTotal > 1`), which no
/// check of the text can tell from a column. A KQL request waits for the target's functions,
/// which the metadata lists, and a query that writes the name of one anywhere is refused before
/// anything of it is sent; one that writes none goes on.
#[test]
fn a_saved_function_named_where_a_value_goes_is_refused() {
    let meta = {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs/meta-la-cut.json");
        let mut m: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        m["functions"] = serde_json::json!([{ "id": "f/ShopTotal", "name": "ShopTotal", "body": "toscalar(AppRequests | count)" }]);
        m.to_string()
    };
    let fake = FakeHttps::start(move |req| match query_of(req) {
        None => Answer::json(200, meta.clone()),
        Some(_) => recorded("q-schema.json"),
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    for kql in
        ["print x = ShopTotal", "AppRequests | extend t = ShopTotal", "AppRequests | where ['ShopTotal'] > 0", "AppRequests | project p = Properties.ShopTotal"]
    {
        let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: kql.into() });
        assert_eq!(r.answer(c)["refused"], refusal::KQL_FUNCTION_NAME, "check_sql {kql}");
        let c = r.request(Request::Run { connection: LOGS.into(), sql: kql.into(), note: String::new(), timespan: None });
        assert_eq!(r.answer(c)["refused"], refusal::KQL_FUNCTION_NAME, "run {kql}");
    }
    assert!(r.card().is_none() && r.mcp_waiting() == 0, "nothing waits for the user");
    assert!(fake.requests().iter().all(|q| query_of(q).is_none()), "no query was sent");
    let c = r.request(Request::CheckSql { connection: LOGS.into(), sql: "AppRequests | take 1".into() });
    let v = r.answer(c);
    assert!(v["columns"].as_array().is_some_and(|c| !c.is_empty()), "{v}");
    nothing_of_the_server(&r);
}

/// A partial/capped Azure Monitor Logs result (`PartialError`) is never reported as `ok` with
/// `more: false` to an MCP client: it reports a fixed safe incomplete error and marks `more`.
#[test]
fn an_incomplete_azure_result_is_not_reported_ok_to_mcp() {
    let fake = FakeHttps::start(|req| match query_of(req) {
        None => recorded("meta-la-cut.json"),
        Some(_) => Answer::json(
            200,
            r#"{"tables":[{"name":"PrimaryResult","columns":[{"name":"TimeGenerated","type":"datetime"}],"rows":[["2026-12-03T10:00:00Z"]]}],"error":{"code":"PartialError","message":"There were some errors when processing your query.","details":[{"code":"PartialError","message":"Result set truncation has occurred (64 MB)"}]}}"#,
        ),
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let c = r.request(Request::Run { connection: LOGS.into(), sql: "AppRequests | take 5".into(), note: String::new(), timespan: None });
    r.pump_until("the request to wait for the user", |r| r.mcp_waiting() == 1);
    r.open_card();
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let st = &v["statements"][0];
    assert!(st["outcome"]["error"]["message"].as_str().is_some_and(|m| m.contains("incomplete")), "{v}");
    assert_eq!(st["result_sets"][0]["more_rows"], true, "{v}");
    nothing_of_the_server(&r);
}
