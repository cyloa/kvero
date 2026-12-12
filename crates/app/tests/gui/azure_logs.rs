//! A tab on Azure Monitor Logs on the real engine, against a fake query API serving an answer
//! A1 recorded and a fake Azure CLI (never Azure, never the user's own `az`): the tab starts
//! with the profile's time range and sends every run with it, made absolute at the run's start;
//! the rows reach the grid, and the status line shows the range the result covers and what the
//! server says it cost. A range picked for the tab goes with the next run. A workspace's tree
//! puts the tables with data in the last 30 days first, and the server's errors are marked in
//! the editor where it says they are.
//!
//! Unix only: the fake `az` is a shell script.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use kvero_core::driver::TimeRange;
use kvero_testkit::{Answer, FakeHttps};

use super::*;

pub(super) const WS: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";

/// An answer A1 recorded, gzipped and chunked as it came.
pub(super) fn recorded(name: &str) -> Answer {
    recorded_as(200, name)
}

/// [`recorded`], with the status it came with.
pub(super) fn recorded_as(status: u16, name: &str) -> Answer {
    Answer::file(status, PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs").join(name)).gzip().chunked()
}

/// The query a request sent, `None` for the metadata's GET.
fn query_of(req: &kvero_testkit::Recorded) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(&req.body).ok()?.get("query")?.as_str().map(str::to_string)
}

/// The app with one workspace on the fake API, an hour by default.
fn logs_rig(fake: &FakeHttps, az_dir: &Path) -> Option<Rig> {
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir)), ..Settings::default() };
    Rig::builder().connections(&logs).settings(settings).start()
}

/// A fake `az` in `dir` that answers every request for a token with the same made-up one, good
/// for an hour; the setting `[azure] cli` that runs it.
pub(super) fn fake_az(dir: &Path) -> String {
    let exp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() + 3600;
    // `{"alg":"none"}` and `{"upn":"ann@contoso.com"}`, base64url: nothing checks a signature.
    let token = "eyJhbGciOiJub25lIn0.eyJ1cG4iOiJhbm5AY29udG9zby5jb20ifQ.not-signed";
    let script = dir.join("az");
    std::fs::write(&script, format!("#!/bin/sh\necho '{{\"accessToken\": \"{token}\", \"expires_on\": {exp}}}'\n")).unwrap();
    kvero_platform::process::make_executable(&script).unwrap();
    // Linux refuses to run a file a forked child still holds open for writing ("Text file
    // busy"); once it ran, no one does any more.
    for _ in 0..100 {
        match std::process::Command::new(&script).stdout(std::process::Stdio::null()).status() {
            Err(e) if e.to_string().contains("busy") => std::thread::sleep(Duration::from_millis(20)),
            r => {
                assert!(r.unwrap().success());
                break;
            }
        }
    }
    script.display().to_string()
}

/// The timespan query `i` sent, if any (the tree's metadata is read with a GET between them,
/// and a workspace's tables with data with a query of `Usage`, which are not counted).
pub(super) fn timespan(fake: &FakeHttps, i: usize) -> Option<String> {
    let usage = |body: &[u8]| serde_json::from_slice::<serde_json::Value>(body).is_ok_and(|v| v["query"].as_str().is_some_and(|q| q.starts_with("Usage |")));
    let queries: Vec<_> = fake.requests().into_iter().filter(|r| r.method == "POST" && !usage(&r.body)).collect();
    let body: serde_json::Value = serde_json::from_slice(&queries[i].body).unwrap();
    body.get("timespan").and_then(|t| t.as_str()).map(str::to_string)
}

#[test]
fn a_run_reaches_the_grid_with_its_range_and_cost() {
    let fake = FakeHttps::start(|req| recorded(if req.method == "GET" { "meta-la-cut.json" } else { "q-data.json" }));
    let az_dir = tempfile::tempdir().unwrap();
    let az = fake_az(az_dir.path());
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(az), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    let hour = TimeRange::Last(Duration::from_secs(3600));
    assert_eq!(r.tab().time_range(), Some(hour), "the profile's range");

    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | where DurationMs > 100 | summarize count() by Name");
    let res = r.tab().current_result().expect("a result");
    assert_eq!((res.set.rows(), res.set.columns()[0].name.as_str()), (5, "Name"));
    let range = res.range.expect("the result keeps its range");
    assert_eq!(range.chosen, hour);
    assert_eq!(timespan(&fake, 0), range.sent.map(|s| s.iso()), "the range sent is the one the result keeps");
    let status = r.status();
    assert!(status.contains(&range.label()), "{status:?}");
    assert!(range.label().ends_with(" UTC"), "{}", range.label());
    assert!(status.iter().any(|s| s.starts_with("server 14 ms") && s.ends_with("377,208 rows scanned")), "{status:?}");

    // A range picked for the tab goes with the next run: none, for one set in the query.
    r.set_time_range(TimeRange::Query);
    r.run_to_end("AppRequests | where TimeGenerated > ago(2h) | summarize count() by Name");
    assert_eq!(timespan(&fake, 1), None);
    assert!(r.status().contains(&"set in query".to_string()), "{:?}", r.status());
}

