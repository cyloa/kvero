//! A KQL semantic error, which names no place, on the real engine against a fake query API and
//! a fake Azure CLI (never Azure): the name it quotes is marked in the editor, and Messages says
//! where it is and, once the schema is read, what may have been meant: a column's name in
//! another case, or what this target calls a name of App Insights' other naming. A block in that
//! naming is rewritten in the target's names from the editor's menu (Shift+F10) or the messages'
//! menu, in one edit Ctrl+Z undoes, and does not run.
//!
//! Unix only: the fake `az` is a shell script.
#![cfg(unix)]

use std::path::Path;

use kvero_testkit::{Answer, FakeHttps};

use super::azure_logs::{WS, fake_az, recorded};
use super::*;

const APP: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";

/// The query a request sent, `None` for the metadata's GET.
fn query_of(req: &kvero_testkit::Recorded) -> Option<String> {
    serde_json::from_slice::<Value>(&req.body).ok()?.get("query")?.as_str().map(str::to_string)
}

/// A 400 with a semantic error, as the server words it (`err-semantic-la.json`): the operator,
/// what it looked for and the name.
fn semantic(operator: &str, what: &str, name: &str) -> Answer {
    let inner = format!("'{operator}' operator: Failed to resolve {what} expression named '{name}'");
    let body = serde_json::json!({ "error": { "message": "The request had some invalid properties", "code": "BadArgumentError",
        "innererror": { "code": "SemanticError", "message": "A semantic error occurred.", "innererror": { "code": "SEM0100", "message": inner } } } });
    Answer::json(400, body.to_string())
}

/// The fake API for a workspace (`meta-la-cut.json`) or an App Insights resource
/// (`meta-ai.json`), answering a query that writes a name the target does not have with the
/// error the server gives for it.
pub(super) fn fake(workspace: bool) -> FakeHttps {
    FakeHttps::start(move |req| match query_of(req) {
        None => recorded(if workspace { "meta-la-cut.json" } else { "meta-ai.json" }),
        Some(q) if q.starts_with("Usage |") => recorded("usage-la.json"),
        Some(q) if q.contains("timegenerated") => semantic("where", "column or scalar", "timegenerated"),
        Some(q) if workspace && q.starts_with("requests") => semantic("where", "table or column", "requests"),
        Some(q) if !workspace && q.starts_with("AppRequests") => semantic("take", "table or column", "AppRequests"),
        Some(_) => recorded("q-data.json"),
    })
}

/// The app with one tab on the fake API's workspace, or its App Insights resource.
pub(super) fn rig(fake: &FakeHttps, az_dir: &Path, workspace: bool) -> Option<Rig> {
    let target = if workspace { format!("workspace = \"{WS}\"") } else { format!("app_id = \"{APP}\"") };
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\n{target}\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir)), ..Settings::default() };
    Rig::builder().connections(&logs).settings(settings).start()
}

fn messages(r: &Rig) -> Vec<String> {
    r.tab().messages().lines.iter().map(|l| l.text.clone()).collect()
}

/// The queries the fake API was sent, the tree's `Usage` left out.
fn queries(fake: &FakeHttps) -> usize {
    fake.requests().iter().filter(|r| query_of(r).is_some_and(|q| !q.starts_with("Usage |"))).count()
}

/// A column written in another case: marked where it stands, the place in Messages, and the
/// column's name once the table's columns are read.
#[test]
fn a_slip_of_a_name_is_marked_and_named() {
    let fake = fake(true);
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = rig(&fake, az_dir.path(), true) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("// timegenerated, as typed\nAppRequests\n| where timegenerated > ago(1h)");
    let (from, to, _) = r.tab().editor().error().expect("the name is marked in the editor");
    assert_eq!((from.line, from.index, to.line, to.index), (2, 8, 2, 21), "in the where, not the comment");
    r.pump_until("the hint", |r| messages(r).iter().any(|l| l == "Did you mean TimeGenerated?"));
    let m = messages(&r);
    assert_eq!(m.len(), 2, "{m:?}");
    assert!(m[0].starts_with("Error at line 3, column 9: Semantic error: 'where' operator") && m[0].contains("(SEM0100)"), "{m:?}");
    assert_eq!(r.tab().rewrite_offered(), None, "nothing to rewrite");
}

