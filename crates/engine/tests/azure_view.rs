//! The Azure view's listing through the engine's protocol ([`Command::ListAzure`]), against a
//! fake Azure CLI and a fake Azure Resource Manager. No test reaches Azure, the user's `az` or
//! `~/.azure`: the engine's `[azure] cli` is a script in the test's folder that answers
//! `az account list` from a file and gives made-up tokens, each naming the account `az` keeps
//! for the subscription it was asked with; Resource Manager is the testkit's HTTPS server,
//! reached through the engine's test-only base.
//!
//! What is checked: the events in order and per part; each account's token asked with its own
//! `--subscription` and its requests sent with it; a tenant-level entry and another cloud's
//! left out, a signed-out `az` listing nothing; a tenant refusing, one answering for some
//! subscriptions only, one cut; a scope of subscriptions asking for those only; batches of 300;
//! the limiter waiting on the quota headers and on a refusal for the quota; a cancel; and
//! `SetConfig` with ten thousand connections in a bounded time.
//!
//! Unix only: the fake `az` is a shell script, as in the other Azure tests.
#![cfg(unix)]

mod common;

use std::time::{Duration, Instant, SystemTime};

use common::{Harness, answers, options};
use kvero_core::config::azure::{AccountKind, AzAccount, AzSubscription, PartAnswer, Query};
use kvero_core::config::{Cloud, Connection};
use kvero_core::driver::Engine as Kind;
use kvero_engine::{Command, Event, ListScope};
use kvero_testkit::{Answer, FakeHttps, Recorded};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(60);
const T1: &str = "11111111-1111-4111-8111-111111111111";
const T2: &str = "22222222-2222-4222-8222-222222222222";
/// Ann's subscriptions start with `a`, Bob's with `b` (both in T1), Carl's with `c` (in T2).
const ANN_1: &str = "a0000000-0000-4000-8000-000000000001";
const ANN_2: &str = "a0000000-0000-4000-8000-000000000002";
const BOB: &str = "b0000000-0000-4000-8000-000000000001";
const CARL: &str = "c0000000-0000-4000-8000-000000000001";
const ARM: &str = "account get-access-token --resource https://management.azure.com/ --output json";

/// A fake Azure CLI: `account list` prints `accounts.json` of its folder; a token names the
/// account of the subscription asked for (by its first letter) and its tenant, and ends in
/// `.<account>`, after `wait` seconds.
struct FakeAz {
    dir: tempfile::TempDir,
}

impl FakeAz {
    fn new(accounts: &Value, wait: &str) -> FakeAz {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("accounts.json"), accounts.to_string()).unwrap();
        let exp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() + 3600;
        let script = dir.path().join("az");
        let d = dir.path().display();
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
[ "$1" = "--version" ] && exit 0
echo "$*" >> '{d}/runs'
sleep {wait}
if [ "$1 $2" = "account list" ]; then cat '{d}/accounts.json'; exit 0; fi
sub=""
while [ $# -gt 0 ]; do [ "$1" = "--subscription" ] && sub="$2"; shift; done
case "$sub" in a*) who=ann; tid={T1} ;; b*) who=bob; tid={T1} ;; c*) who=carl; tid={T2} ;; *) who=ann; tid={T1} ;; esac
claims=$(printf '{{"upn":"%s@contoso.com","tid":"%s","exp":{exp}}}' "$who" "$tid" | base64 | tr -d '\n=' | tr '+/' '-_')
echo "{{\"accessToken\": \"x.$claims.$who\", \"expires_on\": {exp}}}"
"#
            ),
        )
        .unwrap();
        kvero_platform::process::make_executable(&script).unwrap();
        for _ in 0..100 {
            match std::process::Command::new(&script).arg("--version").status() {
                Err(e) if e.to_string().contains("busy") => std::thread::sleep(Duration::from_millis(20)),
                r => {
                    assert!(r.unwrap().success());
                    break;
                }
            }
        }
        FakeAz { dir }
    }

    fn path(&self) -> String {
        self.dir.path().join("az").display().to_string()
    }

    fn runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("runs")).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

