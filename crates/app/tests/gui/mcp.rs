//! MCP runs: requests paired with their runs, refusals, cancels, and the answers the client gets;
//! and who the request card says asks.

use super::*;

pub(super) const MCP_CONNECTIONS: &str = "[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"sqlite\"\nenv = \"dev\"\ndatabase = \"$DIR/shop.sqlite\"\nmcp = \"run\"\n\n\
[[connection]]\nid = \"dev2\"\nname = \"Shop two\"\nengine = \"sqlite\"\nenv = \"dev\"\ndatabase = \"$DIR/two.sqlite\"\nmcp = \"run\"\n\n";

fn mcp_run(connection: &str, sql: &str) -> Request {
    Request::Run { connection: connection.into(), sql: sql.into(), note: String::new(), timespan: None }
}

/// The first run on `connection` (by name) approved on the card with a grant for the session,
/// played to its end: later runs there need no card. The MCP tab, which now shows.
pub(super) fn grant(r: &mut Rig, connection: &str, id: &str) -> TabId {
    let c = r.request(mcp_run(connection, "SELECT 1 AS one"));
    r.open_card();
    assert_eq!(r.card().unwrap().card.toggle_labels().len(), 2, "grants on dev");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.wait_armed();
    r.press("Run");
    let tab = r.mcp_tab(id);
    let run = r.start(tab);
    run.select(r, "one", &[1]);
    run.done(r);
    assert_eq!(r.answer_to(c).unwrap()["statements"][0]["outcome"], "ok");
    tab
}

fn set_rows(v: &Value) -> (Value, Value) {
    let set = &v["statements"][0]["result_sets"][0];
    (set["columns"][0]["name"].clone(), set["rows"].clone())
}

/// The card says who asks: the MCP client's name from its hello, made fit to show (trimmed,
/// whitespace runs one space, control and invisible characters gone, cut at `NAME_CHARS`),
/// with the asking project; the project alone where the client gave no name, or one with
/// nothing to show.
#[test]
fn the_card_names_the_client_and_its_project() {
    let subtitle = |client: Option<&str>| {
        let mut b = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop");
        if let Some(name) = client {
            b = b.mcp_client(name);
        }
        let mut r = b.scripted()?;
        r.request(mcp_run("Shop dev", "SELECT 1 AS one"));
        r.open_card();
        Some(r.card().unwrap().card.subtitle.clone())
    };
    let Some(named) = subtitle(Some("claude-code")) else { return };
    assert_eq!(named, "claude-code via MCP · /home/me/shop");
    assert_eq!(subtitle(Some("  Claude\u{202E}edoC\u{200B}\n\u{1b}[2J ")).unwrap(), "ClaudeedoC [2J via MCP · /home/me/shop");
    let long = subtitle(Some(&"x".repeat(300))).unwrap();
    let cap = kvero_core::assist::check::NAME_CHARS;
    assert_eq!(long, format!("{}… via MCP · /home/me/shop", "x".repeat(cap - 1)));
    assert_eq!(subtitle(None).unwrap(), "/home/me/shop via MCP");
    assert_eq!(subtitle(Some(" \u{200B}\u{7} ")).unwrap(), "/home/me/shop via MCP");
}

/// Two requests a grant covers, asked at once: each answer has its own run's shape, once.
#[test]
fn mcp_answers_pair_with_their_runs() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    let a = r.request(mcp_run("Shop dev", "SELECT 1 AS a"));
    let b = r.request(mcp_run("Shop dev", "SELECT 2 AS b"));
    let ra = r.start(tab);
    assert_eq!(ra.sql, "SELECT 1 AS a");
    ra.select(&mut r, "a", &[1, 1, 1]);
    ra.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(a).unwrap()), ("a".into(), 3.into()));
    assert!(r.answer_to(b).is_none());
    let rb = r.start(tab);
    assert_eq!(rb.sql, "SELECT 2 AS b");
    rb.select(&mut r, "b", &[2]);
    rb.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(b).unwrap()), ("b".into(), 1.into()));
    assert_eq!((r.answers_to(a), r.answers_to(b)), (1, 1));
}

