//! The connection form's "Find…" for Azure Monitor Logs through the engine's protocol
//! ([`Command::FindAzureTargets`]), against a fake Azure Resource Graph and a fake Azure CLI.
//! No test reaches Azure, the user's `az` or `~/.azure`: the engine's `[azure] cli` is a script
//! in the test's folder that answers with made-up tokens and writes down how it was asked, and
//! the `endpoint` on this computer of a profile without SSH takes Resource Graph's requests too.
//!
//! What is checked: the request as Resource Graph wants it (headers, the body exactly), the
//! resource and tenant `az` is asked for, in both clouds; the rows as targets; the pages after
//! `$skipToken`, the cap and a list Resource Graph cut itself; a refused token renewed once;
//! refusals in words of their own, never with the token; an endpoint elsewhere refused before
//! `az` runs; the ARM token kept apart from the query API's; a cancel; behind an SSH host, the
//! way to Resource Manager and never to the loopback endpoint (that host's own).
//!
//! Unix only: the fake `az` is a shell script, as in the other Azure tests.
#![cfg(unix)]

mod common;

use std::time::{Duration, SystemTime};

use common::ssh_server::{Login, Server, Spec};
use common::{Harness, answers, options};
use kvero_core::config::{AzureTargetKind, Cloud, Connection, SshAuth, SshProfile};
use kvero_core::driver::{DbError, Engine as Kind};
use kvero_core::secrets::Secret;
use kvero_engine::{Answer as Reply, AzureResources, Command, Event, HostKeyDecision, PromptKind};
use kvero_testkit::{Answer, FakeHttps, Recorded};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(60);
const ACCOUNT: &str = "ann@contoso.com";
const TENANT: &str = "72f988bf-86f1-41af-91ab-2d7cd011db47";
const ARM: &str = "account get-access-token --resource https://management.azure.com/ --output json";
const PATH: &str = "/providers/Microsoft.ResourceGraph/resources?api-version=2024-04-01";
const APP: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
const WS: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";

/// The body of the first page's request, exactly.
const FIRST: &str = r#"{"options":{"$top":1000,"resultFormat":"objectArray"},"query":"resources\n| where type in~ ('microsoft.insights/components', 'microsoft.operationalinsights/workspaces')\n| project id, name, type, resourceGroup, subscriptionId, location, appId = tostring(properties.AppId), customerId = tostring(properties.customerId), workspaceResourceId = tostring(properties.WorkspaceResourceId)\n| order by name asc, id asc"}"#;

// ---------------------------------------------------------------------------------------------
// The fakes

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

/// A fake Azure CLI: a script in a folder of its own that writes down its arguments and the
/// cloud's folder it ran with, and answers with a new made-up token for [`ACCOUNT`] in
/// [`TENANT`] each run (`…sig-1` for its first).
struct FakeAz {
    dir: tempfile::TempDir,
    claims: String,
}

