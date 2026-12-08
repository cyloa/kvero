//! The connection form for Azure Monitor Logs (PLAN-APPINSIGHTS section 8): the target and its
//! ID in place of a server, the hint where the ID is found, the Azure CLI's sign-in, the time
//! range and timeout of new tabs, and the Azure cloud, account, tenant, endpoint and CA file
//! under "Advanced"; what it refuses, what it writes into the file (whose comments stay), and the
//! steps of a connection test. The engine is played by hand: no test here reaches Azure or
//! runs `az`.

use kvero_core::config::{AzureTarget, Cloud, Connection, ConnectionsFile};
use kvero_core::driver::{Engine, TimeRange};

use super::*;

/// The IDs of the test resources of PLAN-APPINSIGHTS A0; nothing here reaches them.
const APP_ID: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
const WORKSPACE: &str = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";

/// A file written by hand, with comments on lines of their own and after values: a database
/// and an App Insights profile that names everything the form shows.
const COMMENTED: &str = "# Kvero's connections, kept by hand as well.\n\n\
[[connection]]\nid = \"shop\"\nname = \"Shop DB\"  # the shop's own database\nengine = \"postgres\"\nhost = \"db.shop\"\n\n\
# Telemetry of the shop, read through Azure Monitor.\n\
[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\n\
app_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"  # the App Insights resource's Application ID\n\
timespan = \"PT4H\"  # four hours unless the tab says otherwise\nwait = 300\ntenant = \"contoso.onmicrosoft.com\"\n\
endpoint = \"https://127.0.0.1:8443\"  # a test server\ntls_ca = \"$DIR/ca.pem\"\n";

fn on_disk(r: &Rig) -> String {
    std::fs::read_to_string(&r.conns().path).unwrap()
}

/// Opens a new connection's form and chooses Azure Monitor Logs, the last engine.
fn new_form(r: &mut Rig) {
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    for _ in 0..4 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    assert_eq!(r.modal::<ConnForm>().draft.engine, Engine::AzureLogs);
}

/// Opens the form of profile `id`, as F2 in the sidebar does.
fn edit(r: &mut Rig, id: &str) {
    r.sidebar_select(Row::Conn { id: id.into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    assert!(r.top::<ConnForm>().is_some(), "the form opens; notice {:?}", r.notice());
}

/// Moves the keyboard with Tab to the field labelled `label`.
fn tab_to_field(r: &mut Rig, label: &str) {
    for _ in 0..40 {
        if r.modal::<ConnForm>().focused_field() == Some(label) {
            return;
        }
        r.key(NamedKey::Tab, NONE);
    }
    panic!("Tab never reaches {label}");
}

/// Types `text` into the field labelled `label` in place of what it held (Tab selects it).
fn type_into(r: &mut Rig, label: &str, text: &str) {
    tab_to_field(r, label);
    r.type_text(text);
}

/// What the field labelled `label` shows, and the message under it.
fn shown(r: &Rig, label: &str) -> (String, Option<String>) {
    let (value, message) = r.modal::<ConnForm>().field(label).unwrap_or_else(|| panic!("no field {label}"));
    (value, message.map(str::to_string))
}

/// The Tab stops after the one with the keyboard, fields and buttons by their labels, up to the
/// Test button.
fn tab_stops(r: &mut Rig) -> Vec<String> {
    let mut stops = Vec::new();
    for _ in 0..40 {
        r.key(NamedKey::Tab, NONE);
        let f = r.modal::<ConnForm>();
        let stop = f.focused_field().or(f.focused_button()).unwrap_or("?").to_string();
        stops.push(stop.clone());
        if stop == "Test" {
            return stops;
        }
    }
    panic!("Tab never reaches Test: {stops:?}");
}

fn save(r: &mut Rig) {
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
}

/// The last connection test the form sent: its number and profile, and whether a secret went
/// with it.
fn last_test(rec: &Recorder) -> (u64, Connection, bool) {
    rec.0
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::Test { test, connection, password, .. } => Some((*test, (**connection).clone(), password.is_some())),
            _ => None,
        })
        .expect("a test was sent")
}