/// Runs in the MCP tabs of two connections at once, their events interleaved and the later one
/// ending first: each request gets its own run's answer.
#[test]
fn two_mcp_tabs_answer_their_own_requests() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let one = grant(&mut r, "Shop dev", "dev");
    let two = grant(&mut r, "Shop two", "dev2");
    assert_ne!(one, two);
    let a = r.request(mcp_run("Shop dev", "SELECT 1 AS a"));
    let b = r.request(mcp_run("Shop two", "SELECT 2 AS b"));
    let ra = r.start(one);
    let rb = r.start(two);
    rb.statement(&mut r, 0, 0..rb.sql.len());
    ra.statement(&mut r, 0, 0..ra.sql.len());
    ra.columns(&mut r, 0, &["a"]);
    rb.columns(&mut r, 0, &["b"]);
    rb.rows(&mut r, 0, &[2, 2]);
    ra.rows(&mut r, 0, &[1]);
    rb.result(&mut r, 0, ResultState::Complete);
    rb.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 2, ..Summary::default() });
    rb.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(b).unwrap()), ("b".into(), 2.into()));
    assert!(r.answer_to(a).is_none());
    ra.result(&mut r, 0, ResultState::Complete);
    ra.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 1, ..Summary::default() });
    ra.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(a).unwrap()), ("a".into(), 1.into()));
}

/// A long result is answered at its pause. The app fetches more for the grid, and the next
/// request's run reaches the engine while that fetch runs: the engine refuses it as busy. It
/// goes again once the tab is paused again, and the client hears once, with its shape.
#[test]
fn an_mcp_run_refused_as_busy_goes_again_and_is_answered_once() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    assert_eq!(r.tab_id(), tab, "the MCP tab shows");
    let a = r.request(mcp_run("Shop dev", "SELECT x FROM big"));
    let ra = r.start(tab);
    ra.statement(&mut r, 0, 0..ra.sql.len());
    ra.columns(&mut r, 0, &["x"]);
    ra.rows(&mut r, 0, &[1, 2, 3]);
    let fetches = r.count(|c| matches!(c, Command::FetchMore { .. }));
    ra.pause(&mut r, 0);
    assert_eq!(r.answer_to(a).unwrap()["statements"][0]["result_sets"][0]["more_rows"], true);
    assert_eq!(r.count(|c| matches!(c, Command::FetchMore { .. })), fetches + 1, "the grid is near its end: more is fetched");

    let b = r.request(mcp_run("Shop dev", "SELECT 2 AS b"));
    assert_eq!(r.sent_mcp_runs(tab).last().map(String::as_str), Some("SELECT 2 AS b"), "sent while the tab looks paused");
    // The engine took the fetch first, so the tab is busy when the run comes.
    ra.fetched(&mut r, 0);
    r.refuse_mcp_busy(tab);
    assert!(r.answer_to(b).is_none(), "a busy tab is no answer");
    ra.rows(&mut r, 0, &[4, 5, 6]);
    ra.pause(&mut r, 0);
    ra.cancelled(&mut r, &[0]);
    let rb = r.start(tab);
    assert_eq!(rb.sql, "SELECT 2 AS b");
    rb.select(&mut r, "b", &[2]);
    rb.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(b).unwrap()), ("b".into(), 1.into()));
    assert_eq!((r.answers_to(a), r.answers_to(b)), (1, 1));
}

/// The client cancels a request whose run was refused as busy before the refusal came: it is
/// answered once, cancelled, and not sent again.
#[test]
fn an_mcp_run_cancelled_before_its_busy_refusal_is_not_sent_again() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    let a = r.request(mcp_run("Shop dev", "SELECT x FROM big"));
    let ra = r.start(tab);
    ra.statement(&mut r, 0, 0..ra.sql.len());
    ra.columns(&mut r, 0, &["x"]);
    ra.rows(&mut r, 0, &[1, 2, 3]);
    ra.pause(&mut r, 0);
    assert!(r.answer_to(a).is_some());
    let b = r.request(mcp_run("Shop dev", "SELECT 'gone' AS s"));
    r.request(Request::Cancel { call: b });
    assert_eq!(r.answer_to(b).unwrap()["cancelled"], true);
    ra.fetched(&mut r, 0);
    r.refuse_mcp_busy(tab);
    ra.rows(&mut r, 0, &[4]);
    ra.pause(&mut r, 0);
    assert_eq!(r.sent_mcp_runs(tab).iter().filter(|s| s.contains("gone")).count(), 1, "not sent again");
    assert_eq!(r.answers_to(b), 1);
}

