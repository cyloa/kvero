//! The Azure Monitor Logs driver through the engine's protocol, against a fake query API that
//! serves the answers A1 recorded (`crates/testkit/fixtures/azure-logs/`) and a fake Azure CLI
//! (PLAN-APPINSIGHTS section 10). No test reaches Azure, the user's `az` or `~/.azure`: the
//! engine's `[azure] cli` is a script in the test's folder, which answers with made-up tokens
//! and writes down how it was asked.
//!
//! What is checked: the request as Azure wants it (headers, body, the absolute time range);
//! every column type in both forms; a table per statement and branch; partial results and both
//! caps; errors with their place (UTF-16) or without; each answer that refuses the token, after
//! which a new one is asked for once, and the one that refuses the account, after which none
//! is; 404 for both targets, 429, 504, 204; gzip; half a million rows under backpressure; a
//! cancel that drops the request; render and statistics; the metadata of both targets and a
//! workspace's tables with data (`Usage`); `getschema` for a check; the MCP client's runs,
//! checked before anything is sent and sent with their range; the connection test; pins and full exports with the result's range;
//! no token or hidden string in errors or the history; the way through SSH.
//!
//! Unix only: the fake `az` is a shell script, as in the Entra ID tests.
#![cfg(unix)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use common::ssh_server::{Login, Server, Spec};
use common::{Harness, Outcome, answers, options};
use kvero_core::assist::check::Purpose;
use kvero_core::assist::refusal;
use kvero_core::assist::shape::DescribeScope;
use kvero_core::config::{Cloud, Connection, SshAuth, SshProfile};
use kvero_core::driver::{AbsoluteRange, ColumnKind, Engine as Kind, MessageLevel, RangeAsk, RunRange, SqlPosition, Stage, TimeRange};
use kvero_core::export::{ExportFile, RowFormat, TsvOptions};
use kvero_core::result::ResultState;
use kvero_core::schema::{Recent, SchemaPart, SchemaPath, SchemaRequest};
use kvero_core::secrets::Secret;
use kvero_engine::{
    Answer as Reply, Command, Delivery, Event, ExportSource, History, HistoryLimits, HistorySource, HostKeyDecision, JobEnd, PinRequest, PromptKind, RunEvent,
    Split, TabId,
};
use kvero_testkit::{Answer, FakeHttps, Recorded};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(60);
const WS: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
const APP: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
const ACCOUNT: &str = "ann@contoso.com";
const TENANT: &str = "72f988bf-86f1-41af-91ab-2d7cd011db47";
const LA: &str = "account get-access-token --resource https://api.loganalytics.io --output json";
const AI: &str = "account get-access-token --resource https://api.applicationinsights.io --output json";

// ---------------------------------------------------------------------------------------------
// The fakes

fn a1(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs").join(name)
}

/// A recorded answer, gzipped and chunked as every one of A1's came.
fn recorded(status: u16, name: &str) -> Answer {
    Answer::file(status, a1(name)).gzip().chunked()
}

/// The query a request sent; `None` for one without (the metadata's GET).
fn query_of(req: &Recorded) -> Option<String> {
    serde_json::from_slice::<Value>(&req.body).ok()?.get("query")?.as_str().map(str::to_string)
}

fn body_of(req: &Recorded) -> Value {
    serde_json::from_slice(&req.body).expect("a JSON body")
}

/// base64url without padding, for the made-up tokens.
fn encode(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()
}

/// A fake Azure CLI: a script in a folder of its own that writes down its arguments and
/// answers with a made-up token for [`ACCOUNT`] in [`TENANT`]. Its tokens differ only in their
/// last part: `sig-1` for its first run, and so on, or `sig-1` always.
struct FakeAz {
    dir: tempfile::TempDir,
    claims: String,
}