/// The tree of a workspace: its one group ("group" at the right), and in it the tables that
/// received data in the last 30 days first, largest first with their megabytes, then every
/// table folded under "All tables". The volumes come from one query of `Usage`, sent when the
/// group's tables are first listed and again after F5.
#[test]
fn a_workspace_lists_its_tables_with_data_first() {
    let fake = FakeHttps::start(|req| match query_of(req) {
        None => recorded("meta-la-cut.json"),
        Some(q) if q.starts_with("Usage |") => recorded("usage-la.json"),
        Some(_) => recorded("q-data.json"),
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let usages = |fake: &FakeHttps| fake.requests().iter().filter(|r| query_of(r).is_some_and(|q| q.starts_with("Usage |"))).count();
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | summarize count() by Name");
    r.pump_until("the groups", |a| a.schema_of("logs").is_some_and(|s| matches!(s.tree.top(), kvero_ui::widgets::tree::Children::Loaded(_))));
    let group = &schema(&r, "logs").tree.roots()[0];
    assert_eq!((group.label.as_str(), group.detail.as_str()), ("kvero-logs", "group"));
    let id = group.id;
    assert_eq!(usages(&fake), 0, "nothing asks for the volumes before the group opens");

    to_tree(&mut r);
    r.select_in_tree("logs", id);
    r.key(NamedKey::ArrowRight, NONE);
    r.pump_until("the group's tables", |a| shown(a, "logs").iter().any(|l| l.contains("All tables")));
    let rows = shown(&r, "logs");
    assert_eq!(
        rows[..8],
        ["kvero-logs", "  Tables with data", "    AppRequests", "    AppDependencies", "    AppTraces", "    AppEvents", "    AppExceptions", "  All tables"],
        "{rows:?}"
    );
    let kvero_ui::widgets::tree::Children::Loaded(heads) = &schema(&r, "logs").tree.node(id).unwrap().children else { panic!() };
    let kvero_ui::widgets::tree::Children::Loaded(with) = &heads[0].children else { panic!() };
    let mb: Vec<&str> = with.iter().map(|n| n.detail.as_str()).collect();
    assert_eq!(mb, ["1.4 MB", "1.4 MB", "0.36 MB", "0.17 MB", "0.03 MB"]);
    assert!(!heads[1].expanded, "every table, folded while some had data");
    assert_eq!(usages(&fake), 1);
    let usage = fake.requests().into_iter().find(|r| query_of(r).is_some_and(|q| q.starts_with("Usage |"))).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&usage.body).unwrap();
    assert!(body.get("timespan").is_none(), "the query sets its own 30 days");

    // F5 reads the metadata again, and the volumes with it once the group is open again.
    r.key(NamedKey::F5, NONE);
    r.pump_until("the volumes again", |_| usages(&fake) == 2);
}

/// The server's errors in place: a syntax error is marked in the editor where the server says
/// it is (its line and column counted in UTF-16, an emoji as two), and Messages says where; a
/// semantic error has no place, but the name it quotes is marked where it stands (`kql_errors`
/// has more), and Messages shows its code and the server's message.
#[test]
fn errors_are_marked_where_the_server_says() {
    let fake = FakeHttps::start(|req| match query_of(req) {
        None => recorded("meta-la-cut.json"),
        Some(q) if q.starts_with("Usage |") => recorded("usage-la.json"),
        Some(q) if q.contains('😀') => recorded_as(400, "err-pos-utf16-la.json"),
        Some(q) if q.contains("NoSuchColumn") => recorded_as(400, "err-semantic-la.json"),
        Some(q) if q.contains("summarize count( by") => recorded_as(400, "err-syntax-la.json"),
        Some(_) => recorded("q-data.json"),
    });
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = logs_rig(&fake, az_dir.path()) else { return };
    let messages = |r: &Rig| -> Vec<String> { r.tab().messages().lines.iter().map(|l| l.text.clone()).collect() };
    r.focus(Focus::Editor);

    // Line 3, position 22: `by` after `count(`.
    r.run_to_end("AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count( by Name");
    let (from, to, _) = r.tab().editor().error().expect("the error is marked in the editor");
    assert_eq!((from.line, from.index, to.line, to.index), (2, 21, 2, 23), "`by`");
    let m = messages(&r);
    assert!(m.iter().any(|l| l.starts_with("Error at line 3, column 22: ") && l.contains("(SYN0002)")), "{m:?}");

    // The server counts the emoji as two: the mark is still on `by`, two bytes after it.
    let q = "print s=\"😀\", t=1 by";
    r.run_to_end(q);
    let (from, to, _) = r.tab().editor().error().expect("the error is marked in the editor");
    assert_eq!((from.line, from.index, to.index), (0, q.find("by").unwrap(), q.find("by").unwrap() + 2));
    let m = messages(&r);
    assert!(m.iter().any(|l| l.starts_with("Error at line 1, column 18: ")), "{m:?}");

    // No place: the name it quotes, the code and the message.
    r.run_to_end("AppRequests\n| where NoSuchColumn > 1");
    let (from, to, _) = r.tab().editor().error().expect("the name is marked in the editor");
    assert_eq!((from.line, from.index, to.line, to.index), (1, 8, 1, 20), "`NoSuchColumn`");
    let m = messages(&r);
    assert!(
        m.iter().any(|l| l.starts_with("Error at line 2, column 9: ")
            && l.contains("Failed to resolve column or scalar expression named 'NoSuchColumn'")
            && l.contains("(SEM0100)")),
        "{m:?}"
    );
}