/// App Insights' classic names on a workspace: what the workspace calls the table, and the
/// block rewritten in its names from the editor's menu, opened with Shift+F10; the
/// messages' menu offers it too. Ctrl+Z gives the text back; the rewrite is not run.
#[test]
fn classic_names_are_rewritten_for_a_workspace() {
    let fake = fake(true);
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = rig(&fake, az_dir.path(), true) else { return };
    r.focus(Focus::Editor);
    let q = "requests\n| where timestamp > ago(1h) and success == false\n| summarize count() by cloud_RoleName // by timestamp";
    r.run_to_end(q);
    let (from, to, _) = r.tab().editor().error().expect("the table is marked in the editor");
    assert_eq!((from.line, from.index, to.index), (0, 0, 8));
    let hint = "requests is App Insights' classic name: this workspace calls it AppRequests.";
    r.pump_until("the hint", |r| messages(r).iter().any(|l| l.starts_with(hint)));
    let m = messages(&r);
    assert!(m[1].ends_with("\nThe menu on Shift+F10, or a right click here, rewrites the block in this workspace's names."), "{m:?}");
    let sent = queries(&fake);
    let label = "Rewrite the block in this workspace's names";

    // The messages' menu has it first.
    assert_eq!(r.tab().view(), View::Messages);
    let body = r.layout().result_body;
    r.click(body.x + body.w / 2, body.y + body.h / 2, MouseButton::Right);
    assert_eq!(r.menu_entries().first().map(|i| i.label.as_str()), Some(label));
    r.key(NamedKey::Escape, NONE);

    // The tab's menu, Shift+F10 in the results: first, and lit.
    r.focus(Focus::Results);
    r.key(NamedKey::F10, M::SHIFT);
    assert_eq!(r.menu_lit().as_deref(), Some(label));
    r.key(NamedKey::Escape, NONE);
    // The editor's, Shift+F10 there: the same.
    r.focus(Focus::Editor);
    r.key(NamedKey::F10, M::SHIFT);
    assert_eq!(r.menu_lit().as_deref(), Some(label));
    r.key(NamedKey::Enter, NONE);
    let rewritten = "AppRequests\n| where TimeGenerated > ago(1h) and Success == false\n| summarize count() by AppRoleName // by timestamp";
    assert_eq!(r.tab().editor().text(), rewritten);
    assert_eq!(r.focused(), Focus::Editor, "to run it");
    assert_eq!(r.notice(), Some("Rewrote the block in this workspace's names: Ctrl+Z undoes it"));
    r.settle(Duration::from_millis(50));
    assert_eq!(queries(&fake), sent, "not run");

    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), q, "one edit");
    r.key(NamedKey::F10, M::SHIFT);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|i| i.label).collect();
    assert!(!labels.iter().any(|l| l.starts_with("Rewrite")), "the text is not the one that ran any more: {labels:?}");
    assert_eq!(r.menu_lit().as_deref(), Some("Run"), "the editor's menu as it is otherwise");
    r.key(NamedKey::Escape, NONE);
}

/// A workspace's name on an App Insights resource: the classic name it has there.
#[test]
fn workspace_names_on_an_app_insights_resource() {
    let fake = fake(false);
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = rig(&fake, az_dir.path(), false) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests\n| where TimeGenerated > ago(1h)\n| take 5");
    let (from, to, _) = r.tab().editor().error().expect("the table is marked in the editor");
    assert_eq!((from.line, from.index, to.index), (0, 0, 11));
    let hint = "AppRequests is a Log Analytics workspace's name: this App Insights resource calls it requests.";
    r.pump_until("the hint", |r| messages(r).iter().any(|l| l.starts_with(hint)));
    assert_eq!(r.tab().rewrite_offered(), Some(kvero_core::kql::classic::Naming::Classic));
}