impl FakeAz {
    /// Each run a new token, good for `ttl` seconds.
    fn numbered(ttl: u64) -> FakeAz {
        FakeAz::new(ttl, r#"n=$(wc -l < "$runs" | tr -d ' ')"#)
    }

    /// The same token every time, good for an hour.
    fn same() -> FakeAz {
        FakeAz::new(3600, "n=1")
    }

    /// A new token each run up to run `last`, whose token it hands out from then on, as `az`
    /// hands out the one in its cache: good for an hour.
    fn up_to(last: usize) -> FakeAz {
        FakeAz::new(3600, &format!(r#"n=$(wc -l < "$runs" | tr -d ' '); [ "$n" -gt {last} ] && n={last}"#))
    }

    fn new(ttl: u64, number: &str) -> FakeAz {
        let dir = tempfile::tempdir().unwrap();
        let exp = unix_now() + ttl;
        let claims =
            format!("{}.{}", encode(br#"{"alg":"none","typ":"JWT"}"#), encode(format!(r#"{{"upn":"{ACCOUNT}","tid":"{TENANT}","exp":{exp}}}"#).as_bytes()));
        let script = dir.path().join("az");
        let runs = dir.path().join("runs");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = \"--version\" ] && exit 0\nruns='{}'\necho \"$*\" >> \"$runs\"\n\
                 echo \"${{AZURE_CONFIG_DIR:--}} ${{AZURE_CLOUD_NAME:--}}\" >> \"$runs.env\"\n{number}\n\
                 echo '{{\"accessToken\": \"{claims}.sig-'$n'\", \"expires_on\": {exp}, \"tenant\": \"{TENANT}\", \"tokenType\": \"Bearer\"}}'\n",
                runs.display()
            ),
        )
        .unwrap();
        kvero_platform::process::make_executable(&script).unwrap();
        // Linux refuses to run a file another process still has open for writing ("Text file
        // busy"): a child another test forked while the script was written holds it for a
        // moment. Once it ran, no one has it open so any more.
        for _ in 0..100 {
            match std::process::Command::new(&script).arg("--version").status() {
                Err(e) if e.to_string().contains("busy") => std::thread::sleep(Duration::from_millis(20)),
                r => {
                    assert!(r.unwrap().success());
                    break;
                }
            }
        }
        FakeAz { dir, claims }
    }

    /// The `[azure] cli` setting that runs it.
    fn path(&self) -> String {
        self.dir.path().join("az").display().to_string()
    }

    /// Its token of run `n`.
    fn token(&self, n: usize) -> String {
        format!("{}.sig-{n}", self.claims)
    }

    /// How it was run, one line per run.
    fn runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("runs")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The `AZURE_CONFIG_DIR` and `AZURE_CLOUD_NAME` of each run (`-` for one not set).
    fn env(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("runs.env")).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

/// The token number a request went with.
fn sig(req: &Recorded) -> Option<usize> {
    req.header("authorization")?.rsplit_once(".sig-")?.1.parse().ok()
}

#[derive(Clone, Copy)]
enum Target {
    Workspace,
    App,
}

/// The profile "logs" for `target` at the fake server: its endpoint and CA.
fn profile(fake: &FakeHttps, target: Target) -> Connection {
    let mut c = Connection::new(Kind::AzureLogs);
    c.id = "logs".into();
    c.name = "Shop telemetry".into();
    match target {
        Target::Workspace => c.workspace = Some(WS.into()),
        Target::App => c.app_id = Some(APP.into()),
    }
    c.endpoint = Some(fake.url());
    c.tls_ca = Some(fake.ca_file().display().to_string());
    c
}

/// An engine with the profile of `target` at `fake`, getting its tokens from `az`, tab 1 open
/// on it. Dropped in order: the engine, the server, the CLI, the folder.
struct Azure {
    h: Harness,
    fake: FakeHttps,
    az: FakeAz,
    dir: tempfile::TempDir,
}

fn azure(fake: FakeHttps, az: FakeAz, target: Target, tweak: impl FnOnce(&mut Connection)) -> Azure {
    let dir = tempfile::tempdir().unwrap();
    let mut c = profile(&fake, target);
    tweak(&mut c);
    let mut o = options(dir.path(), vec![c], Vec::new());
    o.settings.azure_cli = Some(az.path());
    let mut h = Harness::start(o, answers("unused"));
    h.open(1, "logs");
    Azure { h, fake, az, dir }
}

/// [`azure`] on a workspace whose server answers each query by `answer`.
fn serving(answer: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Azure {
    let fake = FakeHttps::start(move |req| answer(&query_of(req).unwrap_or_default()));
    azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {})
}

/// Runs `kql` in `tab` with the tab's time range `range` and collects the run, every page
/// fetched.
fn run_kql(h: &mut Harness, tab: TabId, kql: &str, range: Option<TimeRange>) -> Outcome {
    run_asking(h, tab, kql, range.map(RangeAsk::Tab))
}

/// Runs `kql` in `tab` with the time range `range` asks for and collects the run, every page
/// fetched.
fn run_asking(h: &mut Harness, tab: TabId, kql: &str, range: Option<RangeAsk>) -> Outcome {
    let run = h.run_id();
    h.send(Command::Run { tab, run, sql: kql.into(), delivery: Delivery::Grid, split: Split::Batches, range, history: true });
    h.collect(tab, true, T)
}

fn run(a: &mut Azure, kql: &str) -> Outcome {
    run_kql(&mut a.h, 1, kql, Some(TimeRange::default()))
}

/// The error a run ended with, as the user reads it.
fn error_of(o: &Outcome) -> String {
    o.summary.error.as_ref().unwrap_or_else(|| panic!("the run did not fail: {:?}", o.messages)).to_string()
}

fn ok(o: &Outcome) {
    assert!(o.summary.error.is_none() && !o.summary.cancelled, "{:?} {:?}", o.summary, o.messages);
}

// ---------------------------------------------------------------------------------------------
// Requests and answers

/// A run is one POST of the block and the run's range, made absolute at its start; with the
/// server-side timeout, render and statistics asked for, gzip, and the token. "Set in query"
/// sends no range. The history keeps the range chosen and the one sent, of the runs it is to
/// keep.
#[test]
fn a_run_is_one_request_as_azure_wants_it() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |c| c.wait = Some(300));
    let hour = TimeRange::Last(Duration::from_secs(3600));
    let before = SystemTime::now();
    let o = run_kql(&mut a.h, 1, "print 1", Some(hour));
    ok(&o);
    let range = o.range.expect("the run says its range");
    let sent = range.sent.expect("a relative range is sent as an absolute one");
    assert_eq!((range.chosen, Some(sent)), (hour, hour.absolute(SystemTime::UNIX_EPOCH + Duration::from_secs(sent.end.0 as u64))));
    assert!(sent.end.0 + 1 >= before.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64, "made absolute at the run's start");

    let reqs = a.fake.requests();
    assert_eq!(reqs.len(), 1, "one request, no probe before it");
    let r = &reqs[0];
    assert_eq!((r.method.as_str(), r.path.clone()), ("POST", format!("/v1/workspaces/{WS}/query")));
    let mut names: Vec<String> = r.headers.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    names.sort();
    assert_eq!(names, ["accept-encoding", "authorization", "content-length", "content-type", "host", "prefer", "user-agent"], "{:?}", r.headers);
    assert_eq!(r.header("prefer"), Some("wait=300,include-render=true,include-statistics=true"));
    assert_eq!(r.header("accept-encoding"), Some("gzip"));
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("authorization"), Some(format!("Bearer {}", a.az.token(1)).as_str()));
    assert_eq!(body_of(r), json!({"query": "print 1", "timespan": sent.iso()}));
    assert_eq!(r.text(), format!(r#"{{"query":"print 1","timespan":"{}"}}"#, sent.iso()), "the body exactly");

    let o = run_kql(&mut a.h, 1, "print 2", Some(TimeRange::Query));
    ok(&o);
    assert_eq!(o.range, Some(RunRange { chosen: TimeRange::Query, sent: None }));
    assert_eq!(body_of(&a.fake.requests()[1]), json!({"query": "print 2"}), "no timespan for a range set in the query");
    assert_eq!(a.az.runs(), [LA], "one token, for Log Analytics, kept for the second run");

    // A run the application makes on the side of the user's (a chart's comparison) is sent
    // the same way, but the history does not keep it.
    let run_id = a.h.run_id();
    let given = Some(RangeAsk::Given(hour));
    a.h.send(Command::Run { tab: 1, run: run_id, sql: "print 3".into(), delivery: Delivery::Grid, split: Split::Batches, range: given, history: false });
    ok(&a.h.collect(1, true, T));
    assert_eq!(a.fake.requests().len(), 3);

    a.h.stop();
    let history = History::open(&a.dir.path().join("state/history.db"), HistoryLimits::default()).unwrap();
    let runs = history.recent(Some("logs"), 10, str::to_string).unwrap();
    let kept: Vec<(String, Option<RunRange>)> = runs.into_iter().map(|(r, sql)| (sql, r.range)).collect();
    assert_eq!(kept, [("print 2".to_string(), Some(RunRange { chosen: TimeRange::Query, sent: None })), ("print 1".to_string(), Some(range))]);
}

/// A block that filters on its own time goes without the tab's range, each block of a Run all
/// for itself; the history keeps the tab's range as chosen and the one the run's queries went
/// with. A range given for the run goes with it whatever the block filters on.
#[test]
fn a_block_that_filters_on_time_goes_without_the_tabs_range() {
    let mut a = serving(|_| recorded(200, "print-la.json"));
    let hour = TimeRange::Last(Duration::from_secs(3600));
    let timespans = |a: &Azure| a.fake.requests().iter().map(|r| body_of(r).get("timespan").and_then(|t| t.as_str()).map(str::to_string)).collect::<Vec<_>>();

    let o = run_kql(&mut a.h, 1, "print timestamp = now() | where timestamp > ago(1h)", Some(hour));
    ok(&o);
    assert_eq!(o.range, Some(RunRange { chosen: hour, sent: None }));
    assert_eq!(timespans(&a), [None]);

    // Run all: the first block filters on time, the second does not, and is told last.
    let o = run_kql(&mut a.h, 1, "print timestamp = now() | where timestamp > ago(1d)\n\nprint 2", Some(hour));
    ok(&o);
    let sent = AbsoluteRange::parse(timespans(&a)[2].as_deref().expect("the second block goes with the range")).unwrap();
    assert_eq!(timespans(&a)[1], None);
    assert_eq!(o.range, Some(RunRange { chosen: hour, sent: Some(sent) }));

    // A range given for the run: sent, though the block filters on time.
    let o = run_asking(&mut a.h, 1, "print TimeGenerated = now() | where TimeGenerated > ago(2h)", Some(RangeAsk::Given(hour)));
    ok(&o);
    let given = o.range.and_then(|r| r.sent).expect("sent with the range given");
    assert_eq!(timespans(&a)[3], Some(given.iso()));

    a.h.stop();
    let history = History::open(&a.dir.path().join("state/history.db"), HistoryLimits::default()).unwrap();
    let kept: Vec<Option<RunRange>> = history.recent(Some("logs"), 10, str::to_string).unwrap().into_iter().map(|(r, _)| r.range).collect();
    assert_eq!(
        kept,
        [Some(RunRange { chosen: hour, sent: Some(given) }), Some(RunRange { chosen: hour, sent: Some(sent) }), Some(RunRange { chosen: hour, sent: None })]
    );
}

/// Every type A1 printed comes through with its kind, from both targets; the form of old
/// samples (numbers and bools as strings) reads the same.
#[test]
fn every_column_type_in_both_forms() {
    let want = [
        ("b", ColumnKind::Bool, "true"),
        ("i", ColumnKind::Integer, "1"),
        ("l", ColumnKind::Integer, "2"),
        ("r", ColumnKind::Float, "NaN"),
        ("r2", ColumnKind::Float, "Infinity"),
        ("r3", ColumnKind::Float, "1.5e300"),
        ("d", ColumnKind::Decimal, "1.5"),
        ("t2", ColumnKind::TimestampTz, "2026-01-02T03:04:05.12Z"),
        ("s2", ColumnKind::Interval, "1.02:00:03.0040005"),
        ("j", ColumnKind::Json, r#"{"a":[1]}"#),
        ("n", ColumnKind::Integer, "NULL"),
        ("str", ColumnKind::Text, "a\"b"),
    ];
    for (target, file) in [(Target::Workspace, "print-la.json"), (Target::App, "print-ai.json")] {
        let fake = FakeHttps::start(move |_| recorded(200, file));
        let mut a = azure(fake, FakeAz::numbered(3600), target, |_| {});
        let o = run(&mut a, "print b=true");
        ok(&o);
        let cols = o.sets[0].columns();
        assert_eq!(cols.len(), 17);
        for (name, kind, text) in want {
            let c = cols.iter().position(|c| c.name == name).unwrap();
            assert_eq!((cols[c].kind, o.text(0, 0, c).as_str()), (kind, text), "{file} {name}");
        }
        let path = a.fake.requests()[0].path.clone();
        assert!(path.ends_with(if file == "print-ai.json" { "/v1/apps/aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa/query" } else { "/query" }), "{path}");
    }
    let old = json!({"tables": [{"name": "PrimaryResult", "columns": [{"name": "b", "type": "bool"}, {"name": "n", "type": "long"}, {"name": "r", "type": "real"}],
        "rows": [["True", "255", "-Infinity"], [false, 3, 0.5]]}]});
    let mut a = serving(move |_| Answer::json(200, old.to_string()));
    let o = run(&mut a, "T");
    assert_eq!(o.rows(0), [["true", "255", "-Infinity"], ["false", "3", "0.5"]]);
}

/// Each table of an answer is a result set of its own: a batch's statements, a fork's branches.
#[test]
fn a_set_per_statement_and_branch() {
    let mut a = serving(|q| recorded(200, if q.contains("fork") { "fork-la.json" } else { "batch-la.json" }));
    let o = run(&mut a, "print a=1;\nprint b=\"two\", c=2");
    assert_eq!((o.sets.len(), o.rows(0), o.rows(1)), (2, vec![vec!["1".to_string()]], vec![vec!["two".to_string(), "2".to_string()]]));
    let o = run(&mut a, "range x from 1 to 5 step 1 | fork (where x > 3) (summarize n=count())");
    assert_eq!((o.sets.len(), o.sets[0].rows(), o.sets[1].rows()), (2, 2, 1));
    assert_eq!(a.fake.requests().len(), 2, "a block is one request, whatever it holds");
}

/// A partial result keeps its rows and ends with a warning: for the result cap, that Azure cut
/// it at its rows or its bytes, and how to ask for less.
#[test]
fn partial_results_keep_their_rows_and_warn() {
    let mut a = serving(|q| recorded(200, if q.contains("bytes") { "cap-bytes-la.json" } else { "cap-rows-la.json" }));
    for (kql, limit) in [("range x from 1 to 600000 step 1", "500,000 rows"), ("bytes", "64 MB of data")] {
        let o = run(&mut a, kql);
        ok(&o);
        assert!(o.sets[0].rows() > 0, "{kql}: the rows that came stay");
        let last = o.messages.last().expect("a warning");
        assert_eq!(last.level, MessageLevel::Warning);
        assert!(last.text.contains(&format!("Azure cut the result at its limit of {limit}")) && last.text.contains("summarize"), "{}", last.text);
    }
}

/// A syntax error marks its place, counted in UTF-16 by Azure and found in the run's text,
/// also in a later block; a semantic one has its code and no place.
#[test]
fn errors_mark_their_place() {
    let mut a = serving(|q| match q {
        _ if q.contains("😀") => recorded(400, "err-pos-utf16-la.json"),
        _ if q.contains("NoSuchColumn") => recorded(400, "err-semantic-la.json"),
        _ if q.contains("summarize") => recorded(400, "err-syntax-la.json"),
        _ => recorded(200, "print-la.json"),
    });
    let q = "print s=\"😀\", t=1 by";
    let o = run(&mut a, q);
    let e = o.summary.error.clone().unwrap();
    assert_eq!(e.position, Some(SqlPosition::Offset(q.find("by").unwrap())), "{e:?}");
    assert_eq!(e.stage, Stage::Query);
    // The same block after another: the place is in the run's whole text.
    let text = format!("AppRequests | take 1\n\n{q}");
    let run_id = a.h.run_id();
    a.h.send(Command::Run { tab: 1, run: run_id, sql: text.clone(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
    let o = a.h.collect(1, true, T);
    assert_eq!(o.summary.error.unwrap().position, Some(SqlPosition::Offset(text.rfind("by").unwrap())));
    let q = "AppRequests\n| where TimeGenerated > ago(1h)\n|   summarize count( by Name";
    let o = run(&mut a, q);
    let e = o.summary.error.clone().unwrap();
    assert_eq!(e.position, Some(SqlPosition::Offset(q.find("by Name").unwrap())));
    assert!(e.to_string().contains("Syntax error"), "{e}");
    let o = run(&mut a, "AppRequests\n| where NoSuchColumn > 1");
    let e = o.summary.error.unwrap();
    assert_eq!((e.position, e.server_code().as_deref()), (None, Some("SEM0100")));
}

/// The answers that refuse the token itself: the token goes, `az` is asked once more for the
/// same resource, and the request goes again with the new one. A1's 401 without a token and
/// 403 for a bad one and an expired one, and the codes Microsoft's page names.
#[test]
fn a_refused_token_is_replaced_once() {
    let synthetic = |code: &str| json!({"error": {"code": code, "message": "The access token is invalid."}}).to_string();
    let cases: Vec<(Target, Answer)> = vec![
        (Target::Workspace, recorded(401, "err-401-la.json")),
        (Target::Workspace, recorded(403, "err-403-la.json")),
        (Target::Workspace, recorded(403, "err-403-expired-la.json")),
        (Target::App, recorded(403, "err-403-expired-la.json")),
        (Target::Workspace, Answer::json(403, synthetic("AuthenticationFailed"))),
        (Target::Workspace, Answer::json(403, synthetic("InvalidAuthenticationToken"))),
        (Target::Workspace, Answer::json(403, synthetic("InvalidAuthenticationTokenAudience"))),
    ];
    for (i, (target, refusal)) in cases.into_iter().enumerate() {
        let fake = FakeHttps::start(move |req| if sig(req) == Some(1) { refusal.clone() } else { recorded(200, "print-la.json") });
        let mut a = azure(fake, FakeAz::numbered(3600), target, |_| {});
        let o = run(&mut a, "print 1");
        ok(&o);
        assert_eq!(o.sets[0].rows(), 1, "case {i}");
        let sigs: Vec<Option<usize>> = a.fake.requests().iter().map(sig).collect();
        assert_eq!(sigs, [Some(1), Some(2)], "case {i}");
        let resource = if matches!(target, Target::App) { AI } else { LA };
        assert_eq!(a.az.runs(), [resource, resource], "case {i}");
        // The new token is kept for the next run.
        ok(&run(&mut a, "print 1"));
        assert_eq!(a.fake.requests().last().and_then(sig), Some(2), "case {i}");
    }
}

/// A token refused again ends the run, with the account to sign in again as. A token `az`
/// hands out again after it was refused is never sent a second time. No message holds the token.
#[test]
fn a_token_refused_again_ends_the_run() {
    for (az, requests) in [(FakeAz::numbered(3600), 2), (FakeAz::same(), 1)] {
        let fake = FakeHttps::start(|_| recorded(403, "err-403-la.json"));
        let mut a = azure(fake, az, Target::Workspace, |_| {});
        let o = run(&mut a, "print 1");
        let e = error_of(&o);
        assert!(e.contains("did not accept the sign-in token for ann@contoso.com") && e.contains("az login"), "{e}");
        assert_eq!(a.fake.requests().len(), requests, "{e}");
        assert_eq!(a.az.runs().len(), 2);
        assert!(!e.contains("sig-") && !e.contains(&a.az.claims), "no token in the message: {e}");
    }
}

/// The new token refused in its turn is not kept: the next run does not send it again. While
/// `az` hands it out, no request goes, and the run says to sign in again.
#[test]
fn a_new_token_refused_too_is_not_sent_again() {
    let fake = FakeHttps::start(|_| recorded(403, "err-403-la.json"));
    let mut a = azure(fake, FakeAz::up_to(2), Target::Workspace, |_| {});
    let e = error_of(&run(&mut a, "print 1"));
    assert!(e.contains("az login"), "{e}");
    assert_eq!(a.fake.requests().iter().map(sig).collect::<Vec<_>>(), [Some(1), Some(2)]);
    for _ in 0..2 {
        let e = error_of(&run(&mut a, "print 1"));
        assert!(e.contains("hands out the token that was refused before") && e.contains("az login"), "{e}");
        assert!(!e.contains("sig-") && !e.contains(&a.az.claims), "no token in the message: {e}");
    }
    assert_eq!(a.fake.requests().len(), 2, "the refused token 2 is not sent again");
    assert_eq!(a.az.runs().len(), 4);
}

/// A 403 for the account's rights is not about the token: no new one, and the message names
/// the role, the account, the target and the hour a new role can take.
#[test]
fn a_missing_role_asks_no_new_token() {
    let denied = json!({"error": {"code": "InsufficientAccessError", "message": "The provided credentials have insufficient access to perform the requested operation"}});
    let mut a = serving(move |_| Answer::json(403, denied.to_string()));
    let e = error_of(&run(&mut a, "print 1"));
    assert!(e.contains("ann@contoso.com may not read Log Analytics bbbbbbbb") && e.contains("Log Analytics Reader") && e.contains("an hour"), "{e}");
    assert_eq!((a.fake.requests().len(), a.az.runs().len()), (1, 1));
}

/// 404 names the profile's field for each target; 429 when to try again; 504 the wait and how
/// to raise it; 204 is a result without rows.
#[test]
fn not_found_throttled_too_slow_and_empty() {
    let fake = FakeHttps::start(|_| recorded(404, "err-404-ai.json"));
    let mut a = azure(fake, FakeAz::numbered(3600), Target::App, |_| {});
    let e = error_of(&run(&mut a, "print 1"));
    assert!(e.contains("no App Insights resource with the app_id aaaaaaaa") && e.contains("API Access"), "{e}");

    let mut a = serving(|q| match q {
        "missing" => recorded(404, "err-404-la.json"),
        "busy" => Answer::json(429, r#"{"error":{"code":"ThrottledError","message":"Too many requests"}}"#).header("Retry-After", "17"),
        "slow" => recorded(504, "err-504-la.json"),
        _ => Answer::new(204),
    });
    let e = error_of(&run(&mut a, "missing"));
    assert!(e.contains("no Log Analytics workspace bbbbbbbb") && e.contains("the Workspace ID"), "{e}");
    let e = error_of(&run(&mut a, "busy"));
    assert!(e.contains("try again in 17 s"), "{e}");
    let e = error_of(&run(&mut a, "slow"));
    assert!(e.contains("(180 s)") && e.contains("up to 600 s"), "{e}");
    let o = run(&mut a, "nothing");
    ok(&o);
    assert!(o.sets.is_empty());
    assert!(o.messages.iter().any(|m| m.level == MessageLevel::Info && m.text.contains("no data")), "{:?}", o.messages);
}

/// Render and statistics come with the run: the render on its first set (the app opens it as
/// that chart), the statistics for every set of the statement.
#[test]
fn render_and_statistics_come_with_the_result() {
    let mut a = serving(|q| recorded(200, if q.contains("render") { "render-la.json" } else { "fork-la.json" }));
    let o = run(&mut a, "range t from ago(1d) to now() step 6h | render timechart");
    let render = o.sets[0].render().expect("the render");
    assert_eq!(
        (render.visualization.as_str(), render.series.as_slice(), render.kind.clone()),
        ("timechart", &["s".to_string()][..], Some(Ok(kvero_core::result::chart::Stacking::Stacked)))
    );
    assert_eq!(o.stats.len(), 1);
    assert_eq!(o.stats[0].0, 0..1);
    assert!(o.stats[0].1.server.is_some(), "{:?}", o.stats[0].1);
    let o = run(&mut a, "fork");
    assert!(o.sets.iter().all(|s| s.render().is_none()));
    assert_eq!((o.stats.len(), o.stats[0].0.clone()), (1, 0..2), "one statement, two sets");
}

/// An answer is read as it arrives up to the memory budget when that is less than the 64 MB
/// Azure sends at most: its buffer counts against the budget, so a larger one is not read on,
/// and the message says which limit it passed and how to ask for less.
#[test]
fn the_memory_budget_caps_the_answer_as_it_arrives() {
    let fake = FakeHttps::start(|_| Answer::json(200, vec![b' '; 17 << 20]).chunked());
    let az = FakeAz::numbered(3600);
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), vec![profile(&fake, Target::Workspace)], Vec::new());
    o.settings.azure_cli = Some(az.path());
    o.settings.memory_budget_mb = 16;
    let mut h = Harness::start(o, answers("unused"));
    h.open(1, "logs");
    let e = error_of(&run_kql(&mut h, 1, "print 1", None));
    assert!(
        e.contains("The answer is larger than 16 MB as it arrived, more than the result's memory budget (memory_budget_mb) leaves room for")
            && e.contains("summarize"),
        "{e}"
    );
}

/// The memory budget of a tab that is open follows the settings, up and down, from its next run;
/// so does that of the connection's metadata, read on the schema session.
#[test]
fn an_open_tab_takes_a_changed_memory_budget() {
    let padded = |name: &str| [vec![b' '; 17 << 20], std::fs::read(a1(name)).unwrap()].concat();
    let (result, metadata) = (padded("print-la.json"), padded("meta-la-cut.json"));
    let fake = FakeHttps::start(move |req| Answer::json(200, if query_of(req).is_some() { result.clone() } else { metadata.clone() }).chunked());
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    let conn = profile(&a.fake, Target::Workspace);
    let budget = |a: &Azure, mb: u64| {
        let settings = kvero_core::config::Settings { azure_cli: Some(a.az.path()), memory_budget_mb: mb, ..Default::default() };
        a.h.send(Command::SetConfig { connections: vec![conn.clone()], ssh: vec![], scripts: vec![], settings, script_scopes: vec![] });
    };
    let tables = |a: &mut Azure| {
        a.h.send(Command::LoadSchema { connection: "logs".into(), request: SchemaRequest::Schemas { database: None } });
        let Event::Schema { result, .. } = a.h.wait_for(T, |e| matches!(e, Event::Schema { .. })) else { unreachable!() };
        result.map(drop).map_err(|e| e.to_string())
    };
    // The first opens both sessions.
    for (mb, reads) in [(16, false), (64, true), (16, false)] {
        budget(&a, mb);
        let o = run(&mut a, "print 1");
        assert_eq!(o.summary.error.is_none(), reads, "at {mb} MB: {:?}", o.summary.error);
        assert!(reads || error_of(&o).contains("larger than 16 MB"), "{}", error_of(&o));
        assert_eq!(tables(&mut a).is_ok(), reads, "the metadata at {mb} MB");
    }
    assert!(!a.h.seen.iter().any(|e| matches!(e, Event::Tab { event: kvero_engine::TabEvent::SessionReplaced, .. })), "the tab kept its session");
}

/// An endpoint that names a host other than the query API's or this computer's gets no token:
/// the profile's check refuses it, and a connection that reached the engine all the same fails
/// before `az` runs.
#[test]
fn an_endpoint_elsewhere_gets_no_token() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |c| c.endpoint = Some("https://collector.example.net:8443/v1".into()));
    let e = error_of(&run(&mut a, "print 1"));
    assert!(e.contains("the Azure CLI's token for Azure Monitor in Global Azure would be sent to collector.example.net"), "{e}");
    assert!(a.az.runs().is_empty(), "{:?}", a.az.runs());
    assert!(a.fake.requests().is_empty());
}

/// A profile in Azure in China asks `az` for that cloud's token of its target, in the engine's
/// folder for that cloud, and sends it with its requests (here to the fake server, as its
/// endpoint); global Azure's API as the endpoint of such a profile gets no token, as the token
/// is China's.
#[test]
fn azure_in_china_asks_for_its_own_token() {
    for (target, resource, path) in [
        (Target::Workspace, "https://api.loganalytics.azure.cn", format!("/v1/workspaces/{WS}/query")),
        (Target::App, "https://api.applicationinsights.azure.cn", format!("/v1/apps/{APP}/query")),
    ] {
        let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
        let mut a = azure(fake, FakeAz::numbered(3600), target, |c| c.cloud = Cloud::China);
        ok(&run(&mut a, "print 1"));
        assert_eq!(a.az.runs(), [format!("account get-access-token --resource {resource} --output json")]);
        let folder = a.dir.path().join("state").join("azure-cli").join("AzureChinaCloud");
        assert_eq!(a.az.env(), [format!("{} AzureChinaCloud", folder.display())], "the test's own state folder");
        let reqs = a.fake.requests();
        assert_eq!((reqs.len(), reqs[0].path.as_str(), sig(&reqs[0])), (1, path.as_str(), Some(1)));
    }
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |c| {
        c.cloud = Cloud::China;
        c.endpoint = Some("https://api.loganalytics.io".into());
    });
    let e = error_of(&run(&mut a, "print 1"));
    assert!(e.contains("the Azure CLI's token for Azure Monitor in Azure in China (21Vianet) would be sent to api.loganalytics.io"), "{e}");
    assert!(a.az.runs().is_empty(), "{:?}", a.az.runs());
}

// ---------------------------------------------------------------------------------------------
// Rows and cancels

/// An answer of `rows` rows and seven columns, every type the grid shows.
fn big_answer(rows: usize) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut s = String::from(
        r#"{"tables":[{"name":"PrimaryResult","columns":[{"name":"t","type":"datetime"},{"name":"name","type":"string"},{"name":"n","type":"long"},{"name":"r","type":"real"},{"name":"ok","type":"bool"},{"name":"id","type":"guid"},{"name":"d","type":"dynamic"}],"rows":["#,
    );
    for i in 0..rows {
        if i > 0 {
            s.push(',');
        }
        write!(
            s,
            r#"["2026-12-03T09:{:02}:{:02}.1234567Z","n{i}",{i},{}.5,{},"db266d74-f5d6-4003-b7f4-{i:012}",{{"k":{}}}]"#,
            i / 60 % 60,
            i % 60,
            i % 1000,
            i % 2 == 0,
            i % 7
        )
        .unwrap();
    }
    s.push_str("]}]}");
    s.into_bytes()
}

/// Half a million rows by seven columns: the sink pauses at each page and the core thread
/// stays free (another tab runs meanwhile); every row arrives, the last one as sent.
#[test]
fn half_a_million_rows_under_backpressure() {
    let body = Arc::new(big_answer(500_000));
    let fake = {
        let body = body.clone();
        FakeHttps::start(move |req| {
            if query_of(req).as_deref() == Some("print 1") { recorded(200, "print-la.json") } else { Answer::json(200, body.to_vec()).gzip().chunked() }
        })
    };
    let dir = tempfile::tempdir().unwrap();
    let az = FakeAz::numbered(3600);
    let mut o = options(dir.path(), vec![profile(&fake, Target::Workspace)], Vec::new());
    o.settings.azure_cli = Some(az.path());
    o.settings.row_page = 100_000;
    let mut h = Harness::start(o, answers("unused"));
    h.open(1, "logs");
    h.open(2, "logs");
    let t0 = Instant::now();
    let run_id = h.run_id();
    h.send(Command::Run { tab: 1, run: run_id, sql: "big".into(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
    h.wait_for(T, |e| common::paused(e, 1));
    let first_page = t0.elapsed();
    // Paused, with most of the answer still to parse: the core thread answers another tab.
    let other = run_kql(&mut h, 2, "print 1", None);
    ok(&other);
    // The pause waited for went by: the first page's fetch is sent here, the rest by collect.
    h.send(Command::FetchMore { tab: 1 });
    let o = h.collect(1, true, T);
    ok(&o);
    let all = t0.elapsed();
    assert_eq!(o.sets[0].rows(), 500_000);
    assert!(o.states.iter().filter(|s| **s == ResultState::Paused).count() >= 3, "{:?}", o.states);
    assert_eq!(
        o.rows(0)[499_999],
        ["2026-12-03T09:53:19.1234567Z", "n499999", "499999", "999.5", "false", "db266d74-f5d6-4003-b7f4-000000499999", r#"{"k":3}"#]
    );
    eprintln!("500,000 rows × 7 ({} MB of JSON): first page after {first_page:?}, all after {all:?}", body.len() / 1_000_000);
}

/// A cancel drops the request under way, which closes its connection; a cancel while the
/// result is paused drops the rest of the answer. The next run works.
#[test]
fn a_cancel_drops_the_request() {
    let big = Arc::new(big_answer(50_000));
    let fake = FakeHttps::start(move |req| match query_of(req).as_deref() {
        Some("slow") => recorded(200, "print-la.json").stall(),
        Some("big") => Answer::json(200, big.to_vec()).gzip(),
        _ => recorded(200, "print-la.json"),
    });
    let dir = tempfile::tempdir().unwrap();
    let az = FakeAz::numbered(3600);
    let mut o = options(dir.path(), vec![profile(&fake, Target::Workspace)], Vec::new());
    o.settings.azure_cli = Some(az.path());
    o.settings.row_page = 1000;
    let mut h = Harness::start(o, answers("unused"));
    h.open(1, "logs");
    let run_id = h.run_id();
    h.send(Command::Run { tab: 1, run: run_id, sql: "slow".into(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
    assert!(fake.wait_for(|f| f.requests().len() == 1), "the request is sent");
    let ended = fake.ended();
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled, "{:?}", o.summary);
    assert!(fake.wait_for(|f| f.ended() > ended), "the connection of the dropped request is closed");

    let run_id = h.run_id();
    h.send(Command::Run { tab: 1, run: run_id, sql: "big".into(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
    h.wait_for(T, |e| common::paused(e, 1));
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled && o.sets[0].rows() < 50_000, "{:?}", o.summary);
    let o = run_kql(&mut h, 1, "print 1", None);
    ok(&o);
}

// ---------------------------------------------------------------------------------------------
// Schema, check, connection test

fn schema(h: &mut Harness, request: SchemaRequest) -> SchemaPart {
    common::schema(h, "logs", request)
}

/// The tree of both targets from their metadata: one group named after the resource (A1's
/// table groups sort nothing), its tables sorted, the columns of one; F5 reads it again.
#[test]
fn the_metadata_of_both_targets() {
    for (target, file, group, table, column) in [
        (Target::Workspace, "meta-la-cut.json", "kvero-logs", "AppRequests", "TimeGenerated"),
        (Target::App, "meta-ai.json", "kvero-ai", "requests", "timestamp"),
    ] {
        // A query here is the workspace's `Usage`, which fails: the tree lists its tables still.
        let fake = FakeHttps::start(move |req| if req.method == "GET" { recorded(200, file) } else { Answer::new(500) });
        let mut a = azure(fake, FakeAz::numbered(3600), target, |_| {});
        assert_eq!(schema(&mut a.h, SchemaRequest::Schemas { database: None }), SchemaPart::Schemas(vec![group.to_string()]));
        let path = SchemaPath { database: None, schema: Some(group.to_string()) };
        let SchemaPart::Tables(tables) = schema(&mut a.h, SchemaRequest::Tables { path: path.clone() }) else { panic!() };
        let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&table) && names.is_sorted_by_key(|n| n.to_lowercase()), "{names:?}");
        let SchemaPart::Columns(cols) = schema(&mut a.h, SchemaRequest::Columns { path, table: table.to_string() }) else { panic!() };
        let c = cols.iter().find(|c| c.name == column).unwrap_or_else(|| panic!("{column} in {cols:?}"));
        assert_eq!(c.kind, ColumnKind::TimestampTz);
        let gets = |a: &Azure| a.fake.requests().iter().filter(|r| r.method == "GET").count();
        assert_eq!(gets(&a), 1, "read once for the tree");
        assert!(a.fake.requests()[0].path.ends_with("/metadata"));
        schema(&mut a.h, SchemaRequest::Schemas { database: None });
        assert_eq!(gets(&a), 2, "the top of the tree again reads it again");
    }
}

/// While the metadata cannot be read (Azure throttles: 429), the tree's and completion's asks
/// for columns do not each fetch it again: the failure stands for 30 s, or as long as the
/// answer's `Retry-After` says when that is longer, so 50 of them queued at once cost one
/// request, and say when it is asked for again. F5 asks again at once.
#[test]
fn a_failed_metadata_read_is_not_repeated_for_every_ask() {
    let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = fetches.clone();
    let fake = FakeHttps::start(move |_| {
        let wait = if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { "5" } else { "90" };
        Answer::json(429, r#"{"error":{"code":"ThrottledError","message":"Too many requests"}}"#).header("Retry-After", wait)
    });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    let path = SchemaPath { database: None, schema: Some("kvero-logs".to_string()) };
    let columns = |i: usize| SchemaRequest::Columns { path: path.clone(), table: format!("Table{i}") };
    let error = |a: &mut Azure, request: &SchemaRequest| {
        let e = a.h.wait_for(T, |e| matches!(e, Event::Schema { request: r, .. } if r == request));
        let Event::Schema { result, .. } = e else { unreachable!() };
        result.expect_err("throttled").to_string()
    };
    // Again in how many seconds, as a held answer says.
    let again = |e: &str| -> u64 { e.split("asked for again in ").nth(1).and_then(|r| r.split(' ').next()?.parse().ok()).unwrap_or_else(|| panic!("{e}")) };
    for i in 0..50 {
        a.h.send(Command::LoadSchema { connection: "logs".into(), request: columns(i) });
    }
    let first = error(&mut a, &columns(0));
    assert!(first.contains("try again in 5 s") && !first.contains("asked for again"), "{first}");
    for i in 1..50 {
        let e = error(&mut a, &columns(i));
        assert!(e.contains("try again in 5 s") && (20..=30).contains(&again(&e)), "30 s, more than Retry-After: {e}");
    }
    let gets = |a: &Azure| a.fake.requests().iter().filter(|r| r.method == "GET").count();
    assert_eq!(gets(&a), 1, "one fetch for all 50");
    let request = SchemaRequest::Schemas { database: None };
    a.h.send(Command::LoadSchema { connection: "logs".into(), request: request.clone() });
    a.h.wait_for(T, |e| matches!(e, Event::Schema { request: r, .. } if *r == request));
    assert_eq!(gets(&a), 2, "F5 reads it again at once");
    a.h.send(Command::LoadSchema { connection: "logs".into(), request: columns(0) });
    let e = error(&mut a, &columns(0));
    assert!(again(&e) > 60, "Retry-After, longer than 30 s: {e}");
    assert_eq!(gets(&a), 2);
}

/// A workspace's tables come with what each received in the last 30 days: the volume `Usage`
/// counts (summed over its billable and free rows), nothing for a table it does not list. The
/// query goes once with the metadata, again after F5, and never for `describe`.
#[test]
fn a_workspace_says_which_tables_have_data() {
    const USAGE: &str = "Usage | where TimeGenerated > ago(30d) | summarize mb=sum(Quantity), seen=max(TimeGenerated) by DataType, IsBillable";
    let fake = FakeHttps::start(|req| match query_of(req).as_deref() {
        None => recorded(200, "meta-la-cut.json"),
        Some(USAGE) => recorded(200, "usage-la.json"),
        Some(_) => Answer::new(500),
    });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    let path = SchemaPath { database: None, schema: Some("kvero-logs".into()) };
    let tables = |a: &mut Azure| {
        let SchemaPart::Tables(t) = schema(&mut a.h, SchemaRequest::Tables { path: path.clone() }) else { panic!() };
        t
    };
    let usages = |a: &Azure| a.fake.requests().iter().filter(|r| query_of(r).as_deref() == Some(USAGE)).count();
    schema(&mut a.h, SchemaRequest::Schemas { database: None });
    let t = tables(&mut a);
    let recent = |name: &str| t.iter().find(|x| x.name == name).unwrap_or_else(|| panic!("{name}")).recent;
    assert_eq!(recent("AppRequests"), Recent::Bytes(1_436_945));
    assert_eq!(recent("AppTraces"), Recent::Bytes(359_679));
    let with_data = t.iter().filter(|x| matches!(x.recent, Recent::Bytes(_))).count();
    assert_eq!(with_data, 5, "the five App* tables of A1");
    assert!(t.iter().filter(|x| !matches!(x.recent, Recent::Bytes(_))).all(|x| x.recent == Recent::Nothing));
    assert_eq!(usages(&a), 1);
    let usage = a.fake.requests().into_iter().find(|r| query_of(r).as_deref() == Some(USAGE)).unwrap();
    assert!(body_of(&usage).get("timespan").is_none(), "the query sets its own 30 days");
    // Kept with the metadata: another look sends nothing.
    tables(&mut a);
    assert_eq!(usages(&a), 1);
    // `describe` lists the tables without it.
    a.h.send(Command::Describe { job: 4, connection: "logs".into(), scope: DescribeScope::new(&Connection::new(Kind::AzureLogs), Some("AppRequests"), 0) });
    let Event::Described { result, .. } = a.h.wait_for(T, |e| matches!(e, Event::Described { job: 4, .. })) else { unreachable!() };
    let d = result.unwrap();
    let t = d.tables.iter().find(|t| t.info.name == "AppRequests").unwrap();
    assert_eq!(t.info.recent, Recent::Unknown);
    assert!(t.columns.as_ref().unwrap().iter().any(|c| c.name == "TimeGenerated" && c.type_name == "datetime"));
    // F5: the top of the tree again, and the tables with it.
    schema(&mut a.h, SchemaRequest::Schemas { database: None });
    tables(&mut a);
    assert_eq!(usages(&a), 2);
}

/// An App Insights resource has no `Usage` table: its tree is the metadata alone, every table
/// without a volume. A workspace whose `Usage` fails lists its tables all the same, marked
/// unread.
#[test]
fn no_usage_for_app_insights_and_none_when_it_fails() {
    let fake = FakeHttps::start(|req| if req.method == "GET" { recorded(200, "meta-ai.json") } else { recorded(200, "usage-la.json") });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::App, |_| {});
    let path = SchemaPath { database: None, schema: Some("kvero-ai".into()) };
    let SchemaPart::Tables(t) = schema(&mut a.h, SchemaRequest::Tables { path }) else { panic!() };
    assert_eq!(t.len(), 12);
    assert!(t.iter().all(|x| x.recent == Recent::Unknown));
    assert!(a.fake.requests().iter().all(|r| r.method == "GET"), "no query at all");

    let fake = FakeHttps::start(|req| if req.method == "GET" { recorded(200, "meta-la-cut.json") } else { recorded(400, "err-semantic-la.json") });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    let path = SchemaPath { database: None, schema: Some("kvero-logs".into()) };
    let SchemaPart::Tables(t) = schema(&mut a.h, SchemaRequest::Tables { path }) else { panic!() };
    assert_eq!(t.len(), 35);
    assert!(t.iter().all(|x| x.recent == Recent::Unread), "{t:?}");
}

/// A check asks for the block's `getschema`: its columns come back without running it.
#[test]
fn a_check_asks_for_getschema() {
    let mut a = serving(|_| recorded(200, "q-schema.json"));
    a.h.send(Command::Check { job: 7, connection: "logs".into(), sql: "AppRequests | summarize count() by Name".into() });
    let e = a.h.wait_for(T, |e| matches!(e, Event::Checked { job: 7, .. }));
    let Event::Checked { result, .. } = e else { unreachable!() };
    let cols = result.unwrap();
    assert_eq!(cols.iter().map(|c| (c.name.as_str(), c.kind)).collect::<Vec<_>>(), [("Name", ColumnKind::Text), ("count_", ColumnKind::Integer)]);
    assert_eq!(query_of(&a.fake.requests()[0]).as_deref(), Some("AppRequests | summarize count() by Name\n| getschema"));
    // Over the last minute: the columns do not depend on the rows, and where a saved function
    // makes them (PLAN-APPINSIGHTS section 9) the server reads no more than that.
    let body: serde_json::Value = serde_json::from_slice(&a.fake.requests()[0].body).unwrap();
    let span = AbsoluteRange::parse(body["timespan"].as_str().expect("a check is sent with a range")).unwrap();
    assert_eq!(span.end.0 - span.start.0, 60, "{span:?}");
}

/// A check takes only an answer of getschema's one table. A text could hide a query in front
/// of the checked one that core's check does not see as one: the server would answer its rows
/// as a table of their own, first. An answer of two tables, or of a first table of other
/// columns, fails the check, and none of its values is in the error.
#[test]
fn a_check_takes_getschemas_table_only() {
    let hidden = json!({"name": "PrimaryResult", "columns": [{"name": "ColumnName", "type": "string"}, {"name": "ColumnType", "type": "string"}],
        "rows": [["https://shop.example/orders/4711", "customer-ann"]]});
    let schema: Value = serde_json::from_slice(&std::fs::read(a1("q-schema.json")).unwrap()).unwrap();
    let two = json!({"tables": [hidden.clone(), schema["tables"][0].clone()]});
    let other = json!({"tables": [hidden]});
    let mut a = serving(move |q| Answer::json(200, if q.contains("AppRequests") { two.to_string() } else { other.to_string() }));
    for (job, sql) in [(1, "AppRequests | take 1"), (2, "AppTraces | take 1")] {
        a.h.send(Command::Check { job, connection: "logs".into(), sql: sql.into() });
        let e = a.h.wait_for(T, |e| matches!(e, Event::Checked { job: j, .. } if *j == job));
        let Event::Checked { result, .. } = e else { unreachable!() };
        let e = result.expect_err("not getschema's answer").to_string();
        assert!(e.contains("the answer of Azure Monitor to getschema was not in its form"), "{sql}: {e}");
        assert!(!e.contains("shop.example") && !e.contains("customer-ann"), "{e}");
    }
    assert_eq!(a.fake.requests().len(), 2, "both checks were sent");
}

// ---------------------------------------------------------------------------------------------
// The MCP client's KQL

/// An MCP run in tab 7 (open on "logs" for the client): what the run ended with, and the
/// engine's refusal, if it refused.
fn mcp_run(a: &mut Azure, kql: &str, purpose: Purpose, range: Option<TimeRange>) -> (Outcome, Option<&'static str>) {
    let run = a.h.run_id();
    a.h.send(Command::McpRun { tab: 7, run, sql: kql.into(), purpose, source: HistorySource::McpApproved, range: range.map(RangeAsk::Tab) });
    let o = a.h.collect(7, false, T);
    let refused = a.h.seen.iter().find_map(|e| match e.run() {
        Some((7, r, RunEvent::McpRefused(why))) if r == run => Some(*why),
        _ => None,
    });
    (o, refused)
}

/// The client's KQL in an MCP tab: the check refuses what reaches past the target, a batch,
/// `fork` and a management command before anything is sent, and `explain` as the engine has no
/// plans. What passes is one request with the range the app gave, made fixed as it starts and
/// told, as for the user's runs; the history keeps it.
#[test]
fn mcp_runs_are_checked_and_sent_with_their_range() {
    let mut a = serving(|_| recorded(200, "print-la.json"));
    a.h.send(Command::OpenMcp { tab: 7, session: 0, connection: "logs".into() });
    for (kql, why) in [
        ("workspace('other').AppRequests | take 1", refusal::KQL_OTHER_RESOURCES),
        ("externaldata (a:string) [h@'https://example.com/x?sig=k'] | take 1", refusal::KQL_EXTERNAL_DATA),
        (".show tables", refusal::KQL_MANAGEMENT),
        ("AppRequests | take 1; AppTraces | take 1", refusal::KQL_BATCH),
        ("AppRequests | fork (take 1) (count)", refusal::KQL_FORK),
        ("AppRequests | take 1\n\nAppTraces | take 1", refusal::KQL_BLOCKS),
    ] {
        let (o, refused) = mcp_run(&mut a, kql, Purpose::Run, Some(TimeRange::default()));
        assert_eq!(refused, Some(why), "{kql}");
        assert!(o.range.is_none() && o.sets.is_empty(), "{kql}");
    }
    let (_, refused) = mcp_run(&mut a, "print 1", Purpose::Explain, Some(TimeRange::default()));
    assert_eq!(refused, Some(refusal::NO_PLANS));
    assert!(a.fake.requests().is_empty(), "nothing refused reached the server: {:?}", a.fake.requests());

    let hour = TimeRange::Last(Duration::from_secs(3600));
    let (o, refused) = mcp_run(&mut a, "// the client's note\nprint 1", Purpose::Run, Some(hour));
    assert_eq!(refused, None);
    ok(&o);
    assert_eq!(o.sets.len(), 1);
    let range = o.range.expect("the run says the range it was sent with");
    assert_eq!(range.chosen, hour);
    let reqs = a.fake.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(body_of(&reqs[0])["timespan"].as_str(), Some(range.sent.unwrap().iso().as_str()));
    assert_eq!(query_of(&reqs[0]).as_deref(), Some("// the client's note\nprint 1"));
    // "Set in query" sends none, and says so.
    let (o, _) = mcp_run(&mut a, "print 1", Purpose::Run, Some(TimeRange::Query));
    assert_eq!(o.range, Some(RunRange { chosen: TimeRange::Query, sent: None }));
    assert!(body_of(&a.fake.requests()[1]).get("timespan").is_none());
}

/// The MCP client's error comes with the server's code and the place in the client's text; the
/// engine's error keeps the server's words for the user, which the app does not pass on.
#[test]
fn mcp_errors_keep_their_code_and_place() {
    let mut a = serving(|_| recorded(400, "err-pos-utf16-la.json"));
    a.h.send(Command::OpenMcp { tab: 7, session: 0, connection: "logs".into() });
    let kql = "print s=\"😀\", t=1 by";
    let (o, refused) = mcp_run(&mut a, kql, Purpose::Run, Some(TimeRange::default()));
    assert_eq!(refused, None);
    let e = o.summary.error.expect("the server's error");
    assert_eq!(e.code.map(|c| c.to_string()).as_deref(), Some("SYN0002"));
    assert_eq!(e.position, Some(SqlPosition::Offset(kql.find("by").unwrap())));
    let safe = kvero_core::assist::errors::safe_error(Kind::AzureLogs, &e, kql);
    assert_eq!(safe.position, Some(kvero_core::assist::ErrorPosition { line: 1, column: Some(18) }));
    assert!(!format!("{safe:?}").contains("could not be parsed"), "{safe:?}");
}

/// The program `[azure] cli` names runs only once the user let it. An MCP tab asks nothing and is
/// refused, before a token goes anywhere; the user's tab asks, and "Run" holds for both, and for
/// the next start of the app on the same folder.
#[test]
fn the_azure_cli_of_the_settings_runs_once_the_user_lets_it() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let az = FakeAz::numbered(3600);
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        let mut o = options(dir.path(), vec![profile(&fake, Target::Workspace)], Vec::new());
        o.settings.azure_cli = Some(az.path());
        Harness::start_asking(o, answers("unused"))
    };
    let mut h = start();
    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "logs".into() });
    let mcp = |h: &mut Harness| {
        let run = h.run_id();
        let range = Some(RangeAsk::Tab(TimeRange::default()));
        h.send(Command::McpRun { tab: 7, run, sql: "print 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range });
        h.collect(7, false, T)
    };
    let e = error_of(&mcp(&mut h));
    assert!(e.contains("has not been allowed to run yet: open the connection in Kvero once to allow it"), "{e}");
    assert!(h.asked.is_empty() && az.runs().is_empty() && fake.requests().is_empty(), "{:?}", h.asked);

    h.open(1, "logs");
    ok(&run_kql(&mut h, 1, "print 1", None));
    assert_eq!(h.asked, [format!("run azure cli {}", az.path())]);
    ok(&mcp(&mut h));
    h.stop();

    let mut h = start();
    h.open(1, "logs");
    ok(&run_kql(&mut h, 1, "print 1", None));
    assert!(h.asked.is_empty(), "kept: {:?}", h.asked);
    assert_eq!(az.runs().len(), 2, "a token for each start");
}

/// The schema session that a request of the MCP client opens asks whether the Azure CLI of the
/// settings may run in the client's name; the user's own load asks in nobody's.
#[test]
fn the_question_about_the_azure_cli_names_the_mcp_client() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let az = FakeAz::numbered(3600);
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), vec![profile(&fake, Target::Workspace)], Vec::new());
    o.settings.azure_cli = Some(az.path());
    let mut h = Harness::start_asking(o, Box::new(|_| Reply::Cancel));
    let load = || Command::LoadSchema { connection: "logs".into(), request: SchemaRequest::Databases };
    h.send(Command::ForClient { client: "claude-code".into(), command: Box::new(load()) });
    let Event::ClientPrompt { client, prompt, kind } = h.wait_for(T, |e| matches!(e, Event::ClientPrompt { .. })) else { unreachable!() };
    assert_eq!(client, "claude-code");
    assert!(matches!(&kind, PromptKind::RunAzureCli { program } if *program == az.path()), "{kind:?}");
    h.send(Command::Answer { prompt, answer: Reply::Cancel });
    h.wait_for(T, |e| matches!(e, Event::Schema { result: Err(_), .. }));
    assert!(h.asked.is_empty(), "{:?}", h.asked);

    h.send(load());
    h.wait_for(T, |e| matches!(e, Event::Schema { result: Err(_), .. }));
    assert_eq!(h.asked, [format!("run azure cli {}", az.path())]);
    assert!(az.runs().is_empty() && fake.requests().is_empty());
}

/// The connection test: the token, the connection, then `print 1` proves the target; it says
/// whom it signed in as and the target.
#[test]
fn the_connection_test_proves_the_target() {
    let fake = FakeHttps::start(|req| if query_of(req).as_deref() == Some("print 1") { recorded(200, "print-la.json") } else { Answer::new(500) });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    let c = profile(&a.fake, Target::Workspace);
    a.h.send(Command::Test { test: 3, connection: Box::new(c), ssh: Vec::new(), scripts: Vec::new(), password: None });
    let done = a.h.wait_for(T, |e| matches!(e, Event::TestDone { test: 3, .. }));
    let steps: Vec<Stage> = a.h.seen.iter().filter_map(|e| if let Event::TestStep { test: 3, passed } = e { Some(*passed) } else { None }).collect();
    assert_eq!(steps, [Stage::Token, Stage::Tcp, Stage::Tls, Stage::Query]);
    let Event::TestDone { result, .. } = done else { unreachable!() };
    let info = result.unwrap();
    let signed = info.signed_in.unwrap();
    assert_eq!((signed.account.as_deref(), signed.tenant.as_deref()), (Some(ACCOUNT), Some(TENANT)));
    assert_eq!(info.database.as_deref(), Some(format!("Log Analytics {WS}").as_str()));
    assert_eq!(a.fake.requests().iter().map(query_of).collect::<Vec<_>>(), [Some("print 1".to_string())]);
}

// ---------------------------------------------------------------------------------------------
// Pins and exports

/// A pin of a result is sent with the result's absolute range; its refresh with a new one, of
/// the same length, made at the refresh. A full export sends the result's range.
#[test]
fn pins_and_full_exports_send_the_results_range() {
    let mut a = serving(|_| recorded(200, "print-la.json"));
    let chosen = TimeRange::Last(Duration::from_secs(3600));
    let then = SystemTime::now() - Duration::from_secs(2 * 86_400);
    let range = RunRange::at(chosen, then);
    let timespan = |a: &Azure, i: usize| body_of(&a.fake.requests()[i])["timespan"].as_str().map(str::to_string);

    a.h.send(Command::Pin {
        pin: PinRequest { name: "p".into(), connection: "logs".into(), sql: "print 1".into(), trim_trailing_spaces: false, range: Some(range) },
        tab: None,
    });
    let done = a.h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "p"));
    assert!(matches!(done, Event::PinDone { end: JobEnd::Done(1), .. }), "{done:?}");
    assert_eq!(timespan(&a, 0), Some(range.sent.unwrap().iso()));

    a.h.send(Command::RefreshPins { refresh: 0, names: vec!["p".into()] });
    let done = a.h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(done, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{done:?}");
    let renewed = kvero_core::driver::AbsoluteRange::parse(&timespan(&a, 1).unwrap()).unwrap();
    assert!(renewed.start.0 > range.sent.unwrap().start.0 + 86_400, "made at the refresh: {renewed:?}");
    assert_eq!(renewed.end.0 - renewed.start.0, 3600);

    let target = a.dir.path().join("out.tsv");
    let file = ExportFile::create(&target).unwrap();
    a.h.send(Command::Export {
        export: 1,
        source: ExportSource::Full { connection: "logs".into(), sql: "print 1".into(), range: Some(range) },
        format: RowFormat::Tsv(TsvOptions::default()),
        file,
    });
    let done = a.h.wait_for(T, |e| matches!(e, Event::ExportDone { export: 1, .. }));
    assert!(matches!(done, Event::ExportDone { end: JobEnd::Done(_), .. }), "{done:?}");
    assert_eq!(timespan(&a, 2), Some(range.sent.unwrap().iso()));
}

/// A result Azure cut at its cap takes the place of nothing that may be complete: a pin's
/// refresh keeps the table it had, a full export the file there was, and each says why. The
/// grid shows the rows that came all the same, and the run's summary says it is incomplete.
#[test]
fn a_cut_result_replaces_no_pin_and_no_file() {
    let cut = Arc::new(AtomicBool::new(false));
    let serves_cut = cut.clone();
    let mut a = serving(move |_| recorded(200, if serves_cut.load(Ordering::SeqCst) { "cap-rows-la.json" } else { "print-la.json" }));
    let pinned = |a: &mut Azure| {
        let done = a.h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "p"));
        let Event::PinDone { end, .. } = done else { unreachable!() };
        end
    };
    a.h.send(Command::Pin {
        pin: PinRequest { name: "p".into(), connection: "logs".into(), sql: "AppRequests".into(), trim_trailing_spaces: false, range: None },
        tab: None,
    });
    assert_eq!(pinned(&mut a), JobEnd::Done(1));