fn entry(id: &str, tenant: &str, who: &str, kind: &str) -> Value {
    json!({"id": id, "name": format!("sub {}", &id[..2]), "state": "Enabled", "tenantId": tenant, "homeTenantId": tenant, "isDefault": false,
           "cloudName": "AzureCloud", "user": {"name": who, "type": kind}})
}

/// Two tenants, two accounts in the first, a tenant `az` is signed in to without a
/// subscription, and a subscription of another cloud.
fn accounts() -> Value {
    json!([
        entry(ANN_2, T1, "ann@contoso.com", "user"),
        entry(ANN_1, T1, "ann@contoso.com", "user"),
        entry(BOB, T1, "bob@contoso.com", "user"),
        entry(CARL, T2, "carl@contoso.com", "user"),
        {"id": "33333333-3333-4333-8333-333333333333", "name": "N/A(tenant level account)", "state": "Enabled",
         "tenantId": "33333333-3333-4333-8333-333333333333", "cloudName": "AzureCloud", "user": {"name": "ann@contoso.com", "type": "user"}},
        {"id": "d0000000-0000-4000-8000-000000000001", "name": "China", "state": "Enabled", "tenantId": T1, "cloudName": "AzureChinaCloud",
         "user": {"name": "ann@contoso.com", "type": "user"}}
    ])
}

fn body_of(req: &Recorded) -> Value {
    serde_json::from_slice(&req.body).unwrap_or(Value::Null)
}

/// Whom a request's token is for.
fn who(req: &Recorded) -> String {
    req.header("authorization").and_then(|a| a.rsplit_once('.')).map(|(_, w)| w.to_string()).unwrap_or_default()
}