impl FakeAz {
    fn new() -> FakeAz {
        let dir = tempfile::tempdir().unwrap();
        let exp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() + 3600;
        let claims =
            format!("{}.{}", encode(br#"{"alg":"none","typ":"JWT"}"#), encode(format!(r#"{{"upn":"{ACCOUNT}","tid":"{TENANT}","exp":{exp}}}"#).as_bytes()));
        let script = dir.path().join("az");
        let runs = dir.path().join("runs");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = \"--version\" ] && exit 0\nruns='{}'\necho \"$*\" >> \"$runs\"\n\
                 echo \"${{AZURE_CONFIG_DIR:--}} ${{AZURE_CLOUD_NAME:--}}\" >> \"$runs.env\"\nn=$(wc -l < \"$runs\" | tr -d ' ')\n\
                 echo '{{\"accessToken\": \"{claims}.sig-'$n'\", \"expires_on\": {exp}, \"tenant\": \"{TENANT}\", \"tokenType\": \"Bearer\"}}'\n",
                runs.display()
            ),
        )
        .unwrap();
        kvero_platform::process::make_executable(&script).unwrap();
        // Linux refuses to run a file another process still has open for writing ("Text file
        // busy"): a child another test forked while the script was written holds it a moment.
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

fn body_of(req: &Recorded) -> Value {
    serde_json::from_slice(&req.body).expect("a JSON body")
}

/// A row of Resource Graph's answer: an App Insights resource, or (`ws`) a workspace.
fn row(name: &str, ws: bool, id: &str) -> Value {
    let (kind, app, customer) = if ws { ("microsoft.operationalinsights/workspaces", "", id) } else { ("microsoft.insights/components", id, "") };
    json!({
        "id": format!("/subscriptions/s-1/resourceGroups/shop/providers/{kind}/{name}"),
        "name": name, "type": kind, "resourceGroup": "shop", "subscriptionId": "11111111-0000-4000-8000-000000000001",
        "location": "westeurope", "appId": app, "customerId": customer
    })
}

/// A page of rows, with the token of the next page if `skip` is given.
fn page(rows: Vec<Value>, total: u64, skip: Option<&str>) -> Answer {
    let mut p = json!({"totalRecords": total, "count": rows.len(), "resultTruncated": "false", "facets": [], "data": rows});
    if let Some(s) = skip {
        p["$skipToken"] = json!(s);
    }
    Answer::json(200, p.to_string())
}

fn error(status: u16, code: &str, message: &str) -> Answer {
    Answer::json(status, json!({"error": {"code": code, "message": message}}).to_string())
}

/// An Azure Monitor Logs profile at the fake server that names no target yet, as the form has
/// it when "Find…" is pressed.
fn profile(fake: &FakeHttps) -> Connection {
    let mut c = Connection::new(Kind::AzureLogs);
    c.id = "new".into();
    c.endpoint = Some(fake.url());
    c.tls_ca = Some(fake.ca_file().display().to_string());
    c
}

/// An engine that gets its tokens from `az`, with no profile of its own: "Find…" brings the
/// form's.
struct Rig {
    h: Harness,
    fake: FakeHttps,
    az: FakeAz,
    dir: tempfile::TempDir,
}

fn rig(fake: FakeHttps) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let az = FakeAz::new();
    let mut o = options(dir.path(), Vec::new(), Vec::new());
    o.settings.azure_cli = Some(az.path());
    Rig { h: Harness::start(o, answers("unused")), fake, az, dir }
}

/// Finds the targets for `conn` as find `find` and waits for the answer.
fn find(h: &mut Harness, find: u64, conn: Connection, ssh: Vec<SshProfile>) -> Result<AzureResources, DbError> {
    h.send(Command::FindAzureTargets { find, connection: Box::new(conn), ssh, scripts: Vec::new() });
    match h.wait_for(T, |e| matches!(e, Event::AzureTargets { find: f, .. } if *f == find)) {
        Event::AzureTargets { result, .. } => result,
        _ => unreachable!(),
    }
}

fn failed(r: Result<AzureResources, DbError>) -> String {
    r.expect_err("the find failed").to_string()
}

// ---------------------------------------------------------------------------------------------
// Requests and answers

/// One POST to Resource Graph's query of resources, with the ARM token `az` gave for the
/// profile's tenant, and the body exactly as below. The rows become targets by name, with the
/// ID of their kind; one without such an ID is left out.
#[test]
fn find_asks_resource_graph_as_documented() {
    let fake = FakeHttps::start(|_| {
        page(vec![row("shop-ws", true, WS), row("Api", false, APP), row("no-id", false, ""), row("legacy", false, "not-a-guid")], 4, None)
    });
    let mut r = rig(fake);
    let mut c = profile(&r.fake);
    c.tenant = Some(TENANT.into());
    let list = find(&mut r.h, 1, c, Vec::new()).unwrap();

    let reqs = r.fake.requests();
    assert_eq!(reqs.len(), 1);
    let q = &reqs[0];
    assert_eq!((q.method.as_str(), q.path.as_str()), ("POST", PATH));
    let mut names: Vec<String> = q.headers.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    names.sort();
    assert_eq!(names, ["accept-encoding", "authorization", "content-length", "content-type", "host", "user-agent"], "{:?}", q.headers);
    assert_eq!(q.header("authorization"), Some(format!("Bearer {}", r.az.token(1)).as_str()));
    assert_eq!(q.header("content-type"), Some("application/json"));
    assert_eq!(q.header("accept-encoding"), Some("gzip"));
    assert_eq!(q.header("host"), Some(format!("localhost:{}", r.fake.port()).as_str()));
    assert_eq!(q.text(), FIRST, "the body exactly");
    assert_eq!(r.az.runs(), [format!("{ARM} --tenant {TENANT}")], "a token for Azure Resource Manager in the profile's tenant");
    assert_eq!(r.az.env(), ["- -"], "global Azure: az's own folder");

    let got: Vec<(&str, AzureTargetKind, &str)> = list.resources.iter().map(|t| (t.name.as_str(), t.kind, t.id.as_str())).collect();
    assert_eq!(got, [("Api", AzureTargetKind::App, APP), ("shop-ws", AzureTargetKind::Workspace, WS)], "by name, without case");
    let t = &list.resources[1];
    assert_eq!((t.resource_group.as_str(), t.subscription.as_str(), t.location.as_str()), ("shop", "11111111-0000-4000-8000-000000000001", "westeurope"));
    assert!(!list.cut);
    assert_eq!(list.total, Some(4));
    assert_eq!((list.signed_in.account.as_deref(), list.signed_in.tenant.as_deref()), (Some(ACCOUNT), Some(TENANT)));
}

/// Nothing to list is an answer, not an error: the form says what that means.
#[test]
fn nothing_listed_is_an_empty_list() {
    let mut r = rig(FakeHttps::start(|_| page(Vec::new(), 0, None)));
    let c = profile(&r.fake);
    let list = find(&mut r.h, 1, c, Vec::new()).unwrap();
    assert!(list.resources.is_empty() && !list.cut);
    assert_eq!(r.az.runs(), [ARM], "no tenant: az's default");
}

/// Azure in China: `az` is asked in its folder for that cloud for China's Resource Manager.
#[test]
fn china_asks_for_its_resource_manager() {
    let mut r = rig(FakeHttps::start(|_| page(vec![row("a", true, WS)], 1, None)));
    let mut c = profile(&r.fake);
    c.cloud = Cloud::China;
    assert_eq!(find(&mut r.h, 1, c, Vec::new()).unwrap().resources.len(), 1);
    assert_eq!(r.az.runs(), ["account get-access-token --resource https://management.chinacloudapi.cn --output json"]);
    let folder = r.dir.path().join("state").join("azure-cli").join("AzureChinaCloud");
    assert_eq!(r.az.env(), [format!("{} AzureChinaCloud", folder.display())]);
    assert_eq!(r.fake.requests()[0].path, PATH);
}

/// The pages follow `$skipToken`, each sent with the token of the one before, with the same
/// ARM token.
#[test]
fn pages_follow_the_skip_token() {
    let fake = FakeHttps::start(|q| match body_of(q)["options"]["$skipToken"].as_str() {
        None => page(vec![row("a", true, WS), row("b", false, APP)], 3, Some("ew0KICAiJGlkIjogIjEiLA0K")),
        Some("ew0KICAiJGlkIjogIjEiLA0K") => page(vec![row("c", true, "cccccccc-3333-4333-8333-cccccccccccc")], 3, None),
        Some(_) => Answer::new(500),
    });
    let mut r = rig(fake);
    let c = profile(&r.fake);
    let list = find(&mut r.h, 1, c, Vec::new()).unwrap();
    assert_eq!(list.resources.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(!list.cut);
    let reqs = r.fake.requests();
    assert_eq!(reqs.len(), 2);
    let second = body_of(&reqs[1]);
    assert_eq!(second["options"], json!({"$top": 1000, "$skipToken": "ew0KICAiJGlkIjogIjEiLA0K", "resultFormat": "objectArray"}));
    assert_eq!(second["query"], body_of(&reqs[0])["query"]);
    assert_eq!(reqs.iter().map(sig).collect::<Vec<_>>(), [Some(1), Some(1)]);
    assert_eq!(r.az.runs(), [ARM], "one token for every page");
}

/// After five pages the list stops and says it was cut, with Resource Graph's count.
#[test]
fn the_list_is_cut_after_five_pages() {
    let fake = FakeHttps::start(|q| {
        let n: u32 = body_of(q)["options"]["$skipToken"].as_str().map_or(1, |s| s.parse().unwrap());
        page(vec![row(&format!("t{n}"), true, WS)], 9999, Some(&(n + 1).to_string()))
    });
    let mut r = rig(fake);
    let c = profile(&r.fake);
    let list = find(&mut r.h, 1, c, Vec::new()).unwrap();
    assert_eq!(r.fake.requests().len(), 5, "five pages, no more");
    assert_eq!(list.resources.len(), 5);
    assert!(list.cut);
    assert_eq!(list.total, Some(9999));
}

/// A list Resource Graph cut itself, with no token for the rest, says so: by
/// `resultTruncated`, or by counting more than it sent.
#[test]
fn a_list_resource_graph_cut_says_so() {
    for (truncated, total) in [("true", 1), ("false", 5)] {
        let fake = FakeHttps::start(move |_| {
            Answer::json(200, json!({"totalRecords": total, "count": 1, "resultTruncated": truncated, "data": [row("a", true, WS)]}).to_string())
        });
        let mut r = rig(fake);
        let c = profile(&r.fake);
        let list = find(&mut r.h, 1, c, Vec::new()).unwrap();
        assert!(list.cut, "{truncated} {total}");
        assert_eq!((list.resources.len(), list.total, r.fake.requests().len()), (1, Some(total), 1));
    }
}

// ---------------------------------------------------------------------------------------------
// Errors

/// A token Resource Manager refuses is renewed once and the page asked again; refused again,
/// the error says to sign in again, for whom, and never holds a token.
#[test]
fn a_refused_token_is_renewed_once() {
    let fake = FakeHttps::start(|q| match sig(q) {
        Some(1) => error(401, "ExpiredAuthenticationToken", "The access token expiry UTC time is earlier than current UTC time."),
        _ => page(vec![row("a", true, WS)], 1, None),
    });
    let mut r = rig(fake);
    let c = profile(&r.fake);
    assert_eq!(find(&mut r.h, 1, c, Vec::new()).unwrap().resources.len(), 1);
    assert_eq!(r.fake.requests().iter().map(sig).collect::<Vec<_>>(), [Some(1), Some(2)]);
    assert_eq!(r.az.runs().len(), 2);

    let mut r = rig(FakeHttps::start(|_| error(401, "InvalidAuthenticationToken", "The access token is invalid.")));
    let mut c = profile(&r.fake);
    c.tenant = Some(TENANT.into());
    let e = failed(find(&mut r.h, 1, c, Vec::new()));
    assert_eq!(r.fake.requests().len(), 2, "once more with a new token, no more");
    assert!(e.contains("Azure Resource Manager did not accept the sign-in token for ann@contoso.com (401 InvalidAuthenticationToken)"), "{e}");
    assert!(e.contains(&format!("`az login --tenant {TENANT}`")), "{e}");
    assert!(e.contains("Azure said: The access token is invalid."), "{e}");
    assert!(!e.contains(&r.az.claims) && !e.contains("sig-"), "no token in {e}");
}

/// Refusals in words of their own: what Resource Graph lists, and that the ID can be typed;
/// with its code and message, and never the token. A refusal for the quota waits once and asks
/// again (the answer names no wait, so the engine's own of a few seconds); the second is the
/// error.
#[test]
fn refusals_say_what_resource_graph_lists() {
    for (answer, want) in [
        (
            error(403, "AuthorizationFailed", "The client does not have authorization to perform action 'Microsoft.ResourceGraph/resources/read'."),
            "Azure Resource Graph refused to list what ann@contoso.com can read (403 AuthorizationFailed). It lists only the App Insights resources and \
             workspaces the account has at least Reader on; the ID can still be typed into the form. Azure said: The client does not have authorization",
        ),
        (
            Answer::json(
                400,
                json!({"error": {"code": "BadRequest", "message": "Please provide below info when asking for support",
                        "details": [{"code": "InvalidQuery", "message": "Query is invalid. Please refer to the documentation."}]}})
                .to_string(),
            ),
            "Azure Resource Graph answered 400 BadRequest; the ID can still be typed into the form. Azure said: Please provide below info when asking \
             for support Query is invalid.",
        ),
        (error(429, "RateLimiting", "Client application has been throttled."), "Azure Resource Graph is throttling the account's requests (429 RateLimiting)"),
        (Answer::new(502), "Azure Resource Graph answered 502; the ID can still be typed into the form."),
        (Answer::json(200, r#"{"data": {"columns": [], "rows": []}}"#), "The answer of Azure Resource Graph was not in its form"),
    ] {
        let mut r = rig(FakeHttps::start(move |_| answer.clone()));
        let c = profile(&r.fake);
        let e = failed(find(&mut r.h, 1, c, Vec::new()));
        assert!(e.contains(want), "{e}\nwants {want}");
        assert!(!e.contains(&r.az.claims) && !e.contains("sig-"), "no token in {e}");
        let asked = if e.contains("throttling") { 2 } else { 1 };
        assert_eq!(r.fake.requests().len(), asked, "{e}: not asked again");
    }
}

/// An endpoint the profile may not name is refused before `az` is asked for a token, and no
/// request goes anywhere.
#[test]
fn an_endpoint_elsewhere_is_refused_before_az_runs() {
    let mut r = rig(FakeHttps::start(|_| Answer::new(500)));
    let mut c = profile(&r.fake);
    c.endpoint = Some(format!("https://graph.example:{}", r.fake.port()));
    let e = failed(find(&mut r.h, 1, c, Vec::new()));
    assert!(e.contains("the endpoint cannot be used"), "{e}");
    assert!(r.az.runs().is_empty() && r.fake.requests().is_empty());
}

/// The ARM token is kept apart from the query API's: a connection test after a find asks `az`
/// for Log Analytics, and its query goes with that token, not the ARM one.
#[test]
fn the_arm_token_is_not_the_query_apis() {
    let fake = FakeHttps::start(|q| {
        if q.path == PATH {
            page(vec![row("a", true, WS)], 1, None)
        } else {
            Answer::file(200, std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs/print-la.json")).gzip()
        }
    });
    let mut r = rig(fake);
    let c = profile(&r.fake);
    find(&mut r.h, 1, c.clone(), Vec::new()).unwrap();
    let mut c = c;
    c.workspace = Some(WS.into());
    r.h.send(Command::Test { test: 2, connection: Box::new(c), ssh: Vec::new(), scripts: Vec::new(), password: None });
    let done = r.h.wait_for(T, |e| matches!(e, Event::TestDone { test: 2, .. }));
    let Event::TestDone { result, .. } = done else { unreachable!() };
    result.unwrap();
    assert_eq!(r.az.runs(), [ARM, "account get-access-token --resource https://api.loganalytics.io --output json"]);
    let reqs = r.fake.requests();
    assert_eq!((reqs[0].path.as_str(), sig(&reqs[0])), (PATH, Some(1)));
    assert_eq!((reqs[1].path.clone(), sig(&reqs[1])), (format!("/v1/workspaces/{WS}/query"), Some(2)));
}

// ---------------------------------------------------------------------------------------------
// Cancel and the way there

/// A cancel drops the request under way: its connection ends, and no answer comes.
#[test]
fn a_cancel_drops_the_find() {
    let mut r = rig(FakeHttps::start(|_| page(vec![row("a", true, WS)], 1, None).stall()));
    let c = profile(&r.fake);
    r.h.send(Command::FindAzureTargets { find: 7, connection: Box::new(c), ssh: Vec::new(), scripts: Vec::new() });
    assert!(r.fake.wait_for(|f| f.requests().len() == 1), "the request went");
    r.h.send(Command::CancelFindAzureTargets { find: 7 });
    assert!(r.fake.wait_for(|f| f.ended() == 1), "its connection ended");
    while let Some(e) = r.h.next(Duration::from_millis(500)) {
        assert!(!matches!(e, Event::AzureTargets { .. }), "no answer after a cancel");
    }
    // A cancel of a find that is over is nothing.
    r.h.send(Command::CancelFindAzureTargets { find: 7 });
    assert!(r.h.next(Duration::from_millis(200)).is_none());
}

/// Behind the form's SSH profile, `localhost` is the SSH host's own, so a loopback endpoint is
/// refused before `az` is asked for the ARM token. Without an endpoint the request goes through
/// the SSH host to the cloud's Resource Manager. The test's SSH server forwards only its
/// `localhost` port to the fake server and refuses a channel anywhere else without opening it,
/// so nothing reaches Azure: the find fails at the channel to Resource Manager, and the fake
/// server saw nothing.
#[test]
fn behind_ssh_it_goes_to_resource_manager_not_the_loopback_endpoint() {
    let fake = FakeHttps::start(|_| page(vec![row("a", true, WS)], 1, None));
    let server = Server::start(Spec { forward: Some(fake.port()), ..Spec::new(Login::Password("pw-ssh")) });
    let az = FakeAz::new();
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), Vec::new(), Vec::new());
    o.settings.azure_cli = Some(az.path());
    let mut h = Harness::start(
        o,
        Box::new(|k| match k {
            PromptKind::HostKey(_) => Reply::HostKey(HostKeyDecision::AcceptOnce),
            PromptKind::SshPassword { .. } => Reply::Secret { secret: Secret::new("pw-ssh"), remember: false },
            _ => Reply::Cancel,
        }),
    );
    let mut c = profile(&fake);
    c.ssh = Some("bastion".into());
    let bastion = SshProfile {
        name: "bastion".into(),
        host: "127.0.0.1".into(),
        user: Some("tester".into()),
        port: Some(server.port),
        auth: SshAuth::Password,
        key: None,
        jump: None,
        via: Default::default(),
        before: None,
    };
    let e = failed(find(&mut h, 1, c.clone(), vec![bastion.clone()]));
    assert!(e.contains("the endpoint cannot be used: behind the SSH profile \"bastion\", localhost is the SSH host's own"), "{e}");
    assert!(az.runs().is_empty() && h.asked.is_empty(), "before az and the SSH host are asked: {:?}", h.asked);

    c.endpoint = None;
    let e = failed(find(&mut h, 2, c, vec![bastion]));
    assert!(h.asked.iter().any(|a| a == "ssh password"), "through the SSH host: {:?}", h.asked);
    assert!(e.contains("management.azure.com"), "a channel to Resource Manager: {e}");
    assert!(fake.requests().is_empty() && fake.connections() == 0, "nothing reached the loopback endpoint");
    assert!(!e.contains(&az.claims) && !e.contains("sig-"), "no token in {e}");
}