/// Azure Monitor Logs has no server to name: after the connection's own fields come the target,
/// the Azure CLI's sign-in, the ID across the form with the hint where it is found while it is
/// empty, the time range and the timeout; then SSH and MCP, and the Azure cloud, account and
/// tenant under "Advanced". No host, port, database, user, password, TLS or read-only switch. The target can
/// be chosen after the ID is typed: the ID stays, the label and the hint follow the target.
#[test]
fn the_fields_follow_the_target() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    new_form(&mut r);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Engine"), "the form was laid out again around the choice");
    assert_eq!(
        tab_stops(&mut r),
        [
            "Environment", "Name", "Group", "Target", "Sign-in", "Application ID", "Time range of new tabs", "Server timeout in seconds", "SSH",
            "SSH profile…", "MCP", "Azure cloud", "Account", "Tenant", "Test"
        ]
    );
    assert_eq!(shown(&r, "Azure cloud").0, "Global Azure");
    let labels: Vec<String> = r.modal::<ConnForm>().labels().into_iter().map(str::to_string).collect();
    for server in ["Host and port", "Port", "Database", "User", "Password", "TLS", "Read only", "API endpoint", "CA certificates"] {
        assert!(!labels.iter().any(|l| l == server), "{server} in {labels:?}");
    }
    assert_eq!(shown(&r, "Target").0, "App Insights resource");
    assert_eq!(shown(&r, "Sign-in").0, "Entra ID (Azure CLI)", "the only way");
    let (id, hint) = shown(&r, "Application ID");
    assert_eq!(id, "");
    assert_eq!(
        hint.as_deref(),
        Some("On the App Insights resource's \"API Access\" page, or from: az monitor app-insights component show --app <name> -g <group> --query appId")
    );

    // The ID first, then the target it is of. With an ID typed, the hint goes.
    type_into(&mut r, "Application ID", WORKSPACE);
    assert_eq!(shown(&r, "Application ID").1, None);
    tab_to_field(&mut r, "Target");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Target"), "the keyboard stays on the choice");
    assert_eq!(shown(&r, "Target").0, "Log Analytics workspace");
    assert!(r.modal::<ConnForm>().field("Application ID").is_none());
    assert_eq!(shown(&r, "Workspace ID"), (WORKSPACE.to_string(), None));
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Workspace ID"), "in the ID's place");
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(shown(&r, "Workspace ID"), (String::new(), Some("On the workspace's \"Overview\" page, as \"Workspace ID\"".to_string())));
    r.type_text(WORKSPACE);
    let draft = r.modal_mut::<ConnForm>().read();
    assert_eq!((draft.azure_target(), draft.app_id), (Some(AzureTarget::Workspace(WORKSPACE.into())), None));

    // The other way, the ID still there.
    tab_to_field(&mut r, "Target");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "Application ID").0, WORKSPACE);
}

/// Save and Test are refused, at the field, for a missing ID (with where it is found), an ID
/// that is no GUID, and a timeout of no seconds or more than Azure waits; nothing is written
/// or sent. Mended, the profile is saved.
#[test]
fn a_missing_or_wrong_id_and_a_timeout_out_of_range_are_refused() {
    let Some(mut r) = Rig::builder().connections(COMMENTED).scripted() else { return };
    let rec = r.rec.clone();
    let before = on_disk(&r);
    new_form(&mut r);
    type_into(&mut r, "Name", "Shop logs");
    save(&mut r);
    assert!(r.top::<ConnForm>().is_some(), "not saved");
    assert_eq!(
        shown(&r, "Application ID").1.as_deref(),
        Some(
            "missing; on the App Insights resource's \"API Access\" page, or from: az monitor app-insights component show --app <name> -g <group> --query appId"
        )
    );

    type_into(&mut r, "Application ID", "aaaaaaaa-1111-4111-8111");
    save(&mut r);
    assert_eq!(shown(&r, "Application ID").1.as_deref(), Some("not an ID: a GUID such as aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa"));

    type_into(&mut r, "Application ID", APP_ID);
    for wrong in ["601", "0"] {
        type_into(&mut r, "Server timeout in seconds", wrong);
        save(&mut r);
        assert!(r.top::<ConnForm>().is_some(), "{wrong} is not saved");
        assert_eq!(shown(&r, "Server timeout in seconds").1.as_deref(), Some("a number of seconds from 1 to 600"), "{wrong}");
        assert_eq!(shown(&r, "Application ID").1, None, "the ID is fine now");
    }
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert!(commands(&rec, "Test").is_empty(), "a test is refused alike");
    assert_eq!(on_disk(&r), before, "nothing written");

    type_into(&mut r, "Server timeout in seconds", "600");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    let text = on_disk(&r);
    assert!(text.contains(&format!("name = \"Shop logs\"\nengine = \"azure-logs\"\napp_id = \"{APP_ID}\"\nwait = 600\n")), "{text}");
}