fn subs_of(req: &Recorded) -> Vec<String> {
    body_of(req)["subscriptions"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn is_sql(req: &Recorded) -> bool {
    body_of(req)["query"].as_str().is_some_and(|q| q.contains("microsoft.sql/servers"))
}

fn page(rows: Vec<Value>) -> Answer {
    Answer::json(200, json!({"totalRecords": rows.len(), "count": rows.len(), "resultTruncated": "false", "data": rows}).to_string())
}

fn container(sub: &str) -> Value {
    json!({"id": format!("/subscriptions/{sub}"), "name": "sub", "type": "microsoft.resources/subscriptions", "subscriptionId": sub})
}

fn app(sub: &str, name: &str, app_id: &str) -> Value {
    json!({"id": format!("/subscriptions/{sub}/resourceGroups/rg/providers/microsoft.insights/components/{name}"), "name": name,
           "type": "microsoft.insights/components", "resourceGroup": "rg", "subscriptionId": sub, "location": "westeurope", "appId": app_id})
}

/// A Resource Graph that answers each request with the containers of the subscriptions it names
/// and an App Insights resource in each, and the SQL query with a server and a database in the
/// first; `GET /tenants` with the tenants' names.
fn graph(req: &Recorded) -> Answer {
    if req.method == "GET" {
        return Answer::json(200, json!({"value": [{"tenantId": T1, "displayName": "Contoso", "defaultDomain": "contoso.onmicrosoft.com"}]}).to_string());
    }
    let subs = subs_of(req);
    let mut rows: Vec<Value> = subs.iter().map(|s| container(s)).collect();
    if is_sql(req) {
        let s = &subs[0];
        let base = format!("/subscriptions/{s}/resourceGroups/rg/providers/Microsoft.Sql/servers/srv-{}", &s[..1]);
        rows.push(json!({"id": base, "name": format!("srv-{}", &s[..1]), "type": "microsoft.sql/servers", "resourceGroup": "rg", "subscriptionId": s,
                         "location": "westeurope", "fqdn": format!("srv-{}.database.windows.net", &s[..1]), "publicNetworkAccess": "Enabled"}));
        rows.push(json!({"id": format!("{base}/databases/orders"), "name": "orders", "type": "microsoft.sql/servers/databases", "resourceGroup": "rg",
                         "subscriptionId": s, "location": "westeurope", "status": "Online", "tier": "GeneralPurpose"}));
    } else {
        for (i, s) in subs.iter().enumerate() {
            rows.push(app(s, &format!("ai-{}", &s[..1]), &format!("{}{i}aaaaaa-1111-4111-8111-aaaaaaaaaaaa", &s[..1])));
        }
    }
    page(rows)
}

struct Rig {
    h: Harness,
    fake: FakeHttps,
    az: FakeAz,
    _dir: tempfile::TempDir,
}

fn rig(accounts: Value, wait: &str, fake: FakeHttps) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let az = FakeAz::new(&accounts, wait);
    let mut o = options(dir.path(), Vec::new(), Vec::new());
    o.settings.azure_cli = Some(az.path());
    o.azure_base = Some((fake.url(), Some(fake.ca_file().display().to_string())));
    Rig { h: Harness::start(o, answers("unused")), fake, az, _dir: dir }
}

/// What listing `list` told, in order, up to its end.
enum Told {
    Listed(Result<kvero_core::config::azure::AzAccounts, kvero_core::driver::DbError>),
    Part(PartAnswer),
}

fn listing(h: &mut Harness, list: u64, cloud: Cloud, scope: ListScope) -> Vec<Told> {
    h.send(Command::ListAzure { list, cloud, scope });
    let mut told = Vec::new();
    loop {
        match h.wait_for(
            T,
            |e| matches!(e, Event::AzureListed { list: l, .. } | Event::AzurePartListed { list: l, .. } | Event::AzureListDone { list: l } if *l == list),
        ) {
            Event::AzureListed { result, .. } => told.push(Told::Listed(result)),
            Event::AzurePartListed { part, .. } => told.push(Told::Part(*part)),
            Event::AzureListDone { .. } => return told,
            _ => unreachable!(),
        }
    }
}

fn parts(told: &[Told]) -> Vec<&PartAnswer> {
    told.iter()
        .filter_map(|t| match t {
            Told::Part(p) => Some(p),
            Told::Listed(_) => None,
        })
        .collect()
}

/// Everything: `az account list` first, then a part per (tenant, account) and query, each with
/// that account's token asked with its own lowest subscription, and its requests naming its
/// subscriptions only. The tenant-level entry and the other cloud's subscription are left out.
#[test]
fn everything_is_listed_per_account() {
    let mut r = rig(accounts(), "0", FakeHttps::start(graph));
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::All);
    let Told::Listed(Ok(a)) = &told[0] else { panic!("the accounts come first") };
    let mut ids: Vec<&str> = a.subscriptions.iter().map(|s| s.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, [ANN_1, ANN_2, BOB, CARL]);
    assert!(a.tenants.iter().any(|t| t.id == "33333333-3333-4333-8333-333333333333"), "a tenant without a subscription is a tenant");

    let mut runs = r.az.runs();
    assert_eq!(runs.remove(0), "account list --output json");
    runs.sort();
    assert_eq!(runs, [format!("{ARM} --subscription {ANN_1}"), format!("{ARM} --subscription {BOB}"), format!("{ARM} --subscription {CARL}")]);

    let ps = parts(&told);
    assert_eq!(ps.len(), 6, "three groups, two queries each");
    let ann: Vec<&&PartAnswer> = ps.iter().filter(|p| p.asked.contains(&ANN_1.to_string())).collect();
    assert_eq!(ann.len(), 2);
    for p in &ann {
        assert_eq!((p.tenant.as_str(), p.asked.clone(), p.error.as_deref(), p.cut), (T1, vec![ANN_1.to_string(), ANN_2.to_string()], None, false));
        assert_eq!(p.named, [ANN_1, ANN_2]);
    }
    let monitor = ann.iter().find(|p| p.query == Query::Monitor).unwrap();
    assert_eq!(monitor.items.len(), 2);
    let sql = ann.iter().find(|p| p.query == Query::Sql).unwrap();
    let got: Vec<(&str, Option<&str>)> = sql.items.iter().map(|i| (i.name.as_str(), i.host.as_deref())).collect();
    assert_eq!(got, [("srv-a", Some("srv-a.database.windows.net")), ("orders", Some("srv-a.database.windows.net"))]);

    for req in r.fake.requests().iter().filter(|q| q.method == "POST") {
        let subs = subs_of(req);
        let owner = match subs[0].as_bytes()[0] {
            b'a' => "ann",
            b'b' => "bob",
            _ => "carl",
        };
        assert_eq!(who(req), owner, "each group's requests go with its own account's token");
    }
}