    cut.store(true, Ordering::SeqCst);
    let o = run(&mut a, "AppRequests");
    ok(&o);
    assert!(o.sets[0].rows() > 1);
    assert!(o.summary.incomplete.as_deref().is_some_and(|w| w.contains("500,000 rows")), "{:?}", o.summary);

    a.h.send(Command::RefreshPins { refresh: 0, names: vec!["p".into()] });
    let JobEnd::Failed(e) = pinned(&mut a) else { panic!("the refresh did not fail") };
    let e = e.to_string();
    assert!(e.contains("incomplete") && e.contains("stays as it was") && e.contains("500,000 rows"), "{e}");
    a.h.open(2, kvero_engine::LOCAL_CONNECTION_ID);
    assert_eq!(a.h.run(2, "SELECT count(*) FROM p", false).text(0, 0, 0), "1", "the table pinned before");
    a.h.send(Command::Pin {
        pin: PinRequest { name: "q".into(), connection: "logs".into(), sql: "AppRequests".into(), trim_trailing_spaces: false, range: None },
        tab: None,
    });
    let done = a.h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "q"));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Failed(e), .. } if e.to_string().contains("not pinned")), "{done:?}");

    let target = a.dir.path().join("out.tsv");
    std::fs::write(&target, "kept\n").unwrap();
    let file = ExportFile::create(&target).unwrap();
    let part = file.part().to_path_buf();
    a.h.send(Command::Export {
        export: 1,
        source: ExportSource::Full { connection: "logs".into(), sql: "AppRequests".into(), range: None },
        format: RowFormat::Tsv(TsvOptions::default()),
        file,
    });
    let done = a.h.wait_for(T, |e| matches!(e, Event::ExportDone { export: 1, .. }));
    let Event::ExportDone { end: JobEnd::Failed(why), .. } = done else { panic!("{done:?}") };
    assert!(why.message.contains("incomplete, so no file was written") && why.message.contains("500,000 rows"), "{why}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept\n");
    assert!(!part.exists());

    // Multi-table query (`fork` / batch) with `PartialError` after the tables: full export
    // must still detect the trailing error and refuse to overwrite the file.
    let multi_partial = r#"{
        "tables": [
            {"name": "PrimaryResult", "columns": [{"name": "x", "type": "long"}], "rows": [[1]]},
            {"name": "PrimaryResult", "columns": [{"name": "y", "type": "long"}], "rows": [[2]]}
        ],
        "error": {"code": "PartialError", "message": "There were some errors when processing your query.", "details": [{"code": "PartialError", "message": "Result set truncation has occurred (500,000 rows)"}]}
    }"#;
    let mut b = serving(move |_| Answer::json(200, multi_partial.as_bytes().to_vec()));
    let target2 = b.dir.path().join("multi.tsv");
    std::fs::write(&target2, "original\n").unwrap();
    let file2 = ExportFile::create(&target2).unwrap();
    b.h.send(Command::Export {
        export: 2,
        source: ExportSource::Full { connection: "logs".into(), sql: "AppRequests | fork (take 1) (take 1)".into(), range: None },
        format: RowFormat::Tsv(TsvOptions::default()),
        file: file2,
    });
    let done = b.h.wait_for(T, |e| matches!(e, Event::ExportDone { export: 2, .. }));
    let Event::ExportDone { end: JobEnd::Failed(why), .. } = done else { panic!("{done:?}") };
    assert!(why.message.contains("incomplete, so no file was written"), "{why}");
    assert_eq!(std::fs::read_to_string(&target2).unwrap(), "original\n");
}

