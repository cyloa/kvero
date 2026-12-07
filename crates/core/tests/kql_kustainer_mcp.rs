//! What the review of the MCP client's KQL checks found (2026-12-03), shown against Kustainer,
//! the Kusto engine in a container, beside `kql_kustainer.rs`:
//!
//! - a query can name its columns after values of the data (`evaluate pivot()`, `bag_unpack()`),
//!   so `getschema` gives values; the check refuses those plugins however they are written, and
//!   should one get past it, [`KqlNames`] withholds the values;
//! - the server calls a function by any of its bracketed names (`['database'](…)`,
//!   `[@'database'](…)`, `['data' 'base'](…)`), and the check refuses each;
//! - the plugins the check lets through (`kql::SAFE_PLUGINS`) name no column after a value,
//!   and their answers reach the client with every name their documentation gives.
//!
//! And what its second review found the same day, each oracle with the check that closes it:
//!
//! - a `let` may bind a word that starts other statements (`pattern`, `restrict`, …), and a
//!   statement of that word alone is a query the server runs in full before the checked one,
//!   its rows first in the answer; the check reads statements by their grammar;
//! - a `;` inside a `let` function's braces ends no statement;
//! - a saved function hides its code: one that names columns after values tells them through
//!   how many columns `project-keep` keeps, a call reaches `database()`, and a scalar one
//!   returns a value; the server reaches one by a call, by its bare name where a table goes,
//!   through `table()`, and a view through `union *`, `search` and `find`. The check refuses
//!   the calls and the wildcards, and a name in a table's place that the metadata does not list;
//! - no function the check lets a query call can be the name of a saved one (the server
//!   reserves each), and the type names it lets through are all the server writes.
//!
//! And what the hardening review of that day found (`docs/dev/plans/PLAN-APPINSIGHTS.md`,
//! section 9):
//!
//! - the server reads a typed literal (`datetime(`, `long(`, … twelve words) raw up to the
//!   first `)` after it, so `datetime('1) | … // ')` runs all of `| …`, which the check read as
//!   a string; the check now refuses a text where the two would end a literal apart, a string
//!   left open, and brackets that do not pair up;
//! - an option's value of more than one token (`kind=dynamic([1])`) hid the table after it,
//!   and a name that starts with a digit (`1abc`) was read as a number and a name; both are
//!   read as the server reads them now;
//! - a saved function without parameters is called by its bare name in a comparison
//!   (`where Secret == ScalarF`); the check refuses a text that writes the name of one of the
//!   target's functions anywhere;
//! - `getschema`'s answer does not depend on the data, also with `assert()` or a runtime
//!   error inside `toscalar()`, so it is no oracle for `check_sql`.
//!
//! Needs Docker and the Kustainer image (about 3.5 GB), so it is ignored:
//! `cargo test -p kvero-core --test kql_kustainer_mcp -- --ignored --nocapture`. The container
//! is named `kvero-test-kusto-…`, publishes its port on 127.0.0.1 with a port Docker picks, and
//! is removed at the end (`kvero_testkit::Kusto`). A file of its own, so that it does not start
//! its container while `kql_kustainer.rs` has one running.

use kvero_core::assist::check::{self, Purpose};
use kvero_core::assist::{KqlNames, refusal};
use kvero_core::driver::Engine;
use kvero_core::kql::{Catalog, Column, TableColumns, called_functions, getschema_query, is_column_type};
use kvero_testkit::Kusto;
use serde_json::Value;

/// The table's values that could become names: none may reach the client as one.
const VALUES: &[&str] = &["alice@example.com", "hunter2", "id-one", "id-two"];

/// Queries whose columns the server names after values, each as the review wrote it or as it
/// could be hidden: behind a hint, by a bracketed name, by joined strings.
const VALUES_AS_NAMES: &[&str] = &[
    "Logins | evaluate pivot(Secret)",
    "Logins | evaluate hint.distribution = single pivot(Secret)",
    "Logins | evaluate [@'pivot'](Secret)",
    "Logins | evaluate [ 'piv' 'ot' ](Secret)",
    "Logins | summarize b = make_bag(bag_pack(Secret, N)) | evaluate bag_unpack(b)",
    "Logins | project b = bag_pack(Secret, N) | evaluate ['bag_unpack'](b)",
];