/// A signed-out `az` prints `[]`: the listing says so, and asks Resource Graph nothing.
#[test]
fn a_signed_out_cli_lists_nothing() {
    let mut r = rig(json!([]), "0", FakeHttps::start(graph));
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::All);
    assert_eq!(told.len(), 1);
    let Told::Listed(Ok(a)) = &told[0] else { panic!() };
    assert!(a.subscriptions.is_empty() && a.tenants.is_empty());
    assert!(r.fake.requests().is_empty());
}

/// A tenant refusing fails its parts, with Resource Graph's words; one answering for some
/// subscriptions only names those; a cut one says so.
#[test]
fn refusals_and_partial_answers_are_told_per_part() {
    let fake = FakeHttps::start(|req| {
        let subs = subs_of(req);
        if req.method == "GET" {
            return Answer::new(404);
        }
        match subs[0].as_bytes()[0] {
            b'c' => Answer::json(403, json!({"error": {"code": "AuthorizationFailed", "message": "No."}}).to_string()),
            b'a' => page(vec![container(ANN_2)]),
            _ => Answer::json(200, json!({"data": [container(BOB)], "$skipToken": "more"}).to_string()),
        }
    });
    let mut r = rig(accounts(), "0", fake);
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::All);
    let ps = parts(&told);
    let carl: Vec<&&PartAnswer> = ps.iter().filter(|p| p.asked == [CARL]).collect();
    assert_eq!(carl.len(), 2);
    assert!(carl.iter().all(|p| p.error.as_deref().is_some_and(|e| e.contains("403 AuthorizationFailed") && e.contains("Azure said: No."))));
    let ann = ps.iter().find(|p| p.asked.contains(&ANN_1.to_string())).unwrap();
    assert_eq!(ann.named, [ANN_2], "the answer read ANN_2 only");
    let bob: Vec<&&PartAnswer> = ps.iter().filter(|p| p.asked == [BOB]).collect();
    assert!(bob.iter().all(|p| p.cut), "a skip token past the last page read is a cut list");
}

/// A scope of subscriptions asks for those alone, without `az account list`.
#[test]
fn a_scope_asks_for_its_subscriptions_only() {
    let mut r = rig(accounts(), "0", FakeHttps::start(graph));
    let s = AzSubscription {
        id: BOB.into(),
        name: "Bob's".into(),
        tenant: T1.into(),
        home_tenant: T1.into(),
        account: AzAccount { name: "bob@contoso.com".into(), kind: AccountKind::User },
        default: false,
    };
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::Subscriptions(vec![s]));
    assert!(told.iter().all(|t| matches!(t, Told::Part(_))));
    assert_eq!(parts(&told).len(), 2);
    assert_eq!(r.az.runs(), [format!("{ARM} --subscription {BOB}")]);
    assert!(r.fake.requests().iter().all(|q| subs_of(q) == [BOB]));
}