/// An unbounded `Retry-After` on `/metadata` is clamped (never overflows `Instant`), and
/// `describe` respects the backoff without forgetting the failed read and re-fetching.
#[test]
fn huge_retry_after_and_describe_respect_metadata_backoff() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let fake = FakeHttps::start(move |req| {
        if req.path.ends_with("/metadata") {
            seen.fetch_add(1, Ordering::SeqCst);
            Answer::json(429, br#"{"error":{"code":"Throttled","message":"slow down"}}"#.to_vec()).header("Retry-After", "9223372036854775807")
        } else {
            recorded(200, "print-la.json")
        }
    });
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |_| {});
    a.h.send(Command::Describe { job: 1, connection: "logs".into(), scope: DescribeScope::new(&Connection::new(Kind::AzureLogs), None, 0) });
    let ev1 = a.h.wait_for(T, |e| matches!(e, Event::Described { job: 1, .. }));
    assert!(matches!(ev1, Event::Described { result: Err(_), .. }), "{ev1:?}");
    a.h.send(Command::Describe { job: 2, connection: "logs".into(), scope: DescribeScope::new(&Connection::new(Kind::AzureLogs), None, 0) });
    let ev2 = a.h.wait_for(T, |e| matches!(e, Event::Described { job: 2, .. }));
    assert!(matches!(ev2, Event::Described { result: Err(_), .. }), "{ev2:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "second describe should hit backoff, not /metadata again");
}