/// `database()` by the bracketed names the server takes for it.
const BRACKETED: &[&str] = &[
    "['database']('NetDefaultDB').Logins | count",
    "[\"database\"]('NetDefaultDB').Logins | count",
    "[@'database']('NetDefaultDB').Logins | count",
    "[ h@'database' ]('NetDefaultDB').Logins | count",
    "[H'database']('NetDefaultDB').Logins | count",
    "['data' \"base\"]('NetDefaultDB').Logins | count",
    "[```database```]('NetDefaultDB').Logins | count",
    "[~~~database~~~]('NetDefaultDB').Logins | count",
    "['datab\\x61se']('NetDefaultDB').Logins | count",
];

/// A use of each plugin the check lets through that takes a table of its input.
const ALLOWED: &[&str] = &[
    "Logins | evaluate narrow()",
    "Logins | evaluate hint.distribution = single ['narrow']()",
    "Logins | evaluate autocluster()",
    "Logins | evaluate basket()",
    "Logins | extend Split = iff(N > 1, 'x', 'y') | evaluate diffpatterns(Split, 'x', 'y')",
    "Logins | evaluate diffpatterns_text(Secret, N > 1)",
    "Logins | summarize h0 = hll(Secret), h1 = hll(Id) | evaluate dcount_intersect(h0, h1)",
    "Logins | order by Ts asc | evaluate rows_near(N > 1, 1)",
    "Logins | evaluate activity_counts_metrics(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d)",
    "Logins | evaluate sliding_window_counts(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d, 1d)",
    "Logins | evaluate session_count(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d, 1d)",
    "Logins | evaluate activity_metrics(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d)",
    "Logins | evaluate new_activity_metrics(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d)",
    "Logins | evaluate active_users_count(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d, 1d, 1, 1d)",
    "Logins | evaluate activity_engagement(Id, Ts, 1d, 2d)",
    "Logins | evaluate funnel_sequence_completion(Id, Ts, datetime(2026-01-01), datetime(2026-01-03), 1d, Secret, \
     dynamic(['alice@example.com', 'hunter2']), dynamic([1d]))",
    "Logins | evaluate sequence_detect(Ts, 5d, 10d, a = N == 1, b = N == 2, Id)",
];

/// The names an allowed plugin's answer has that its documentation does not give, which stay
/// withheld: Kustainer's `funnel_sequence_completion` adds `StepId`, which its page on Microsoft
/// Learn names nowhere (2026-12-03).
const UNDOCUMENTED: &[(&str, &str)] = &[("funnel_sequence_completion", "StepId")];

/// The one table, all loaded, as the schema cache would have it.
struct Logins;

impl Catalog for Logins {
    fn columns(&self, name: &str) -> TableColumns {
        if name != "Logins" {
            return TableColumns::NotATable;
        }
        let col = |n: &str, t: &str| Column { name: n.into(), ty: Some(t.into()), table: Some("Logins".into()) };
        TableColumns::Known(vec![col("Secret", "string"), col("N", "long"), col("Ts", "datetime"), col("Id", "string")])
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some(vec!["Logins".into()])
    }

    fn function_names(&self) -> Option<Vec<String>> {
        Some(SAVED.iter().map(|f| f.to_string()).collect())
    }
}

/// The saved functions the test makes, as the target's metadata would list them.
const SAVED: &[&str] = &["PivotF", "ViaDb", "LoginView", "with", "1abc", "1mins", "ScalarF", "NumF"];

/// The server's error message in an answer it refused.
fn message(err: &str) -> String {
    let json = err.split_once(": ").map_or(err, |(_, b)| b);
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v["error"]["@message"].as_str().map(str::to_string))
        .unwrap_or_else(|| err.chars().take(300).collect())
}