/// A scope of one server asks the SQL query alone, limited to that server, and the answer says
/// so; an ID that could not go into the query as it is lists its subscription instead.
#[test]
fn a_scope_of_one_server_asks_for_that_server_only() {
    let mut r = rig(accounts(), "0", FakeHttps::start(graph));
    let s = AzSubscription {
        id: BOB.into(),
        name: "Bob's".into(),
        tenant: T1.into(),
        home_tenant: T1.into(),
        account: AzAccount { name: "bob@contoso.com".into(), kind: AccountKind::User },
        default: false,
    };
    let server = format!("/subscriptions/{BOB}/resourceGroups/rg/providers/Microsoft.Sql/servers/srv-{}", &BOB[..1]);
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::Server { subscription: s.clone(), server: server.clone() });
    let ps = parts(&told);
    assert_eq!(ps.len(), 1);
    assert_eq!((ps[0].query, ps[0].server.as_deref(), ps[0].items.len()), (Query::Sql, Some(server.as_str()), 2));
    let queries: Vec<String> = r.fake.requests().iter().filter_map(|q| body_of(q)["query"].as_str().map(str::to_owned)).collect();
    assert_eq!(queries.len(), 1);
    assert!(queries[0].contains(&format!("| where id =~ '{server}' or id startswith '{server}/'")), "{}", queries[0]);

    let told = listing(&mut r.h, 2, Cloud::Global, ListScope::Server { subscription: s, server: format!("{server}' or true or id == '") });
    let ps = parts(&told);
    assert_eq!(ps.len(), 2, "the subscription's two parts");
    assert!(ps.iter().all(|p| p.server.is_none()));
}

/// More than 300 subscriptions of one account go in batches of 300.
#[test]
fn subscriptions_go_in_batches_of_300() {
    let many: Vec<Value> = (0..301).map(|i| entry(&format!("a{i:07x}-0000-4000-8000-000000000000"), T1, "ann@contoso.com", "user")).collect();
    let mut r = rig(Value::Array(many), "0", FakeHttps::start(graph));
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::All);
    let sizes: Vec<usize> = parts(&told).iter().map(|p| p.asked.len()).collect();
    assert_eq!(sizes.iter().sum::<usize>(), 602);
    assert!(sizes.iter().all(|&n| n == 300 || n == 1), "{sizes:?}");
    let posts: Vec<usize> = r.fake.requests().iter().filter(|q| q.method == "POST").map(|q| subs_of(q).len()).collect();
    assert_eq!(posts.len(), 4);
    assert!(posts.iter().all(|&n| n <= 300));
}

/// An answer saying the quota is used up makes the next request wait until it is back; a
/// refusal for the quota waits once and asks again.
#[test]
fn the_limiter_keeps_to_the_quota() {
    let first = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = first.clone();
    let fake = FakeHttps::start(move |req| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match i {
            0 => graph(req).header("x-ms-user-quota-remaining", "0").header("x-ms-user-quota-resets-after", "00:00:02"),
            1 => Answer::json(429, json!({"error": {"code": "RateLimiting", "message": "Slow down."}}).to_string())
                .header("x-ms-user-quota-resets-after", "00:00:01"),
            _ => graph(req),
        }
    });
    let s = AzSubscription {
        id: ANN_1.into(),
        name: "a".into(),
        tenant: T1.into(),
        home_tenant: T1.into(),
        account: AzAccount { name: "ann@contoso.com".into(), kind: AccountKind::User },
        default: false,
    };
    let mut r = rig(accounts(), "0", fake);
    let started = Instant::now();
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::Subscriptions(vec![s]));
    assert!(parts(&told).iter().all(|p| p.error.is_none()), "the refusal was asked again");
    let reqs = r.fake.requests();
    assert_eq!(reqs.len(), 3);
    assert!(started.elapsed() >= Duration::from_secs(3), "{:?}", started.elapsed());
}

/// A cancel ends the listing: nothing of it is told after.
#[test]
fn a_cancel_ends_the_listing() {
    let mut r = rig(accounts(), "5", FakeHttps::start(graph));
    r.h.send(Command::ListAzure { list: 7, cloud: Cloud::Global, scope: ListScope::All });
    std::thread::sleep(Duration::from_millis(300));
    r.h.send(Command::CancelListAzure { list: 7 });
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        if let Some(e) = r.h.next(Duration::from_millis(200)) {
            assert!(!matches!(e, Event::AzureListed { .. } | Event::AzurePartListed { .. } | Event::AzureListDone { .. }), "told after the cancel");
        }
    }
    assert!(r.fake.requests().is_empty());
}