/// A non-GUID `app_id` or `workspace` that bypassed profile checks is refused before `az` runs.
/// The run that could not connect still says the range it would have been sent with.
#[test]
fn invalid_guid_gets_no_token() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let mut a = azure(fake, FakeAz::numbered(3600), Target::Workspace, |c| c.workspace = Some("../other".into()));
    let o = run(&mut a, "print 1");
    let e = error_of(&o);
    assert!(e.contains("GUID"), "{e}");
    assert_eq!(o.range.map(|r| r.chosen), Some(TimeRange::default()), "the range is told before connecting");
    assert!(a.az.runs().is_empty(), "{:?}", a.az.runs());
}

// ---------------------------------------------------------------------------------------------
// Secrets

/// The token is in no error, message, event or history entry; a hidden string (`h"…"`) is in
/// neither the error nor the history.
#[test]
fn no_token_or_hidden_string_leaks() {
    let mut a = serving(|q| if q.contains("topsecret") { recorded(400, "err-hidden-la.json") } else { recorded(403, "err-403-la.json") });
    let o = run(&mut a, "print 1");
    let o2 = run(&mut a, "print x = h\"topsecret\" | where x == int(h\"zzz\")");
    let e2 = error_of(&o2);
    assert!(!e2.contains("topsecret") && !e2.contains("zzz"), "{e2}");
    let shown = format!("{:?} {:?} {:?} {:?} {:?}", o.summary, o.messages, o2.summary, o2.messages, a.h.seen.iter().map(common::brief).collect::<Vec<_>>());
    for n in 1..=3 {
        assert!(!shown.contains(&a.az.token(n)), "token {n} shown");
    }
    assert!(!shown.contains(&a.az.claims));
    a.h.stop();
    let file = std::fs::read(a.dir.path().join("state/history.db")).unwrap();
    let text = String::from_utf8_lossy(&file);
    assert!(text.contains("print 1"), "the history has the runs");
    assert!(!text.contains("topsecret") && !text.contains("zzz") && !text.contains("sig-") && !text.contains(&a.az.claims), "nothing secret in the history");
}