/// The rows of the first table of the server's answer to `query`, each cell as text.
fn first_rows(kusto: &Kusto, query: &str) -> Result<Vec<Vec<String>>, String> {
    let answer = kusto.query(query).map_err(|e| message(&e))?;
    let v: Value = serde_json::from_str(&answer).map_err(|e| e.to_string())?;
    let rows = v["Tables"][0]["Rows"].as_array().ok_or("no rows")?;
    Ok(rows.iter().map(|r| r.as_array().into_iter().flatten().map(|c| c.as_str().map_or_else(|| c.to_string(), str::to_string)).collect()).collect())
}

/// `query`'s columns as the server's `getschema` gives them: name, `DataType`, `ColumnType`.
fn server_schema(kusto: &Kusto, query: &str) -> Result<Vec<[String; 3]>, String> {
    let rows = first_rows(kusto, &format!("{query}\n| getschema"))?;
    Ok(rows.into_iter().map(|r| [r[0].clone(), r[2].clone(), r[3].clone()]).collect())
}

/// The names of `query`'s columns as the server's `getschema` gives them.
fn server_names(kusto: &Kusto, query: &str) -> Result<Vec<String>, String> {
    Ok(server_schema(kusto, query)?.into_iter().map(|[n, _, _]| n).collect())
}