/// A listing asked under the number of one that runs takes its place: the first tells nothing
/// more, so its parts are not taken for the second's.
#[test]
fn a_listing_under_a_number_in_use_replaces_the_first() {
    let mut r = rig(accounts(), "0.5", FakeHttps::start(graph));
    r.h.send(Command::ListAzure { list: 7, cloud: Cloud::Global, scope: ListScope::All });
    std::thread::sleep(Duration::from_millis(100));
    let told = listing(&mut r.h, 7, Cloud::Global, ListScope::All);
    assert_eq!((told.iter().filter(|t| matches!(t, Told::Listed(_))).count(), parts(&told).len()), (1, 6));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if let Some(e) = r.h.next(Duration::from_millis(200)) {
            assert!(!matches!(e, Event::AzureListed { .. } | Event::AzurePartListed { .. } | Event::AzureListDone { .. }), "told by the first");
        }
    }
}

/// An answer is cut when any of its pages says so, also one that is not the last, and when
/// Resource Graph counted more rows than it sent.
#[test]
fn a_cut_on_any_page_cuts_the_answer() {
    for (first, last, cut) in [
        (json!({"totalRecords": 2, "resultTruncated": "false"}), json!({"totalRecords": 2, "resultTruncated": "false"}), false),
        (json!({"totalRecords": 2, "resultTruncated": "true"}), json!({"totalRecords": 2, "resultTruncated": "false"}), true),
        (json!({"totalRecords": 3, "resultTruncated": "false"}), json!({"totalRecords": 2, "resultTruncated": "false"}), true),
    ] {
        let fake = FakeHttps::start(move |req| {
            if is_sql(req) {
                return graph(req);
            }
            let sub = subs_of(req).remove(0);
            let (mut v, row) = match body_of(req)["options"].get("$skipToken") {
                None => (first.clone(), container(&sub)),
                Some(_) => (last.clone(), app(&sub, "ai", "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa")),
            };
            if body_of(req)["options"].get("$skipToken").is_none() {
                v["$skipToken"] = json!("next");
            }
            v["data"] = json!([row]);
            Answer::json(200, v.to_string())
        });
        let s = AzSubscription {
            id: ANN_1.into(),
            name: "a".into(),
            tenant: T1.into(),
            home_tenant: T1.into(),
            account: AzAccount { name: "ann@contoso.com".into(), kind: AccountKind::User },
            default: false,
        };
        let mut r = rig(accounts(), "0", fake);
        let told = listing(&mut r.h, 1, Cloud::Global, ListScope::Subscriptions(vec![s]));
        let monitor = parts(&told).into_iter().find(|p| p.query == Query::Monitor).unwrap();
        assert_eq!((monitor.items.len(), monitor.cut, &monitor.error), (1, cut, &None));
    }
}

/// `SetConfig` compares the lists by a map of ids: ten thousand connections, sent twice with one
/// changed, take well under a second each on the engine's thread.
#[test]
fn set_config_with_ten_thousand_connections_is_quick() {
    let mut r = rig(json!([]), "0", FakeHttps::start(graph));
    let mut conns: Vec<Connection> = (0..10_000)
        .map(|i| {
            let mut c = Connection::new(Kind::AzureLogs);
            c.id = format!("az:{i:016}");
            c.name = format!("ai-{i}");
            c.app_id = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".into());
            c
        })
        .collect();
    let settings = r.h.default_settings();
    let started = Instant::now();
    for round in 0..3 {
        conns[round].name = format!("renamed {round}");
        r.h.send(Command::SetConfig {
            connections: conns.clone(),
            ssh: Vec::new(),
            scripts: Vec::new(),
            settings: settings.clone(),
            script_scopes: Vec::new(),
        });
    }
    // The engine takes its commands in order: an answer to a later one says the three are done.
    let told = listing(&mut r.h, 1, Cloud::Global, ListScope::All);
    assert_eq!(told.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}