// ---------------------------------------------------------------------------------------------
// Through SSH

/// The SSH profile that reaches the test's SSH server at `port` with a password.
fn bastion(port: u16) -> SshProfile {
    SshProfile {
        name: "bastion".into(),
        host: "127.0.0.1".into(),
        user: Some("tester".into()),
        port: Some(port),
        auth: SshAuth::Password,
        key: None,
        jump: None,
        via: Default::default(),
        before: None,
    }
}

/// Through an SSH host: the request goes on a channel to the endpoint's host and port as the
/// SSH host sees them, end to end in TLS.
#[test]
fn through_ssh() {
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let server = Server::start(Spec { forward: Some(fake.port()), ..Spec::new(Login::Password("pw-ssh")) });
    let az = FakeAz::numbered(3600);
    let dir = tempfile::tempdir().unwrap();
    let mut c = profile(&fake, Target::Workspace);
    c.ssh = Some("bastion".into());
    let mut o = options(dir.path(), vec![c], vec![bastion(server.port)]);
    o.settings.azure_cli = Some(az.path());
    o.endpoint_behind_ssh = true;
    let mut h = Harness::start(
        o,
        Box::new(|k| match k {
            PromptKind::HostKey(_) => Reply::HostKey(HostKeyDecision::AcceptOnce),
            PromptKind::SshPassword { .. } => Reply::Secret { secret: Secret::new("pw-ssh"), remember: false },
            _ => Reply::Cancel,
        }),
    );
    h.open(1, "logs");
    let o = run_kql(&mut h, 1, "print 1", None);
    ok(&o);
    assert_eq!((o.sets[0].rows(), fake.requests().len()), (1, 1));
    assert!(h.asked.iter().any(|a| a == "ssh password"), "{:?}", h.asked);
}