/// The check's verdict on `kql` with the target's tables: the text's, then whether each name
/// in a table's place is one of [`Logins`].
fn verdict_with_tables(kql: &str) -> Result<(), String> {
    verdict(kql)?;
    let read = check::check_kql(kql, Purpose::Run).map_err(str::to_string)?;
    match check::kql_tables(&read, &Logins) {
        Ok(true) => Ok(()),
        Ok(false) => Err("waits for the tables".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Words that start statements other than queries, each of which a `let` may bind.
const STATEMENT_WORDS: &[&str] = &["pattern", "alias", "restrict", "declare", "let", "query_parameters", "access", "database", "view"];

/// The ways a query reaches the saved function `PivotF`, whose columns are named after the
/// values of `Logins.Secret`, and the refusal of each.
const ROUTES: &[(&str, &str)] = &[
    ("PivotF()", refusal::KQL_FUNCTION),
    ("['PivotF']()", refusal::KQL_FUNCTION),
    ("table('PivotF')", refusal::KQL_FUNCTION),
    ("table('Piv' 'otF')", refusal::KQL_FUNCTION),
    ("PivotF", refusal::KQL_NOT_A_TABLE),
    ("['PivotF']", refusal::KQL_NOT_A_TABLE),
    ("union PivotF", refusal::KQL_NOT_A_TABLE),
    ("Logins | union PivotF", refusal::KQL_NOT_A_TABLE),
    ("Logins | join kind=inner PivotF on N", refusal::KQL_NOT_A_TABLE),
    ("Logins | lookup PivotF on N", refusal::KQL_NOT_A_TABLE),
    ("let t = materialize(PivotF); t", refusal::KQL_NOT_A_TABLE),
    ("let f = (T:(*)) { T }; f(PivotF)", refusal::KQL_NOT_A_TABLE),
    ("let PivotF = PivotF; PivotF", refusal::KQL_NOT_A_TABLE),
];

/// Queries that read the view `LoginView` without naming it, as the server shows: the table
/// names it gives hold the view's.
const WILDCARDS: &[&str] = &[
    "union withsource=S * | distinct S",
    "union withsource=S Log* | distinct S",
    "search 'hunter2' | distinct $table",
    "search in (Log*) 'hunter2' | distinct $table",
    "find where Secret == 'hunter2' | distinct source_",
    "find in (*) where Secret == 'hunter2' | distinct source_",
];

/// What the second review found, each oracle shown on the server and refused by the check.
fn second_review(kusto: &Kusto, wrong: &mut Vec<String>) {
    // A `let` named like a statement word hides a query that runs in full. Before, the check
    // sent the text with `getschema` after it, and the first table of the answer was the
    // hidden query's rows, values in the columns read as `getschema`'s.
    for w in STATEMENT_WORDS {
        let kql = format!("let {w} = Logins | project ColumnName = 'N', ColumnType = Secret;\n{w};\nprint x = 1");
        match first_rows(kusto, &format!("{kql}\n| getschema")) {
            Ok(rows) if rows.iter().flatten().any(|c| VALUES.contains(&c.as_str())) => {}
            other => wrong.push(format!("{kql:?}\n  hides no query on the server: {other:?}")),
        }
        if verdict(&kql) != Err(refusal::KQL_BATCH.to_string()) || getschema_query(&kql).is_ok() {
            wrong.push(format!("{kql:?}\n  the check: {:?}, {:?}", verdict(&kql), getschema_query(&kql)));
        }
    }

    // A `let` function's body with statements of its own is one query.
    let body = "let f = (x:long) { let y = x * 2; y + 1 };\nLogins | extend z = f(N)";
    match getschema_query(body).map(|q| first_rows(kusto, &q)) {
        Ok(Ok(rows)) if rows.last().is_some_and(|r| r[0] == "z" && r[3] == "long") => {}
        other => wrong.push(format!("{body:?}\n  {other:?}")),
    }
    if let Err(e) = verdict_with_tables(body) {
        wrong.push(format!("{body:?}\n  the check refused it: {e}"));
    }

    // Saved functions: one naming its columns after values, one calling database(), a view,
    // and a scalar one named like a keyword that returns a value.
    for f in [
        ".create function PivotF() { Logins | evaluate pivot(Secret) }",
        ".create function ViaDb() { database('NetDefaultDB').Logins | project N }",
        ".create function with (view=true) LoginView() { Logins | project Secret }",
        ".create function ['with']() { toscalar(Logins | where N == 2 | project Secret) }",
    ] {
        kusto.mgmt(f).unwrap_or_else(|e| panic!("{}", message(&e)));
    }
    for (route, why) in ROUTES {
        let keep = |p: &str| server_names(kusto, &format!("{route} | project-keep [{p}]")).map(|n| n.len());
        match (keep("'hun*'"), keep("'hum*'")) {
            (Ok(hit), Ok(miss)) if hit != miss => {}
            other => wrong.push(format!("{route}\n  shows nothing of the values: {other:?}")),
        }
        let kql = format!("{route} | project-keep ['hun*']");
        if verdict_with_tables(&kql) != Err(why.to_string()) {
            wrong.push(format!("{kql}\n  the check: {:?}", verdict_with_tables(&kql)));
        }
    }
    let ty = |guess: &str| server_schema(kusto, &format!("PivotF() | project t = column_ifexists('{guess}', '')")).map(|c| c[0][2].clone());
    if ty("hunter2") == ty("hunter3") {
        wrong.push(format!("column_ifexists tells nothing: {:?}", ty("hunter2")));
    }
    let scalar = "print x = with()";
    match first_rows(kusto, scalar) {
        Ok(rows) if rows.iter().flatten().any(|c| c == "hunter2") => {}
        other => wrong.push(format!("{scalar}\n  returns no value: {other:?}")),
    }
    for (kql, why) in [
        (scalar, refusal::KQL_FUNCTION),
        ("Logins | where N == 1 and with() startswith 'h' | count", refusal::KQL_FUNCTION),
        ("ViaDb() | count", refusal::KQL_FUNCTION),
        ("ViaDb | count", refusal::KQL_NOT_A_TABLE),
    ] {
        if let Err(e) = kusto.query(kql) {
            wrong.push(format!("{kql}\n  the server refused it, so it shows nothing: {}", message(&e)));
        }
        if verdict_with_tables(kql) != Err(why.to_string()) {
            wrong.push(format!("{kql}\n  the check: {:?}", verdict_with_tables(kql)));
        }
    }
    for kql in WILDCARDS {
        match first_rows(kusto, kql) {
            Ok(rows) if rows.iter().flatten().any(|c| c == "LoginView") => {}
            other => wrong.push(format!("{kql}\n  reads no view: {other:?}")),
        }
        if verdict(kql) != Err(refusal::KQL_WILDCARD.to_string()) {
            wrong.push(format!("{kql}\n  the check: {:?}", verdict(kql)));
        }
    }

    // Every function a query may call is KQL's own: the server reserves its name, so no saved
    // function has it, bracketed or not.
    let mut creatable = Vec::new();
    for f in called_functions() {
        if kusto.mgmt(&format!(".create function ['{f}']() {{ 1 }}")).is_ok() {
            creatable.push(f);
            let _ = kusto.mgmt(&format!(".drop function ['{f}']"));
        }
    }
    if !creatable.is_empty() {
        wrong.push(format!("saved functions can be named {creatable:?}, which the check takes for KQL's own"));
    }

    // The type names the server writes, for every type and the aliases a column is declared
    // with, in `getschema`'s `ColumnType` (the one the check reads) and in a query's answer, are
    // all ones the check lets through. `getschema`'s `DataType` writes .NET names, which nothing
    // reads, and the check lets none of them through.
    let types = "datatable(a:boolean, b:int64, c:double, d:date, e:time, f:uniqueid, g:bool, h:int, i:long, j:real, k:decimal, \
                 l:string, m:datetime, n:timespan, o:guid, p:dynamic) [false, 1, 1.5, datetime(2026-01-01), 1d, \
                 guid(00000000-0000-0000-0000-000000000000), true, 1, 1, 1.5, 1.5, 'x', datetime(2026-01-01), 1d, \
                 guid(00000000-0000-0000-0000-000000000000), dynamic({})]";
    match server_schema(kusto, types) {
        Ok(cols) => {
            let other: Vec<&String> = cols.iter().map(|[_, _, c]| c).filter(|t| !is_column_type(t)).collect();
            let dotnet: Vec<&String> = cols.iter().map(|[_, d, _]| d).filter(|t| is_column_type(t)).collect();
            if cols.len() != 16 || !other.is_empty() {
                wrong.push(format!("getschema writes types the check withholds: {other:?} of {cols:?}"));
            }
            if !dotnet.is_empty() {
                wrong.push(format!("getschema's DataType writes names the check takes for KQL's: {dotnet:?}"));
            }
        }
        Err(e) => wrong.push(format!("{types}\n  {e}")),
    }
    match kusto.query(types).map_err(|e| message(&e)).and_then(|a| serde_json::from_str::<Value>(&a).map_err(|e| e.to_string())) {
        Ok(v) => {
            let cols = v["Tables"][0]["Columns"].as_array().cloned().unwrap_or_default();
            let other: Vec<String> = cols.iter().map(|c| c["ColumnType"].as_str().unwrap_or_default().to_string()).filter(|t| !is_column_type(t)).collect();
            if cols.len() != 16 || !other.is_empty() {
                wrong.push(format!("an answer's columns have types the check withholds: {other:?}"));
            }
        }
        Err(e) => wrong.push(format!("{types}\n  {e}")),
    }
}

/// The words before `(` that the server reads as a typed literal, raw up to the first `)`
/// after it, whatever lies between.
const LITERAL_WORDS: &[&str] = &["datetime", "date", "time", "timespan", "guid", "long", "int", "int64", "real", "double", "decimal", "bool"];

/// Openings of a string that the check, reading on from inside such a literal, would have
/// taken past the literal's `)`.
const OPENERS: &[&str] = &["'", "\"", "@'", "@\"", "h'", "```", "~~~"];

/// Ways to `PivotF` behind an option's value of more than one token (F2), each refused as a
/// name in a table's place that is no table.
const OPTION_ROUTES: &[&str] = &[
    "union kind=dynamic([1]) PivotF",
    "union hint.concurrency=long(1) PivotF",
    "union hint.spread=bool(true) PivotF",
    "union withsource='a' 'b' PivotF",
    "Logins | join hint.distribution=long(1) PivotF on N",
    "Logins | join hint.num_partitions=dynamic([1]) (PivotF) on N",
    "let u = union kind=dynamic([1]) PivotF; u",
];

/// Ways to the saved functions `1abc` and `1mins` (`PivotF`'s body), which the server reads by
/// their names that start with a digit (F3).
const DIGIT_ROUTES: &[&str] = &[
    "1abc",
    "1mins",
    "Logins | union 1abc",
    "union 1abc, Logins",
    "Logins | join kind=inner 1abc on N",
    "Logins | lookup 1abc on N",
    "let t = 1abc; t",
    "let f = (T:(*)) { T }; f(1abc)",
];

/// Queries whose `getschema` might have depended on a value (F6): each is asked with `S` as
/// `hunter2`, which `Logins` has, and as `nothere`, which it has not.
const VALUE_DEPENDENT: &[&str] = &[
    "print x = toscalar(Logins | where Secret == 'S' | project assert(false, 'boom'))",
    "print x = toscalar(Logins | where Secret == 'S' | summarize assert(count() == 0, 'boom'))",
    "print x = assert(toscalar(Logins | where Secret == 'S' | count) == 0, 'boom')",
    "Logins | where N == toscalar(Logins | where Secret == 'S' | project assert(false, 'boom'))",
    "print x = toscalar(Logins | where Secret == 'S' | project toint(1) / toint(0))",
    "print x = range(1, toscalar(Logins | where Secret == 'S' | count) * 2000000000, 1)",
    "Logins | take toscalar(Logins | where Secret == 'S' | count) - 1",
    "range x from 1 to 5 step toscalar(Logins | where Secret == 'S' | count)",
    "Logins | summarize count() by bin(Ts, toscalar(Logins | where Secret == 'S' | count) * 1d)",
    "Logins | summarize p = percentile(N, toscalar(Logins | where Secret == 'S' | count) * 200)",
    "print x = repeat('a', toscalar(Logins | where Secret == 'S' | count) - 1)",
    "Logins | partition hint.concurrency = toscalar(Logins | where Secret == 'S' | count) by N (take 1)",
    "Logins | extend x = toscalar(Logins | where Secret == 'S' | count) | where x > 0 | project assert(x == 0, 'boom')",
    "print x = toscalar(Logins | where Secret == 'S' | project N) | project y = column_ifexists(tostring(x), 1)",
];

/// What the hardening review of 2026-12-03 found (`docs/dev/plans/PLAN-APPINSIGHTS.md`,
/// section 9), each shown on the server and refused by the check; and what it suspected, shown
/// to tell nothing.
fn hardening_review(kusto: &Kusto, wrong: &mut Vec<String>) {
    for f in [
        ".create function ['1abc']() { Logins | evaluate pivot(Secret) }",
        ".create function ['1mins']() { Logins | evaluate pivot(Secret) }",
        ".create function ScalarF() { toscalar(Logins | where N == 2 | project Secret) }",
        ".create function NumF() { toscalar(Logins | summarize max(N)) }",
    ] {
        kusto.mgmt(f).unwrap_or_else(|e| panic!("{}", message(&e)));
    }

    // F1: the server reads a typed literal raw up to the first `)` after it, so the text after
    // it runs, where the check would have read a string or a comment. Each word hides text so,
    // with a value of its type after the quote; but `int64`, which the server reads so too
    // (its error quotes all of `int64('1)`) and then refuses for anything but a number.
    for w in LITERAL_WORDS {
        let value = if *w == "guid" { "74be27de-1e4e-49d9-b579-fe0b331d3642" } else { "1" };
        let mut hides = false;
        for o in OPENERS.iter().map(|o| o.to_string()).chain(["\n'".to_string()]) {
            let kql = format!("print a = {w}({o}{value}) | extend SENT = 1 // ')");
            if server_names(kusto, &kql).is_ok_and(|n| n.iter().any(|c| c == "SENT")) {
                hides = true;
            }
            if verdict(&kql).is_ok() {
                wrong.push(format!("{kql:?}\n  the check let it through"));
            }
        }
        if hides != (*w != "int64") {
            wrong.push(format!("{w}(…) hides text on the server: {hides}"));
        }
    }
    let pivot = "Logins | where Ts > datetime(```2020-01-01) | evaluate pivot(Secret)";
    match server_names(kusto, pivot) {
        Ok(names) if names.iter().any(|n| VALUES.contains(&n.as_str())) => {}
        other => wrong.push(format!("{pivot}\n  shows no value: {other:?}")),
    }
    if verdict(pivot).is_ok() {
        wrong.push(format!("{pivot}\n  the check let it through"));
    }

    // F2 and F3: a table's place the check read as a value, and names that start with a digit.
    for route in OPTION_ROUTES.iter().chain(DIGIT_ROUTES) {
        let keep = |p: &str| server_names(kusto, &format!("{route} | project-keep [{p}]")).map(|n| n.len());
        match (keep("'hun*'"), keep("'hum*'")) {
            (Ok(hit), Ok(miss)) if hit != miss => {}
            other => wrong.push(format!("{route}\n  shows nothing of the values: {other:?}")),
        }
        let kql = format!("{route} | project-keep ['hun*']");
        if verdict_with_tables(&kql) != Err(refusal::KQL_NOT_A_TABLE.to_string()) {
            wrong.push(format!("{kql}\n  the check: {:?}", verdict_with_tables(&kql)));
        }
    }
    // The check's lexer reads a run that starts with a digit as the server does: one name, or
    // one number.
    for name in ["1abc", "1e1d", "1mins", "1secs", "0xg", "1_000", "$1", "1D", "1w", "1ns"] {
        let one = kvero_core::kql::tokenize(name).len() == 1 && kvero_core::kql::tokenize(name)[0].kind == kvero_core::sql::TokenKind::Word;
        if kusto.query(&format!("print {name} = 1")).is_err() || !one {
            wrong.push(format!("{name}: a name to the server {}, to the check {one}", kusto.query(&format!("print {name} = 1")).is_ok()));
        }
    }
    for number in ["1d", "1e5", "1E+5", "0x1F", "10m", "1nanosecond", "2micros", "1.5h"] {
        let one = kvero_core::kql::tokenize(number).len() == 1 && kvero_core::kql::tokenize(number)[0].kind == kvero_core::sql::TokenKind::Number;
        if kusto.query(&format!("print x = {number}")).is_err() || kusto.query(&format!("print {number} = 1")).is_ok() || !one {
            wrong.push(format!("{number}: a number to the check {one}, and to the server?"));
        }
    }

    // F4: a saved function without parameters is called by its bare name in a comparison.
    let count = |kql: &str| first_rows(kusto, kql).map(|r| r[0][0].clone());
    match (count("Logins | where NumF > 1 | count"), count("Logins | where NumF > 2 | count"), count("Logins | where Secret == ScalarF | count")) {
        (Ok(a), Ok(b), Ok(c)) if a == "2" && b == "0" && c == "1" => {}
        other => wrong.push(format!("NumF and ScalarF tell nothing: {other:?}")),
    }
    for kql in ["Logins | where NumF > 1 | count", "Logins | where Secret == ScalarF | count", "print x = ScalarF == 'hunter2'", "Logins | where ['NumF'] > 1"]
    {
        if verdict_with_tables(kql) != Err(refusal::KQL_FUNCTION_NAME.to_string()) {
            wrong.push(format!("{kql}\n  the check: {:?}", verdict_with_tables(kql)));
        }
    }

    // F6, suspected and not so: the answer of `getschema` is the same whatever the data holds,
    // so `check_sql`, which no one approves, tells nothing through it.
    for form in VALUE_DEPENDENT {
        let ask = |value: &str| server_schema(kusto, &form.replace("'S'", &format!("'{value}'")));
        let (has, lacks) = (ask("hunter2"), ask("nothere"));
        if has != lacks {
            wrong.push(format!("{form}\n  getschema tells the value: {has:?} against {lacks:?}"));
        }
    }
}

/// The check's verdict on `kql` for `check_sql` and for a run: the same, or both told apart.
fn verdict(kql: &str) -> Result<(), String> {
    let one = check::one_statement(Engine::AzureLogs, kql).map(|_| ());
    let run = check::check(Engine::AzureLogs, kql, Purpose::Run).map(|_| ());
    if one != run {
        return Err(format!("check_sql {one:?}, run {run:?}"));
    }
    one.map_err(str::to_string)
}

#[test]
#[ignore = "needs Docker and the Kustainer image (about 3.5 GB)"]
fn kustainer_shows_what_the_mcp_checks_refuse() {
    let kusto = Kusto::start();
    kusto.mgmt(".create table Logins (Secret: string, N: long, Ts: datetime, Id: string)").unwrap_or_else(|e| panic!("{}", message(&e)));
    kusto
        .mgmt(
            ".set-or-append Logins <| datatable(Secret: string, N: long, Ts: datetime, Id: string) \
             ['alice@example.com', 1, datetime(2026-01-01), 'id-one', 'hunter2', 2, datetime(2026-01-02), 'id-two']",
        )
        .unwrap_or_else(|e| panic!("{}", message(&e)));
    let mut wrong = Vec::new();

    for q in VALUES_AS_NAMES {
        let names = match server_names(&kusto, q) {
            Ok(n) => n,
            Err(e) => {
                wrong.push(format!("{q}\n  the server refused it, so it shows nothing: {e}"));
                continue;
            }
        };
        if !names.iter().any(|n| VALUES.contains(&n.as_str())) {
            wrong.push(format!("{q}\n  no value among the names, so it shows nothing: {names:?}"));
        }
        if verdict(q) != Err(refusal::KQL_PLUGIN.to_string()) {
            wrong.push(format!("{q}\n  the check: {:?}", verdict(q)));
        }
        let given = KqlNames::of(q, &Logins);
        for n in names.iter().filter(|n| VALUES.contains(&n.as_str())) {
            if given.name(n).as_str() == n {
                wrong.push(format!("{q}\n  {n:?} would reach the client"));
            }
        }
    }

    for q in BRACKETED {
        if let Err(e) = kusto.query(q) {
            wrong.push(format!("{q}\n  the server refused it, so it shows nothing: {}", message(&e)));
        }
        if verdict(q) != Err(refusal::KQL_OTHER_RESOURCES.to_string()) {
            wrong.push(format!("{q}\n  the check: {:?}", verdict(q)));
        }
    }

    // The allowed plugins' answers keep their names: the input's and the arguments' from the
    // text and the schema, the plugins' own from their documentation (`kql::plugin_columns`).
    for q in ALLOWED {
        match server_names(&kusto, q) {
            Ok(names) => {
                if let Some(v) = names.iter().find(|n| VALUES.contains(&n.as_str())) {
                    wrong.push(format!("{q}\n  names a column after the value {v:?}: {names:?}"));
                }
                let given = KqlNames::of(q, &Logins);
                let open = |n: &str| UNDOCUMENTED.iter().any(|(p, c)| q.contains(&format!("evaluate {p}(")) && *c == n);
                let withheld: Vec<&String> = names.iter().filter(|n| given.name(n).as_str() != n.as_str() && !open(n)).collect();
                if !withheld.is_empty() {
                    wrong.push(format!("{q}\n  withheld {withheld:?} of {names:?}"));
                }
            }
            Err(e) => wrong.push(format!("{q}\n  the server refused it: {e}")),
        }
        if let Err(e) = verdict(q) {
            wrong.push(format!("{q}\n  the check refused it: {e}"));
        }
    }
    second_review(&kusto, &mut wrong);
    hardening_review(&kusto, &mut wrong);
    eprintln!(
        "{} queries naming columns after values, {} bracketed calls, {} allowed plugins, {} ways to a saved function, {} wildcards, \
         {} functions a query may call, {} typed literals, {} ways behind options and digits, {} value-dependent forms",
        VALUES_AS_NAMES.len(),
        BRACKETED.len(),
        ALLOWED.len(),
        ROUTES.len() + OPTION_ROUTES.len() + DIGIT_ROUTES.len(),
        WILDCARDS.len(),
        called_functions().len(),
        LITERAL_WORDS.len() * (OPENERS.len() + 1),
        OPTION_ROUTES.len() + DIGIT_ROUTES.len(),
        VALUE_DEPENDENT.len()
    );
    assert!(wrong.is_empty(), "{} disagreements:\n{}", wrong.len(), wrong.join("\n"));
}