/// A new profile goes into the file through the config writer: the comments of the file stay
/// where they were, and the new table names the engine, the target's ID under its key, the
/// time range and timeout chosen and the tenant, and nothing of a server. Read back, from
/// memory, from the file and in the form, it is what was typed.
#[test]
fn a_new_profile_is_saved_with_the_files_comments_kept() {
    let Some(mut r) = Rig::builder().connections(COMMENTED).scripted() else { return };
    let before = on_disk(&r);
    new_form(&mut r);
    type_into(&mut r, "Name", "Shop logs");
    tab_to_field(&mut r, "Target");
    r.key(NamedKey::ArrowRight, NONE);
    type_into(&mut r, "Workspace ID", WORKSPACE);
    tab_to_field(&mut r, "Time range of new tabs");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 12 hours");
    type_into(&mut r, "Server timeout in seconds", "300");
    type_into(&mut r, "Tenant", "contoso.onmicrosoft.com");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());

    let text = on_disk(&r);
    assert!(text.starts_with(before.trim_end()), "what was there stays as it was, comments and all:\n{text}");
    let id = r.conns().list().last().unwrap().id.clone();
    let table = format!(
        "[[connection]]\nid = \"{id}\"\nname = \"Shop logs\"\nengine = \"azure-logs\"\ntenant = \"contoso.onmicrosoft.com\"\nworkspace = \"{WORKSPACE}\"\ntimespan = \"PT12H\"\nwait = 300\n"
    );
    assert!(text.ends_with(&table), "{text}");

    let c = r.conns().get(&id).unwrap();
    assert_eq!(c.azure_target(), Some(AzureTarget::Workspace(WORKSPACE.into())));
    assert_eq!((c.timespan, c.wait, c.tenant.as_deref()), (TimeRange::parse("PT12H"), Some(300), Some("contoso.onmicrosoft.com")));
    assert_eq!(ConnectionsFile::parse(&text).unwrap().connection(&id), Some(&c), "the next start reads the same");

    edit(&mut r, &id);
    assert_eq!(shown(&r, "Target").0, "Log Analytics workspace");
    assert_eq!(shown(&r, "Workspace ID").0, WORKSPACE);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 12 hours");
    assert_eq!(shown(&r, "Server timeout in seconds").0, "300");
    assert_eq!(shown(&r, "Tenant").0, "contoso.onmicrosoft.com");
}