/// Through the rig's OpenSSH server in Docker (`kvero-test-azlogs-sshd-…`): the fake server
/// is put behind it on its `localhost:8443` with a remote forward to the test, and the engine
/// reaches it as a profile behind that SSH host would.
#[test]
#[ignore = "needs Docker"]
fn through_the_rigs_sshd() {
    let rig = kvero_testkit::Rig::start("azlogs", &[], &[]);
    let fake = FakeHttps::start(|_| recorded(200, "print-la.json"));
    let _forward = forward::start(rig.ssh_port, &rig.key, 8443, fake.port());
    let az = FakeAz::numbered(3600);
    let dir = tempfile::tempdir().unwrap();
    let mut c = profile(&fake, Target::Workspace);
    c.endpoint = Some("https://localhost:8443".into());
    c.ssh = Some("jump".into());
    let jump = SshProfile {
        name: "jump".into(),
        host: "127.0.0.1".into(),
        user: Some("tester".into()),
        port: Some(rig.ssh_port),
        auth: SshAuth::Key,
        key: Some(rig.key.display().to_string()),
        jump: None,
        via: Default::default(),
        before: None,
    };
    let mut o = options(dir.path(), vec![c], vec![jump]);
    o.settings.azure_cli = Some(az.path());
    o.endpoint_behind_ssh = true;
    let mut h = Harness::start(o, answers("unused"));
    h.open(1, "logs");
    let o = run_kql(&mut h, 1, "print 1", Some(TimeRange::default()));
    ok(&o);
    assert_eq!((o.sets[0].rows(), fake.requests().len()), (1, 1));
    assert_eq!(fake.requests()[0].header("host"), Some("localhost:8443"));
}