/// An MCP run the engine could not start (its tab is gone there: the MCP tab's `OpenMcp`
/// failed) is answered as an error of the app's, once.
#[test]
fn an_mcp_run_the_engine_could_not_start_is_answered_once() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let c = r.request(mcp_run("Shop dev", "SELECT 1 AS one"));
    r.open_card();
    r.wait_armed();
    r.press("Run");
    let tab = r.mcp_tab("dev");
    r.open_failed(tab, "no connection with id \"dev\"");
    r.refuse(tab, "no such tab");
    let v = r.answer_to(c).expect("answered");
    assert!(v["error"]["message"].as_str().is_some_and(|m| m.contains("could not start the run")), "{v}");
    assert_eq!(r.answers_to(c), 1);
}

/// The client cancels a run sent and not started yet: it hears `cancelled` at once and once;
/// the engine ends the run as it starts; the next request gets its own run's answer.
#[test]
fn an_mcp_run_cancelled_before_it_started_answers_once() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    let gone = r.request(mcp_run("Shop dev", "SELECT 'gone' AS s"));
    r.request(Request::Cancel { call: gone });
    assert_eq!(r.answer_to(gone).unwrap()["cancelled"], true);
    assert_eq!(r.count(|c| matches!(c, Command::CancelMcp { .. })), 1);
    let next = r.request(mcp_run("Shop dev", "SELECT 2 AS two"));
    let cancelled = r.start(tab);
    assert!(cancelled.ended, "the engine ends it as it starts");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 2 AS two");
    run.select(&mut r, "two", &[2]);
    run.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(next).unwrap()), ("two".into(), 1.into()));
    assert_eq!((r.answers_to(gone), r.answers_to(next)), (1, 1));
}

/// The client cancels a run under way: it hears `cancelled` at once; the run's cut-off end
/// answers nothing more, and the next request gets its own answer.
#[test]
fn an_mcp_run_cancelled_while_it_runs_answers_once() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    let gone = r.request(mcp_run("Shop dev", "SELECT x FROM big"));
    let run = r.start(tab);
    run.statement(&mut r, 0, 0..run.sql.len());
    run.columns(&mut r, 0, &["x"]);
    run.rows(&mut r, 0, &[1]);
    r.request(Request::Cancel { call: gone });
    assert_eq!(r.answer_to(gone).unwrap()["cancelled"], true);
    assert_eq!(r.count(|c| matches!(c, Command::CancelMcp { .. })), 1);
    run.cancelled(&mut r, &[0]);
    let next = r.request(mcp_run("Shop dev", "SELECT 2 AS two"));
    let run = r.start(tab);
    run.select(&mut r, "two", &[2]);
    run.done(&mut r);
    assert_eq!(set_rows(&r.answer_to(next).unwrap()), ("two".into(), 1.into()));
    assert_eq!((r.answers_to(gone), r.answers_to(next)), (1, 1));
}

/// The engine refuses the client's SQL before it reaches the server: the request it answers is
/// told so, with the engine's reason.
#[test]
fn an_mcp_refusal_of_the_engines_answers_its_own_request() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "Shop dev", "dev");
    let c = r.request(mcp_run("Shop dev", "SELECT 1 AS n"));
    let run = r.start(tab);
    run.mcp_refused(&mut r, kvero_core::assist::refusal::RIGHTS);
    run.done(&mut r);
    assert_eq!(r.answer_to(c).unwrap()["refused"], kvero_core::assist::refusal::RIGHTS);
    assert_eq!(r.answers_to(c), 1);
}

