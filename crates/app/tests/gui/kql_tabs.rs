//! A tab on an Azure Monitor Logs connection: its text is KQL, cut into blocks by blank lines.
//! Ctrl+Enter sends the block under the caret whole, Run all sends the text for the engine to
//! cut into blocks, and a test's engine never runs the user's own Azure CLI. Completion in a
//! KQL tab is `kql_completion.rs`'s.

use super::*;

/// An App Insights profile; nothing in it reaches a server.
const LOGS: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";

/// Two blocks with a comment block between them; the second has a `let` the query needs.
const TEXT: &str = "AppRequests\n| where Success == false\n\n// notes\n\nlet n = 5;\nAppTraces\n| take n";

/// Ctrl+Enter anywhere in a block sends that block, `let` and all; on the blank line after a
/// block, that block; Run all sends the whole text, which the engine cuts the same way.
#[test]
fn ctrl_enter_sends_the_block_under_the_caret() {
    let Some(mut r) = Rig::builder().connections(LOGS).scripted() else { return };
    let tab = r.tab_id();
    r.focus(Focus::Editor);
    r.set_sql(TEXT);
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(6, 3));
    r.key(NamedKey::Enter, M::CONTROL);
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(1, 4));
    r.key(NamedKey::Enter, M::CONTROL);
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(2, 0));
    r.key(NamedKey::Enter, M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let first = "AppRequests\n| where Success == false";
    assert_eq!(r.sent_runs(tab), ["let n = 5;\nAppTraces\n| take n", first, first, TEXT]);
    assert_eq!(kvero_core::query::batches(kvero_core::driver::Engine::AzureLogs, TEXT).len(), 2, "the comment block never runs");
}

/// On the real engine, a test without a fake Azure CLI of its own gets one that is not there
/// (the rig's): its run fails at the token, at once, and never reaches the user's own `az`.
/// `azure_logs.rs` runs against a fake CLI and a fake server.
#[test]
fn without_a_fake_cli_the_run_stops_at_the_token() {
    let Some(mut r) = Rig::builder().connections(LOGS).start() else { return };
    let tab = r.tab_id();
    r.run_all("AppRequests | take 1");
    r.pump_until("the token's failure in the messages", |r| {
        r.messages(tab).iter().any(|m| m.contains("the Azure CLI was not found at") && m.contains("no-azure-cli-in-tests"))
    });
}

/// Ctrl+/ comments lines out with KQL's `//`, and in again; the tab moved to a SQL connection
/// comments with `--`, and back on KQL with `//` again.
#[test]
fn ctrl_slash_comments_with_kql_slashes() {
    let Some(mut r) = Rig::builder().connections(&format!("{LOGS}{}", sqlite("a", "Orders DB"))).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("AppRequests\n| take 5");
    r.chord("a", M::CONTROL);
    let toggle = |r: &mut Rig| {
        r.focus(Focus::Editor);
        r.chord("/", M::CONTROL);
        r.tab().editor().text()
    };
    assert_eq!(toggle(&mut r), "// AppRequests\n// | take 5");
    assert_eq!(toggle(&mut r), "AppRequests\n| take 5");
    r.switch_to("Orders DB");
    assert_eq!(r.tab().engine(), kvero_core::driver::Engine::Sqlite);
    r.chord("a", M::CONTROL);
    assert_eq!(toggle(&mut r), "-- AppRequests\n-- | take 5");
    assert_eq!(toggle(&mut r), "AppRequests\n| take 5");
    r.switch_to("Shop telemetry");
    r.chord("a", M::CONTROL);
    assert_eq!(toggle(&mut r), "// AppRequests\n// | take 5");
}