/// A remote forward on the rig's sshd to the test's own loopback, kept until dropped.
mod forward {
    use std::path::Path;
    use std::sync::Arc;

    use russh::Channel;
    use russh::client::{self, ChannelOpenHandle, Msg, Session};
    use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
    use tokio::sync::oneshot;

    struct Bridge {
        to: u16,
    }

    impl client::Handler for Bridge {
        type Error = russh::Error;

        async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            // The rig's own server, on a port of this run.
            Ok(true)
        }

        async fn server_channel_open_forwarded_tcpip(
            &mut self,
            channel: Channel<Msg>,
            _: &str,
            _: u32,
            _: &str,
            _: u32,
            reply: ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            let to = self.to;
            tokio::spawn(async move {
                if let Ok(mut tcp) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                }
            });
            Ok(())
        }
    }

    pub struct Forward {
        stop: Option<oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Forward {
        fn drop(&mut self) {
            let _ = self.stop.take().map(|s| s.send(()));
            let _ = self.thread.take().map(|t| t.join());
        }
    }

    /// Logs in to the sshd at `ssh_port` as `tester` with `key` and has it forward its
    /// `localhost:remote` to `local` here.
    pub fn start(ssh_port: u16, key: &Path, remote: u32, local: u16) -> Forward {
        let key = load_secret_key(key, None).expect("the rig's key");
        let (stop, stopped) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let mut h = client::connect(Arc::new(client::Config::default()), ("127.0.0.1", ssh_port), Bridge { to: local }).await.expect("the sshd");
                let auth = h.authenticate_publickey("tester", PrivateKeyWithHashAlg::new(Arc::new(key), None)).await.expect("a login");
                assert!(auth.success(), "the rig's key logs in");
                h.tcpip_forward("localhost", remote).await.expect("the sshd forwards");
                ready_tx.send(()).unwrap();
                let _ = stopped.await;
            });
        });
        ready_rx.recv().expect("the forward is up");
        Forward { stop: Some(stop), thread: Some(thread) }
    }
}