/// B28: a SQL Server login refused because it can write is said in the connection's form only
/// while it holds: a run there that passes the check, or the profile moved to another login,
/// takes the note back. A change that leaves the login as it was (the name) keeps it.
#[test]
fn a_login_refused_for_its_rights_is_forgotten_when_it_changes() {
    use kvero_core::assist::refusal::RIGHTS;
    const ERP: &str =
        "[[connection]]\nid = \"erp\"\nname = \"ERP dev\"\nengine = \"mssql\"\nenv = \"dev\"\nhost = \"db\"\nuser = \"writer\"\nmcp = \"run\"\n\n";
    let Some(mut r) = Rig::builder().connections(ERP).mcp("/home/me/shop").scripted() else { return };
    let tab = grant(&mut r, "ERP dev", "erp");
    let refused = |r: &mut Rig| {
        r.request(mcp_run("ERP dev", "SELECT 1 AS n"));
        let run = r.start(tab);
        run.mcp_refused(r, RIGHTS);
        run.done(r);
        assert_eq!(r.mcp_refused("erp"), Some(RIGHTS));
    };
    refused(&mut r);
    // The rights were taken from the login on the server: the next run passes the check.
    r.request(mcp_run("ERP dev", "SELECT 2 AS two"));
    let run = r.start(tab);
    run.select(&mut r, "two", &[2]);
    run.done(&mut r);
    assert!(r.mcp_refused_none(), "the login can no longer write");

    refused(&mut r);
    r.rewrite_config(&ERP.replace("ERP dev", "ERP development"));
    assert!(r.mcp_refused("erp").is_some(), "renamed, it is the same login");
    r.rewrite_config(&ERP.replace("ERP dev", "ERP development").replace("writer", "reader"));
    assert!(r.mcp_refused_none(), "another login is checked anew");
}

/// PLAN-AZURE-VIEW section 7: a name `list_connections` showed a bridge stands for that
/// connection there; once it stands for another (a listed resource's name passing to another,
/// two profiles renamed), a request by it is refused as for a connection not open to MCP, until
/// the client lists again.
#[test]
fn a_name_that_passed_to_another_connection_is_refused_until_listed_again() {
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    let c = r.request(Request::ListConnections);
    assert_eq!(r.answer(c)["connections"][0]["name"], "Shop dev");
    let path = connections_path(r.dir.path());
    let text = std::fs::read_to_string(&path).unwrap();
    let swapped = text.replacen("name = \"Shop dev\"", "name = \"Shop old\"", 1).replacen("name = \"Shop two\"", "name = \"Shop dev\"", 1);
    std::fs::write(&path, swapped).unwrap();
    r.window_focus_at(true, r.now());
    assert_eq!(r.conns().find("dev2").map(|c| c.name.as_str()), Some("Shop dev"));
    let c = r.request(Request::Describe { connection: "Shop dev".into(), filter: None, page: 0 });
    assert_eq!(r.answer(c)["refused"], kvero_core::assist::refusal::NOT_OPEN_TO_MCP);
    let c = r.request(Request::ListConnections);
    r.answer(c);
    r.request(Request::Describe { connection: "Shop dev".into(), filter: None, page: 0 });
    let describe = commands(&r.rec, "Describe");
    assert!(describe.last().is_some_and(|d| d.contains("connection: \"dev2\"")), "listed again, it finds the one it stands for: {describe:?}");
}

/// Two profiles of one name: the name means the first, before a listing and after it.
#[test]
fn one_name_for_two_profiles_means_the_first_after_a_listing_too() {
    let file = MCP_CONNECTIONS.replace("Shop two", "Shop dev");
    let Some(mut r) = Rig::builder().connections(&file).mcp("/home/me/shop").scripted() else { return };
    let first = kvero_core::assist::shape::find_connection(r.conns().all(), "Shop dev").map(|c| c.id.clone()).unwrap();
    let c = r.request(Request::ListConnections);
    assert_eq!(
        r.answer(c)["connections"].as_array().map(Vec::len),
        Some(r.conns().all().iter().filter(|c| c.mcp != kvero_core::config::McpAccess::Off).count())
    );
    for name in ["Shop dev", " Shop dev "] {
        let before = commands(&r.rec, "Describe").len();
        r.request(Request::Describe { connection: name.into(), filter: None, page: 0 });
        let describe = commands(&r.rec, "Describe");
        assert!(describe.len() == before + 1 && describe[before].contains(&format!("connection: \"{first}\"")), "{name:?}: {describe:?}");
    }
}