/// A profile in Azure in China: the cloud chosen under "Advanced" goes into the file as
/// `cloud = "china"` and comes back in the form; a test connects to that cloud's API host. An
/// endpoint of global Azure's API is refused at its field in China, saying which `cloud` reaches
/// it, and nothing is written or tested.
#[test]
fn a_profile_in_azure_in_china() {
    let away = format!(
        "[[connection]]\nid = \"cn\"\nname = \"China logs\"\nengine = \"azure-logs\"\nworkspace = \"{WORKSPACE}\"\nendpoint = \"https://api.loganalytics.io\"\n"
    );
    let Some(mut r) = Rig::builder().connections(&away).scripted() else { return };
    let rec = r.rec.clone();
    new_form(&mut r);
    type_into(&mut r, "Name", "Shop logs CN");
    tab_to_field(&mut r, "Target");
    r.key(NamedKey::ArrowRight, NONE);
    type_into(&mut r, "Workspace ID", WORKSPACE);
    tab_to_field(&mut r, "Azure cloud");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Azure cloud"), "the keyboard stays on the choice");
    assert_eq!(shown(&r, "Azure cloud").0, "Azure in China (21Vianet)");
    assert_eq!(shown(&r, "Workspace ID").0, WORKSPACE, "laid out again, the ID stays");

    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let (_, c, _) = last_test(&rec);
    assert_eq!((c.cloud, c.azure_target()), (Cloud::China, Some(AzureTarget::Workspace(WORKSPACE.into()))));
    let steps: Vec<String> = r.modal::<ConnForm>().steps().iter().map(|s| s.label.clone()).collect();
    assert_eq!(steps, ["Sign-in token", "Connection to api.loganalytics.azure.cn", "Test query (print 1)"]);

    // Back to global Azure and to China again: the test was of the other cloud, and goes.
    tab_to_field(&mut r, "Azure cloud");
    r.key(NamedKey::ArrowLeft, NONE);
    assert!(r.modal::<ConnForm>().steps().is_empty(), "{:?}", r.modal::<ConnForm>().steps());
    r.key(NamedKey::ArrowRight, NONE);
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    let id = r.conns().list().last().unwrap().id.clone();
    assert!(on_disk(&r).ends_with(&format!("workspace = \"{WORKSPACE}\"\ncloud = \"china\"\n")), "{}", on_disk(&r));
    assert_eq!(r.conns().get(&id).unwrap().cloud, Cloud::China);
    edit(&mut r, &id);
    assert_eq!(shown(&r, "Azure cloud").0, "Azure in China (21Vianet)");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());

    // Global Azure's API as the endpoint: fine there, refused in China.
    let before = on_disk(&r);
    edit(&mut r, "cn");
    assert_eq!(shown(&r, "API endpoint"), ("https://api.loganalytics.io".to_string(), None));
    tab_to_field(&mut r, "Azure cloud");
    r.key(NamedKey::ArrowRight, NONE);
    save(&mut r);
    assert!(r.top::<ConnForm>().is_some(), "not saved");
    let why = shown(&r, "API endpoint").1.unwrap_or_default();
    assert!(why.contains("in Azure in China (21Vianet) would be sent to api.loganalytics.io") && why.ends_with("which cloud = \"global\" chooses"), "{why}");
    let tests = commands(&rec, "Test").len();
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert_eq!(commands(&rec, "Test").len(), tests, "a test is refused alike");
    assert_eq!(on_disk(&r), before, "nothing written");
}

/// A profile written by hand opens in the form (it used to be refused) with everything it
/// names, the endpoint and the CA file under "Advanced" as it has them; a change to the time
/// range and the timeout changes those two values in the file and nothing else, their
/// comments included.
#[test]
fn an_existing_profile_opens_and_saves() {
    let Some(mut r) = Rig::builder().connections(COMMENTED).scripted() else { return };
    let before = on_disk(&r);
    edit(&mut r, "logs");
    assert_eq!(r.modal::<ConnForm>().editing.as_deref(), Some("logs"));
    assert_eq!(shown(&r, "Target").0, "App Insights resource");
    assert_eq!(shown(&r, "Application ID").0, APP_ID);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 4 hours");
    assert_eq!(shown(&r, "Server timeout in seconds").0, "300");
    assert_eq!(shown(&r, "Tenant").0, "contoso.onmicrosoft.com");
    assert_eq!(shown(&r, "API endpoint").0, "https://127.0.0.1:8443");
    assert_eq!(shown(&r, "CA certificates").0, r.dir.path().join("ca.pem").display().to_string());
    let labels = r.modal::<ConnForm>().labels();
    assert_eq!(labels[labels.len() - 5..], ["Azure cloud", "Account", "Tenant", "API endpoint", "CA certificates"], "under Advanced, last");

    // From four hours to "set in query", past the longer presets.
    tab_to_field(&mut r, "Time range of new tabs");
    for _ in 0..7 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    assert_eq!(shown(&r, "Time range of new tabs").0, "Set in query");
    type_into(&mut r, "Server timeout in seconds", "60");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    let want = before.replace("timespan = \"PT4H\"", "timespan = \"query\"").replace("wait = 300", "wait = 60");
    assert_eq!(on_disk(&r), want);
    let c = r.conns().get("logs").unwrap();
    assert_eq!((c.timespan, c.wait), (Some(TimeRange::Query), Some(60)));
}

/// Chooses the engine `last` (Azure Monitor Logs) or the first (PostgreSQL) from the engine's
/// list, as a hand does: Space opens it, End or Home goes to the option, Enter takes it.
fn choose_engine(r: &mut Rig, last: bool) {
    tab_to_field(r, "Engine");
    r.key(NamedKey::Space, NONE);
    r.key(if last { NamedKey::End } else { NamedKey::Home }, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.modal::<ConnForm>().draft.engine, if last { Engine::AzureLogs } else { Engine::Postgres });
}

/// Another engine chosen by mistake, then the first one again, leaves the profile as it was:
/// a read-only PostgreSQL profile taken to Azure Monitor Logs and back still shows its server,
/// database, user and TLS mode with "Read only" ticked, and an App Insights profile taken to
/// PostgreSQL and back its target, ID, time range, timeout, tenant, endpoint and CA file.
/// Saved, neither changes a byte of the file. The form keeps what the other engine has no use
/// for while it is open, and only what is saved leaves it out.
#[test]
fn another_engine_and_back_keeps_the_profile() {
    let report = "\n[[connection]]\nid = \"report\"\nname = \"Shop reports\"\nenv = \"prod\"\nengine = \"postgres\"\nhost = \"db.shop\"\nport = 6432\n\
        database = \"shop\"\nuser = \"report\"\nread_only = true\ntls = \"require\"\n";
    let Some(mut r) = Rig::builder().connections(&format!("{COMMENTED}{report}")).scripted() else { return };
    let before = on_disk(&r);
    let server = |r: &Rig| -> Vec<String> { ["Host and port", "Port", "Database", "User", "TLS", "Read only"].map(|l| shown(r, l).0).to_vec() };
    edit(&mut r, "report");
    let as_it_was = server(&r);
    assert_eq!(as_it_was, ["db.shop", "6432", "shop", "report", "require", "true"]);
    choose_engine(&mut r, true);
    assert!(r.modal::<ConnForm>().field("Read only").is_none(), "Azure Monitor Logs has none");
    choose_engine(&mut r, false);
    assert_eq!(server(&r), as_it_was, "the server's fields after a visit to Azure Monitor Logs");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(on_disk(&r), before, "saved as it was");
    assert!(r.conns().get("report").unwrap().read_only);

    let azure = |r: &Rig| -> Vec<String> {
        ["Target", "Application ID", "Time range of new tabs", "Server timeout in seconds", "Tenant", "API endpoint", "CA certificates"]
            .map(|l| shown(r, l).0)
            .to_vec()
    };
    edit(&mut r, "logs");
    let as_it_was = azure(&r);
    choose_engine(&mut r, false);
    assert!(r.modal::<ConnForm>().field("Application ID").is_none(), "PostgreSQL has none");
    choose_engine(&mut r, true);
    assert_eq!(azure(&r), as_it_was, "the target and the rest after a visit to PostgreSQL");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(on_disk(&r), before, "saved as it was");
}

/// The time range offers the presets and "set in query", one day for a profile that names
/// none; a range of the profile's own that is no preset is offered too and kept as written.
/// The timeout shows 180 for a profile that names none, and neither default is written.
#[test]
fn the_time_range_and_the_timeout() {
    let odd = format!("[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WORKSPACE}\"\ntimespan = \"pt90m\"\n");
    let Some(mut r) = Rig::builder().connections(&odd).scripted() else { return };
    edit(&mut r, "logs");
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 90 minutes");
    assert_eq!(shown(&r, "Server timeout in seconds").0, "180");
    tab_to_field(&mut r, "Time range of new tabs");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Set in query", "the profile's own comes after the list");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 90 minutes");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(on_disk(&r), odd, "kept as written, and no timeout added");

    // A new profile: the last day, the list from half an hour on; the defaults stay out of
    // the file, also the timeout typed as it was.
    new_form(&mut r);
    assert_eq!(shown(&r, "Time range of new tabs").0, "Last 24 hours");
    tab_to_field(&mut r, "Time range of new tabs");
    let mut seen = vec![shown(&r, "Time range of new tabs").0];
    for _ in 0..5 {
        r.key(NamedKey::ArrowLeft, NONE);
        seen.push(shown(&r, "Time range of new tabs").0);
    }
    assert_eq!(seen, ["Last 24 hours", "Last 12 hours", "Last 4 hours", "Last hour", "Last 30 minutes", "Last 30 minutes"]);
    for _ in 0..4 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    type_into(&mut r, "Server timeout in seconds", "180");
    type_into(&mut r, "Name", "Shop logs");
    type_into(&mut r, "Application ID", APP_ID);
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    let text = on_disk(&r);
    assert!(text.ends_with(&format!("name = \"Shop logs\"\nengine = \"azure-logs\"\napp_id = \"{APP_ID}\"\n")), "{text}");
    let c = r.conns().list().last().unwrap().clone();
    assert_eq!((c.timespan(), c.wait()), (TimeRange::default(), 180));
}

/// "Test" sends the profile without a secret (`az` gives the token) and shows the token first,
/// then the connection to the API host (the profile's endpoint here) and the query that proves
/// the target; one that got through says the target, and under it whom `az` signed in as. A
/// test that fails at the token says why, and that nothing after it was reached.
#[test]
fn a_test_gets_the_token_then_queries_the_target() {
    let Some(mut r) = Rig::builder().connections(COMMENTED).scripted() else { return };
    let rec = r.rec.clone();
    edit(&mut r, "logs");
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let (test, c, secret) = last_test(&rec);
    assert!(!secret, "no secret goes with the test");
    assert_eq!((c.engine, c.azure_target(), c.auth), (Engine::AzureLogs, Some(AzureTarget::App(APP_ID.into())), DbAuth::EntraCli));
    let steps = |r: &Rig| -> Vec<(String, StepState)> { r.modal::<ConnForm>().steps().iter().map(|s| (s.label.clone(), s.state)).collect() };
    let step = |l: &str, s: StepState| (l.to_string(), s);
    assert_eq!(
        steps(&r),
        [
            step("Sign-in token", StepState::Running),
            step("Connection to 127.0.0.1:8443", StepState::NotReached),
            step("Test query (print 1)", StepState::NotReached)
        ]
    );
    for passed in [Stage::Token, Stage::Tcp, Stage::Tls, Stage::Query] {
        r.event(Event::TestStep { test, passed });
    }
    let signed_in = kvero_engine::SignedIn { account: Some("ann@contoso.com".into()), tenant: Some("72f988bf-86f1-41af-91ab-2d7cd011db47".into()) };
    let info = kvero_engine::SessionInfo {
        engine: Engine::AzureLogs,
        server_version: None,
        database: None,
        schema: None,
        tls: true,
        legacy_tls: false,
        signed_in: Some(signed_in),
    };
    r.event(Event::TestDone { test, result: Ok(info) });
    let done = r.modal::<ConnForm>().steps().last().unwrap().clone();
    assert_eq!(done.label, format!("Connected to App Insights {APP_ID}"));
    assert_eq!(done.detail.as_deref(), Some("signed in as ann@contoso.com (tenant 72f988bf-86f1-41af-91ab-2d7cd011db47)"), "under it: too long for one line");
    assert_eq!(steps(&r).iter().filter(|(_, s)| *s == StepState::Passed).count(), 5);

    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let (test, _, _) = last_test(&rec);
    let why = "The Azure CLI is not signed in: run az login --tenant contoso.onmicrosoft.com";
    r.event(Event::TestDone { test, result: Err(DbError::new(Stage::Token, why)) });
    assert!(r.top::<ConnForm>().is_some(), "no dialog over the form");
    let f = r.modal::<ConnForm>();
    assert_eq!((f.steps()[0].state, f.steps()[0].detail.as_deref()), (StepState::Failed, Some(why)));
    assert!(f.steps()[1..].iter().all(|s| s.state == StepState::NotReached));
}
