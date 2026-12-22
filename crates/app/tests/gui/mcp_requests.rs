//! The MCP client's requests through the app, as the control socket hands them over: a real
//! engine on SQLite files (no Docker), the answers recorded through the encoder the socket's
//! server writes with, and the request card driven by keys as the user would.
//!
//! The canary: the files hold marker values (`CANARY-…`) in their rows, defaults, checks, a
//! partial index and a view, and no byte of any answer may hold one.

use std::path::Path;
use std::sync::mpsc::Receiver;

use kvero::mcp_hub::GrantFor;
use kvero_engine::{Delivery, Engine, History, HistoryLimits, HistorySource, Split};

use super::*;

/// A shop with marker values in its rows, defaults, checks, a partial index and a view.
const SHOP: &str = "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'CANARY-default',
               email TEXT UNIQUE CHECK (email <> 'CANARY-check'));
             CREATE TABLE orders (id INTEGER PRIMARY KEY, cust INTEGER REFERENCES customers(id), total NUMERIC(10,2), state TEXT);
             CREATE INDEX orders_open ON orders (cust) WHERE state = 'CANARY-partial';
             CREATE VIEW acme_orders AS SELECT * FROM orders WHERE state <> 'CANARY-view';
             INSERT INTO customers VALUES (1, 'CANARY-name-1', 'canary-1@acme.example'), (2, 'CANARY-name-2', NULL);
             INSERT INTO orders VALUES (1, 1, 150, 'open'), (2, 1, 20, 'CANARY-state'), (3, 2, 300, 'open');";

/// Makes the shop's file in `dir` and fills it through the engine, as the user would in a tab
/// of their own.
fn shop(dir: &Path, engine: &Engine, events: &Receiver<Event>) {
    std::fs::write(dir.join("shop.sqlite"), b"").unwrap();
    engine.send(Command::Open { tab: 999, session: 0, connection: "dev".into(), connect: false });
    engine.send(Command::Run { tab: 999, run: 1, sql: SHOP.into(), delivery: Delivery::Grid, split: Split::Batches, range: None, history: true });
    loop {
        let e = events.recv_timeout(T).expect("the shop is made");
        if let Some((999, _, RunEvent::Done { summary, .. })) = e.run() {
            assert!(summary.error.is_none(), "{:?}", summary.error);
            break;
        }
    }
    engine.send(Command::Close { tab: 999 });
}

/// The app on a real engine with the shop filled in, four profiles on its file (dev and prod
/// open to runs, one to the schema only, one closed to MCP), and an MCP client that said hello.
fn shop_rig() -> Option<Rig> {
    let connections = "[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"sqlite\"\nenv = \"dev\"\ndatabase = \"$DIR/shop.sqlite\"\nmcp = \"run\"\n\n\
         [[connection]]\nid = \"prod\"\nname = \"Shop prod\"\nengine = \"sqlite\"\nenv = \"prod\"\ndatabase = \"$DIR/shop.sqlite\"\nmcp = \"run\"\n\n\
         [[connection]]\nid = \"look\"\nname = \"Shop look\"\nengine = \"sqlite\"\ndatabase = \"$DIR/shop.sqlite\"\nmcp = \"schema\"\n\n\
         [[connection]]\nid = \"secret\"\nname = \"ACME secret\"\nengine = \"sqlite\"\ndatabase = \"$DIR/shop.sqlite\"\n";
    let settings = Settings { row_page: 100, ..Settings::default() };
    Rig::builder().connections(connections).settings(settings).mcp("/home/me/shop-backend").prepare(shop).start()
}

fn history(dir: &Path) -> Vec<(String, HistorySource)> {
    let h = History::open(&dir.join("state").join("history.db"), HistoryLimits::default()).unwrap();
    h.search("", None, 100).unwrap().into_iter().map(|e| (e.sql, e.source)).collect()
}

#[test]
fn schema_tools_show_what_the_profiles_allow() {
    let Some(mut r) = shop_rig() else { return };
    let c = r.request(Request::ListConnections);
    let v = r.answer(c);
    let names: Vec<&str> = v["connections"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Shop dev", "Shop prod", "Shop look"], "off is not listed");
    let line = r.answer_lines().join("\n");
    assert!(!line.contains("shop.sqlite") && !line.contains("ACME"), "no paths, no hidden names: {line}");

    // describe: the listing, then a table in full.
    let c = r.request(Request::Describe { connection: "Shop look".into(), filter: None, page: 0 });
    let v = r.answer(c);
    let tables: Vec<&str> = v["tables"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tables, ["acme_orders", "customers", "orders"]);
    let c = r.request(Request::Describe { connection: "Shop look".into(), filter: Some("customers".into()), page: 0 });
    let v = r.answer(c);
    let t = &v["tables"][0];
    assert_eq!(t["columns"].as_array().unwrap().len(), 3);
    assert_eq!(t["columns"][0]["key"], "primary");
    let c = r.request(Request::Describe { connection: "ACME secret".into(), filter: None, page: 0 });
    assert!(r.answer(c)["refused"].is_string());

    // check_sql: columns, an error as the client may see it, and one statement only.
    let c = r.request(Request::CheckSql { connection: "Shop look".into(), sql: "SELECT id, name FROM customers".into() });
    assert_eq!(r.answer(c)["columns"][1]["name"], "name");
    let c = r.request(Request::CheckSql { connection: "Shop look".into(), sql: "SELECT totl FROM orders".into() });
    let v = r.answer(c);
    assert_eq!(v["error"]["message"], "column does not exist");
    assert_eq!(v["error"]["name"], "totl");
    // The position is told in the text as it was sent, not in the statement cut out of it.
    let c = r.request(Request::CheckSql { connection: "Shop look".into(), sql: "\n\n  SELECT nope FROM customers".into() });
    let v = r.answer(c);
    assert_eq!((v["error"]["position"]["line"].as_u64(), v["error"]["position"]["column"].as_u64()), (Some(3), Some(10)), "{v}");
    let c = r.request(Request::CheckSql { connection: "Shop look".into(), sql: "SELECT 1; SELECT 2".into() });
    assert!(r.answer(c)["refused"].as_str().unwrap().contains("one statement"));

    // propose: a tab in the background, marked, the note on top; nothing ran.
    let active = r.tabs().active_index();
    let tabs = r.tabs().len();
    let c = r.request(Request::Propose { connection: "Shop look".into(), sql: "SELECT * FROM orders".into(), note: "Open orders".into(), timespan: None });
    assert_eq!(r.answer(c)["proposed"], true);
    assert_eq!(r.tabs().len(), tabs + 1);
    assert_eq!(r.tabs().active_index(), active, "the new tab never takes the focus");
    let t = r.tabs().last().unwrap();
    assert!(t.is_proposed() && t.run_id().is_none());
    assert!(t.editor().text().starts_with("-- Proposed over MCP (/home/me/shop-backend)\n-- Open orders\nSELECT * FROM orders"));

    // Run and explain need `run`; writes never queue.
    let c = r.request(Request::Run { connection: "Shop look".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
    assert!(r.answer(c)["refused"].as_str().unwrap().contains("mcp = \"run\""));
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "DELETE FROM orders".into(), note: String::new(), timespan: None });
    assert!(r.answer(c)["refused"].as_str().unwrap().starts_with("only plain reads"));
    assert_eq!(r.mcp_waiting(), 0);
    canary(&r);
}

#[test]
fn runs_wait_for_the_card_and_answer_shapes() {
    let Some(mut r) = shop_rig() else { return };
    let c = r.request(Request::Run {
        connection: "Shop prod".into(),
        sql: "SELECT id, name FROM customers ORDER BY id".into(),
        note: "Check".into(),
        timespan: None,
    });
    assert_eq!(r.mcp_waiting(), 1);
    assert!(r.answer_to(c).is_none(), "it waits for the user");
    assert!(r.status().iter().any(|s| s.contains("MCP request")));
    r.open_card();
    assert!(r.card().unwrap().card.toggle_labels().is_empty(), "no grants on prod");
    // Enter before the card is armed does nothing.
    r.press("Run");
    assert!(r.card().is_some() && r.mcp_waiting() == 1);
    r.wait_armed();
    r.key(NamedKey::Enter, NONE);
    let v = r.answer(c);
    let set = &v["statements"][0]["result_sets"][0];
    assert_eq!(set["rows"], 2);
    assert_eq!(set["columns"][1]["name"], "name");
    assert_eq!(v["statements"][0]["outcome"], "ok");
    let mcp_tab = r.tabs().iter().find(|t| t.is_mcp()).expect("an MCP tab");
    assert_eq!(mcp_tab.title(), "MCP (Shop prod)");
    assert_eq!(mcp_tab.results()[0].set.rows(), 2, "the user sees the rows in the grid");

    // Rejected, with the reason as typed; the history keeps what was asked.
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT email FROM customers".into(), note: String::new(), timespan: None });
    r.open_card();
    r.type_text("use the view");
    r.wait_armed();
    r.press("Reject");
    let v = r.answer(c);
    assert_eq!((v["rejected"].as_bool(), v["reason"].as_str()), (Some(true), Some("use the view")));
    r.settle(Duration::from_millis(300));

    // A plan only.
    let c = r.request(Request::Explain { connection: "Shop prod".into(), sql: "SELECT * FROM orders WHERE id = 2".into(), note: String::new() });
    r.open_card();
    assert_eq!(r.card().unwrap().card.tag.as_deref(), Some("plan only"));
    r.wait_armed();
    r.press("Get plan");
    let v = r.answer(c);
    assert_eq!(v["plan"][0]["relation"]["name"], "orders", "{v}");

    // The MCP client cancels a waiting request: it leaves the queue.
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
    r.request(Request::Cancel { call: c });
    assert_eq!(r.answer(c)["cancelled"], true);
    assert_eq!(r.mcp_waiting(), 0);

    // The bridge goes: what it asked goes with it.
    r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 2".into(), note: String::new(), timespan: None });
    r.control(ControlEvent::Disconnected(BRIDGE));
    assert_eq!(r.mcp_waiting(), 0);
    r.settle(Duration::from_millis(300));
    let h = history(r.dir.path());
    assert!(h.iter().any(|(sql, s)| sql == "SELECT email FROM customers" && *s == HistorySource::McpRejected), "{h:?}");
    assert!(h.iter().any(|(sql, s)| sql.contains("ORDER BY id") && *s == HistorySource::McpApproved), "{h:?}");
    canary(&r);
}

#[test]
fn grants_edits_and_paused_results() {
    let Some(mut r) = shop_rig() else { return };
    // A grant for the session on dev: the next runs need no card.
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT count(*) AS n FROM orders".into(), note: String::new(), timespan: None });
    r.open_card();
    assert_eq!(r.card().unwrap().card.toggle_labels().len(), 2);
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT id FROM orders".into(), note: String::new(), timespan: None });
    assert_eq!(r.mcp_waiting(), 0, "the grant covers it");
    assert_eq!(r.answer(c)["statements"][0]["result_sets"][0]["rows"], 3);

    // A long result: the answer comes at its pause; the user can still scroll in the grid.
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: many.into(), note: String::new(), timespan: None });
    let v = r.answer(c);
    let set = &v["statements"][0]["result_sets"][0];
    assert_eq!(set["more_rows"], true, "{v}");
    assert!(set["rows"].as_u64().unwrap() >= 100);

    // Edit: the SQL goes into the MCP tab; Ctrl+Enter there answers with the edit.
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT name FROM customers".into(), note: String::new(), timespan: None });
    r.open_card();
    r.press("Edit");
    assert!(r.card().is_none());
    let t = r.tabs().active();
    assert!(t.is_mcp() && t.editor().text() == "SELECT name FROM customers");
    r.active_editor_mut().set_text("SELECT id FROM customers WHERE id = 1");
    r.key(NamedKey::Enter, M::CONTROL);
    let v = r.answer(c);
    assert_eq!(v["edited_by_user"], true);
    assert_eq!(v["sql_ran"], "SELECT id FROM customers WHERE id = 1");
    assert_eq!(v["statements"][0]["result_sets"][0]["rows"], 1);
    r.settle(Duration::from_millis(300));
    let h = history(r.dir.path());
    assert!(h.iter().any(|(sql, s)| sql == "SELECT id FROM orders" && *s == HistorySource::McpGranted), "{h:?}");
    assert!(h.iter().any(|(sql, s)| sql.contains("WHERE id = 1") && *s == HistorySource::McpEdited), "{h:?}");
    // MCP tabs are not kept in the session.
    assert!(r.session().tabs.iter().all(|t| t.connection != "prod" || !t.text.contains("WHERE id = 1")));
    canary(&r);
}

/// The client cancels a run that was approved (here by a grant) and sent to the MCP tab, while
/// the tab still ends the result before it: the run never happens, the client hears `cancelled`
/// once, and the next request, asked while the cancelled run is still on its way, gets its own
/// answer and not the cancelled run's end.
#[test]
fn a_cancelled_run_that_waited_for_its_tab_never_runs() {
    let Some(mut r) = shop_rig() else { return };
    let run = |sql: &str| Request::Run { connection: "Shop dev".into(), sql: sql.into(), note: String::new(), timespan: None };
    let c = r.request(run("SELECT 1 AS one"));
    r.open_card();
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    // A long result: answered at its pause, which the next run gives up.
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";
    let c = r.request(run(many));
    assert_eq!(r.answer(c)["statements"][0]["result_sets"][0]["more_rows"], true);
    // The cancel follows at once, with no frame drawn between, while the tab is still busy: the
    // engine stands still until both are sent, or it could end the result and the run before
    // this test gets to the cancel.
    let held = r.hold_engine();
    let gone = r.next_call;
    r.next_call += 2;
    let request = |call, request| ControlEvent::Request { bridge: BRIDGE, call, request };
    r.control_undrawn(request(gone, run("SELECT 'cancelled-run' AS s")));
    r.control_undrawn(request(gone + 1, Request::Cancel { call: gone }));
    drop(held);
    assert_eq!(r.answer(gone)["cancelled"], true);
    let next = r.request(run("SELECT 2 AS two"));
    let v = r.answer(next);
    assert_eq!(v["statements"][0]["outcome"], "ok", "the tab is free again: {v}");
    r.settle(Duration::from_millis(300));
    assert_eq!(r.answers_to(gone), 1, "answered once");
    let h = history(r.dir.path());
    assert!(h.iter().all(|(sql, _)| !sql.contains("cancelled-run")), "it never ran: {h:?}");
    assert!(h.iter().any(|(sql, _)| sql == "SELECT 2 AS two"), "{h:?}");
}

/// A request waiting on a connection that is closed to runs meanwhile is answered so, and does
/// not block the card for the ones behind it.
#[test]
fn a_closed_connection_answers_its_waiting_requests() {
    let Some(mut r) = shop_rig() else { return };
    let gone = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
    let stays = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 2".into(), note: String::new(), timespan: None });
    assert_eq!(r.mcp_waiting(), 2);
    // The prod profile's level goes from run to schema.
    edit_profile(&mut r, "prod", |t| t.replacen("mcp = \"run\"", "mcp = \"schema\"", 1));
    let v = r.answer(gone);
    assert!(v["refused"].as_str().unwrap().contains("mcp = \"run\""), "{v}");
    assert_eq!(r.mcp_waiting(), 1);
    r.open_card();
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(stays)["statements"][0]["outcome"], "ok");
}

/// Gives the bridge a grant for the session on dev, with a first run approved on the card.
fn grant_dev(r: &mut Rig) {
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 1 AS one".into(), note: String::new(), timespan: None });
    r.open_card();
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    r.settle(Duration::from_millis(300));
}

/// Two runs the grant covers, sent at once: the first goes to the MCP tab, the second waits
/// for it. Their call numbers.
fn two_granted(r: &mut Rig) -> (u64, u64) {
    let first = r.next_call;
    r.next_call += 2;
    for (call, sql) in [(first, "SELECT 'first-run' AS s"), (first + 1, "SELECT 'second-run' AS s")] {
        let request = Request::Run { connection: "Shop dev".into(), sql: sql.into(), note: String::new(), timespan: None };
        r.control_undrawn(ControlEvent::Request { bridge: BRIDGE, call, request });
    }
    (first, first + 1)
}

/// A run a grant covered still waits for its MCP tab when its profile moves to prod, where
/// grants do not count: it goes to the user's card instead of running.
#[test]
fn a_granted_run_moved_to_prod_waits_for_the_card() {
    let Some(mut r) = shop_rig() else { return };
    grant_dev(&mut r);
    let (_, second) = two_granted(&mut r);
    edit_profile(&mut r, "dev", |t| t.replacen("env = \"dev\"", "env = \"prod\"", 1));
    r.settle(Duration::from_millis(500));
    assert!(r.answer_to(second).is_none(), "nobody approved it yet");
    assert!(r.mcp_queued().contains(&second), "it waits for the card");
    assert!(history(r.dir.path()).iter().all(|(sql, _)| !sql.contains("second-run")));
}

/// A grant is for the target and login it was given for: a profile pointed at another database
/// under a grant gets the card for its next run, and a granted run waiting for its tab goes to
/// the card too; a card shown while it changes is shown again, saying so.
#[test]
fn a_grant_ends_when_the_profile_points_elsewhere() {
    let Some(mut r) = shop_rig() else { return };
    grant_dev(&mut r);
    let (_, second) = two_granted(&mut r);
    edit_profile(&mut r, "dev", |t| t.replacen("shop.sqlite\"", "./shop.sqlite\"", 1));
    r.settle(Duration::from_millis(500));
    assert!(r.answer_to(second).is_none() && r.mcp_queued().contains(&second), "it waits for the card");
    r.open_card();
    let card: Vec<(String, String)> = r.card().unwrap().card.facts.iter().map(|f| (f.label.clone(), f.value.clone())).collect();
    assert!(!card.iter().any(|(l, _)| l == "Changed"), "the card is made after the change: {card:?}");
    edit_profile(&mut r, "dev", |t| t.replacen("./shop.sqlite\"", "shop.sqlite\"", 1));
    r.settle(Duration::from_millis(300));
    let card: Vec<(String, String)> = r.card().unwrap().card.facts.iter().map(|f| (f.label.clone(), f.value.clone())).collect();
    assert!(card.iter().any(|(l, v)| l == "Changed" && v.contains("account or target changed")), "{card:?}");
}

/// Runs under way on a connection closed to MCP are stopped and answered so, the one sent to
/// the tab as well as the one waiting for it.
#[test]
fn closing_a_connection_stops_its_runs_under_way() {
    let Some(mut r) = shop_rig() else { return };
    grant_dev(&mut r);
    let (first, second) = two_granted(&mut r);
    // Of the same size, so the file may keep its stamp: the app reads it again all the same.
    edit_profile(&mut r, "dev", |t| t.replacen("mcp = \"run\"", "mcp = \"off\"", 1));
    for call in [first, second] {
        let v = r.answer(call);
        assert!(v["refused"].is_string(), "{v}");
    }
    r.settle(Duration::from_millis(500));
    assert!(history(r.dir.path()).iter().all(|(sql, _)| !sql.contains("second-run")));
}

/// A proposal is read in the editor and run there with the login's rights: text that reads
/// differently from what runs is refused, the note too.
#[test]
fn a_proposal_reads_as_it_runs() {
    let Some(mut r) = shop_rig() else { return };
    let tabs = r.tabs().len();
    let propose = |sql: &str, note: &str| Request::Propose { connection: "Shop look".into(), sql: sql.into(), note: note.into(), timespan: None };
    let c = r.request(propose("DELETE FROM orders WHERE id = 1 /*\u{202E} */", ""));
    assert!(r.answer(c)["refused"].is_string());
    let c = r.request(propose("SELECT 1", "why\rDROP TABLE orders"));
    assert!(r.answer(c)["refused"].is_string());
    assert_eq!(r.tabs().len(), tabs, "no tab opened");
}

/// Writes the config file with `edit` applied to the text from profile `id` on, and lets the
/// app read it again. No wait for a new modification time: the app tells the edit by the
/// file's bytes, also one that keeps its size and stamp.
fn edit_profile(r: &mut Rig, id: &str, edit: impl Fn(&str) -> String) {
    let path = r.dir.path().join("config").join("connections.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let (head, tail) = text.split_at(text.find(&format!("id = \"{id}\"")).unwrap());
    std::fs::write(&path, format!("{head}{}", edit(tail))).unwrap();
    r.window_focus_at(true, r.now());
}

/// Allows what an [`edit_profile`] opened to the client: a higher level, or no prod any more.
fn allow_opening(r: &mut Rig) {
    r.wait_armed();
    r.confirm_with("Allow");
}

/// A grant is gone for good once its profile could have none, or was closed to runs: back on
/// dev and open again, a run gets a card.
#[test]
fn a_grant_does_not_come_back_with_the_profile() {
    for (was, then) in [("env = \"dev\"", "env = \"prod\""), ("mcp = \"run\"", "mcp = \"schema\"")] {
        let Some(mut r) = shop_rig() else { return };
        grant_dev(&mut r);
        edit_profile(&mut r, "dev", |t| t.replacen(was, then, 1));
        edit_profile(&mut r, "dev", |t| t.replacen(then, was, 1));
        allow_opening(&mut r);
        let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT id FROM orders".into(), note: String::new(), timespan: None });
        r.settle(Duration::from_millis(300));
        assert!(r.answer_to(c).is_none() && r.mcp_queued().contains(&c), "{then}, and back");
    }
}

/// The SSH host a connection goes through is edited under its name: the grant given before ends
/// with it, and an open card says that the connection changed.
#[test]
fn an_edited_ssh_host_ends_grants_and_is_told_on_the_card() {
    use kvero::mcp_hub::GrantFor;
    let file = "[ssh.jump]\nhost = \"a.example\"\n\n[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"postgres\"\n\
                env = \"dev\"\nhost = \"db\"\nssh = \"jump\"\nmcp = \"run\"\n";
    let Some(mut r) = Rig::builder().connections(file).mcp("/home/me/shop-backend").scripted() else { return };
    let dev = r.conns().get("dev").unwrap();
    assert!(r.grant(&dev, GrantFor::Session));
    let run = |r: &mut Rig| r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
    let first = run(&mut r);
    assert_eq!(r.mcp_waiting(), 0, "the grant covers it");
    let host = |r: &mut Rig, was: &str, now: &str| {
        let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
        std::fs::write(connections_path(r.dir.path()), text.replace(was, now)).unwrap();
        r.window_focus_at(true, r.now());
    };
    host(&mut r, "a.example", "b.example");
    assert_eq!(r.mcp_queued(), [first], "not started yet, it goes back to the card");
    let second = run(&mut r);
    assert_eq!(r.mcp_queued(), [first, second], "another host on the way: it waits for the card");
    r.open_card();
    assert!(r.card().unwrap().card.facts.iter().all(|f| f.label != "Changed"));
    host(&mut r, "b.example", "c.example");
    let changed = r.card().unwrap().card.facts.iter().find(|f| f.label == "Changed").map(|f| f.value.clone());
    assert!(changed.is_some_and(|v| v.contains("read again where it runs")), "the card says so");
}

/// B31: a paused result in the MCP tab keeps its session while the profile moves (another
/// path to the file) and turns counts off: the next run's answer follows the profile as it is
/// now, without counts. The move is another target: the grant ends with it
/// (PLAN-AZURE-VIEW section 10), and the run waits for the card, which says so.
#[test]
fn a_waiting_profile_change_applies_the_mcp_keys_at_once() {
    let Some(mut r) = shop_rig() else { return };
    grant_dev(&mut r);
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: many.into(), note: String::new(), timespan: None });
    assert_eq!(r.answer(c)["statements"][0]["result_sets"][0]["more_rows"], true);
    edit_profile(&mut r, "dev", |t| t.replacen("shop.sqlite\"", "./shop.sqlite\"", 1).replacen("mcp = \"run\"", "mcp = \"run\"\nmcp_counts = false", 1));
    let tab = r.tabs().iter().find(|t| t.is_mcp()).expect("the MCP tab");
    assert!(tab.pending_profile().is_some(), "the paused result keeps the session");
    assert!(!tab.connection().mcp_counts, "the MCP keys apply at once");
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT id FROM orders".into(), note: String::new(), timespan: None });
    r.settle(Duration::from_millis(300));
    assert!(r.answer_to(c).is_none() && r.mcp_queued().contains(&c), "the grant ended with the old target");
    r.open_card();
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    let set = &v["statements"][0]["result_sets"][0];
    assert_eq!(set["columns"][0]["name"], "id", "{v}");
    assert!(set.get("rows").is_none_or(Value::is_null) && set.get("more_rows").is_none_or(Value::is_null), "no counts: {v}");
}

/// The profile hides schemas and turns counts off while a run that a grant covers is going and a
/// `check_sql` is on its way: the grant holds, no card comes, and both answers go by the profile
/// as it is now, the run's also for the statement that ended before the change.
#[test]
fn answers_on_their_way_follow_a_changed_profile() {
    use kvero::mcp_hub::GrantFor;
    use kvero_core::driver::{Column, ColumnKind};
    let file = "[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"postgres\"\nenv = \"dev\"\nhost = \"db\"\nmcp = \"run\"\n";
    let Some(mut r) = Rig::builder().connections(file).mcp("/home/me/shop-backend").scripted() else { return };
    let dev = r.conns().get("dev").unwrap();
    assert!(r.grant(&dev, GrantFor::Session));
    let money = |name: &str| vec![Column::new(name, "finance.money", ColumnKind::Other)];
    let c = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 1 AS a; SELECT 2 AS b".into(), note: String::new(), timespan: None });
    assert_eq!(r.mcp_waiting(), 0, "the grant covers it");
    let run = r.start(r.mcp_tab("dev"));
    run.statement(&mut r, 0, 0..13);
    run.send(&mut r, RunEvent::Columns { set: 0, columns: money("a").into() });
    run.rows(&mut r, 0, &[1, 1, 1]);
    run.result(&mut r, 0, ResultState::Complete);
    run.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 3, ..Summary::default() });
    let check = r.request(Request::CheckSql { connection: "Shop dev".into(), sql: "SELECT total FROM orders".into() });
    let job = r.rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
        Command::ForClient { command, .. } => match **command {
            Command::Check { job, .. } => Some(job),
            _ => None,
        },
        _ => None,
    });

    edit_profile(&mut r, "dev", |t| format!("{t}mcp_schemas = [\"public\"]\nmcp_counts = false\n"));
    assert!(r.answer_to(c).is_none() && r.answer_to(check).is_none(), "both are still on their way");
    r.event(Event::Checked { job: job.expect("the check went to the engine"), result: Ok(money("total")) });
    assert_eq!(r.answer_to(check).unwrap()["columns"][0], serde_json::json!({ "name": "total", "type": "money" }));

    run.statement(&mut r, 1, 15..28);
    run.send(&mut r, RunEvent::Columns { set: 1, columns: money("b").into() });
    run.rows(&mut r, 1, &[2]);
    run.pause(&mut r, 1);
    let v = r.answer_to(c).expect("answered at the pause");
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        let set = &v["statements"][i]["result_sets"][0];
        assert_eq!(set["columns"][0], serde_json::json!({ "name": name, "type": "money" }), "{v}");
        assert!(set.get("rows").is_none() && set.get("more_rows").is_none(), "{v}");
    }
    assert_eq!((r.mcp_waiting(), r.answers_to(c)), (0, 1), "no card, one answer");
    assert!(!r.answer_lines().join("\n").contains("finance"));
}

/// Two runs approved one by one for the shop, the profile then pointed at an empty database
/// before either ran: neither runs there, nor is answered from there. A request approved after
/// it is, and finds no table.
#[test]
fn an_approved_run_never_reaches_another_database() {
    let Some(mut r) = shop_rig() else { return };
    std::fs::write(r.dir.path().join("empty.sqlite"), b"").unwrap();
    let run = |r: &mut Rig, sql: &str| r.request(Request::Run { connection: "Shop dev".into(), sql: sql.into(), note: String::new(), timespan: None });
    let first = run(&mut r, "SELECT name AS first_run FROM customers");
    let second = run(&mut r, "SELECT name AS second_run FROM customers");
    r.open_card();
    // The engine stands still, or the runs could be over before the profile moves.
    let held = r.hold_engine();
    for _ in 0..2 {
        r.wait_armed();
        r.press("Run");
    }
    edit_profile(&mut r, "dev", |t| t.replacen("shop.sqlite\"", "empty.sqlite\"", 1));
    drop(held);
    for call in [first, second] {
        assert_eq!(r.answer(call)["refused"], kvero::mcp_hub::PROFILE_CHANGED);
    }
    r.settle(Duration::from_millis(300));
    let h = history(r.dir.path());
    assert!(h.iter().all(|(sql, _)| !sql.contains("first_run") && !sql.contains("second_run")), "neither ran: {h:?}");

    let c = run(&mut r, "SELECT name FROM customers");
    r.open_card();
    r.wait_armed();
    r.press("Run");
    let v = r.answer(c);
    assert_eq!(v["statements"][0]["outcome"]["error"]["message"], "table does not exist", "{v}");
    assert_eq!((r.answers_to(first), r.answers_to(second)), (1, 1));
}

/// R6: the prod profile moves (another path to the file) and says dev while its MCP tab keeps a
/// paused result. The tab still works on the session opened on prod, so until that session is
/// replaced a grant covers nothing there, the card offers none and says prod. Afterwards, on
/// the new session, the grant counts.
#[test]
fn a_session_opened_on_prod_gets_no_grants() {
    use kvero::mcp_hub::GrantFor;
    let Some(mut r) = shop_rig() else { return };
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: many.into(), note: String::new(), timespan: None });
    r.open_card();
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(c)["statements"][0]["result_sets"][0]["more_rows"], true);
    edit_profile(&mut r, "prod", |t| t.replacen("shop.sqlite\"", "./shop.sqlite\"", 1).replacen("env = \"prod\"", "env = \"dev\"", 1));
    allow_opening(&mut r);
    let tab = r.tabs().iter().find(|t| t.is_mcp() && t.connection().id == "prod").expect("the MCP tab");
    assert!(tab.pending_profile().is_some() && tab.is_protected(), "the paused result keeps the session opened on prod");

    // A grant as the profile reads now (dev): it covers no run on the session opened on prod.
    let now_dev = r.conns().get("prod").unwrap();
    assert!(r.grant(&now_dev, GrantFor::Session));
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT id FROM orders".into(), note: String::new(), timespan: None });
    assert_eq!(r.mcp_waiting(), 1, "it waits for the card");
    assert!(r.answer_to(c).is_none());
    r.open_card();
    let card = &r.card().unwrap().card;
    assert!(card.toggle_labels().is_empty(), "no grants offered: {:?}", card.toggle_labels());
    let on = card.facts.iter().find(|f| f.label == "On").unwrap();
    assert!(on.value.starts_with("Shop prod · prod"), "{}", on.value);

    // Approved, it ends the paused result, the tab connects as the profile is now, on dev, and
    // the run goes there; from then on the grant counts.
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(c)["statements"][0]["outcome"], "ok");
    r.settle(Duration::from_millis(300));
    let tab = r.tabs().iter().find(|t| t.is_mcp() && t.connection().id == "prod").unwrap();
    assert!(tab.pending_profile().is_none() && !tab.is_protected());
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1 AS one".into(), note: String::new(), timespan: None });
    assert_eq!(r.mcp_waiting(), 0, "the grant covers it now");
    assert_eq!(r.answer(c)["statements"][0]["outcome"], "ok");
}

/// B32: a request whose call number an earlier request still uses is refused at once, so the
/// card can only ever approve the request it shows.
#[test]
fn a_call_number_in_use_is_refused() {
    let Some(mut r) = shop_rig() else { return };
    let run = |sql: &str| ControlEvent::Request {
        bridge: BRIDGE,
        call: 50,
        request: Request::Run { connection: "Shop prod".into(), sql: sql.into(), note: String::new(), timespan: None },
    };
    r.control(run("SELECT 'first-shown' AS s"));
    r.control(run("SELECT 'second-approved' AS s"));
    assert_eq!(r.mcp_waiting(), 1, "only the first waits");
    let v = r.answer_to(50).expect("the second is answered at once");
    assert!(v["refused"].as_str().is_some_and(|w| w.contains("call number")), "{v}");
    r.open_card();
    assert_eq!(r.card().unwrap().card.position, Some((0, 1)));
    r.wait_armed();
    r.press("Run");
    let deadline = Instant::now() + T;
    while r.answers_to(50) < 2 {
        assert!(Instant::now() < deadline, "the approved run is answered");
        r.settle(Duration::from_millis(50));
    }
    r.settle(Duration::from_millis(300));
    let h = history(r.dir.path());
    assert!(h.iter().any(|(sql, _)| sql.contains("first-shown")), "{h:?}");
    assert!(h.iter().all(|(sql, _)| !sql.contains("second-approved")), "{h:?}");
}

/// B54: an open card follows the profiles: its request answered because its connection closed
/// to runs, it shows the next one, which Run then runs; a profile moved to prod makes it again,
/// without the grants.
#[test]
fn the_card_follows_the_profiles() {
    let Some(mut r) = shop_rig() else { return };
    let gone = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
    let next = r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 2 AS two".into(), note: String::new(), timespan: None });
    r.open_card();
    assert_eq!(r.card().map(|c| c.call.call), Some(gone));
    edit_profile(&mut r, "prod", |t| t.replacen("mcp = \"run\"", "mcp = \"schema\"", 1));
    assert!(r.answer(gone)["refused"].is_string());
    assert_eq!(r.card().map(|c| c.call.call), Some(next), "the card shows the request that waits");
    assert_eq!(r.card().unwrap().card.toggle_labels().len(), 2, "grants on dev");
    edit_profile(&mut r, "dev", |t| t.replacen("env = \"dev\"", "env = \"prod\"", 1));
    assert_eq!(r.card().map(|c| c.call.call), Some(next));
    assert!(r.card().unwrap().card.toggle_labels().is_empty(), "made again: no grants on prod");
    r.wait_armed();
    r.press("Run");
    assert_eq!(r.answer(next)["statements"][0]["outcome"], "ok");
}

/// B55: Ctrl+O in the MCP tab, empty and idle, opens the file in a tab of the user's.
#[test]
fn a_file_never_opens_into_the_mcp_tab() {
    let Some(mut r) = shop_rig() else { return };
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1 AS one".into(), note: String::new(), timespan: None });
    r.open_card();
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    r.settle(Duration::from_millis(300));
    let mcp = r.tabs().active_index();
    assert!(r.tabs()[mcp].is_mcp() && !r.tabs()[mcp].busy(), "the MCP tab shows, idle");
    let file = r.dir.path().join("mine.sql");
    std::fs::write(&file, "SELECT 'mine';").unwrap();
    r.send(Input::chord("o", M::CONTROL));
    set_path(&mut r, &file.display().to_string());
    r.key(NamedKey::Enter, NONE);
    let t = r.tabs().active();
    assert!(!t.is_mcp() && t.file() == Some(file.as_path()), "a tab of the user's");
    assert!(r.tabs()[mcp].is_mcp() && r.tabs()[mcp].file().is_none() && r.tabs()[mcp].editor().text().is_empty());
}

/// Closing the user's last tab while an MCP tab is open opens a fresh tab of the user's, and
/// that one shows, not the MCP tab beside it.
#[test]
fn closing_the_users_last_tab_shows_a_fresh_one() {
    let Some(mut r) = shop_rig() else { return };
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT 1 AS one".into(), note: String::new(), timespan: None });
    r.open_card();
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    r.settle(Duration::from_millis(300));
    let mine = r.tabs().iter().position(|t| !t.is_mcp()).expect("a tab of the user's");
    assert_eq!(r.tabs().iter().filter(|t| !t.is_mcp()).count(), 1);
    r.send(Input::chord(&(mine + 1).to_string(), M::CONTROL));
    assert_eq!(r.tabs().active_index(), mine);
    r.send(Input::chord("w", M::CONTROL));
    assert!(r.no_modal(), "an empty tab closes without asking");
    let t = r.tabs().active();
    assert!(!t.is_mcp() && t.editor().text().is_empty(), "the fresh tab shows");
    assert_eq!(r.tabs().iter().filter(|t| t.is_mcp()).count(), 1, "the MCP tab stays");
}

/// Close all leaves an MCP tab open while it does something for a client (here a request in
/// its editor), which closing would cancel, and says so; once it is idle, it closes too.
#[test]
fn closing_several_leaves_a_busy_mcp_tab() {
    let Some(mut r) = shop_rig() else { return };
    let c = r.request(Request::Run { connection: "Shop prod".into(), sql: "SELECT name FROM customers".into(), note: String::new(), timespan: None });
    r.open_card();
    r.press("Edit");
    let mcp = r.tabs().active().id();
    assert!(r.tabs().active().is_mcp());
    let mine = r.tabs().iter().position(|t| !t.is_mcp()).expect("a tab of the user's");
    r.send(Input::chord(&(mine + 1).to_string(), M::CONTROL));
    r.key(NamedKey::F10, M::SHIFT);
    r.menu_pick("This tab ▸");
    r.menu_pick("Close all");
    assert!(r.no_modal());
    assert!(r.tabs().iter().any(|t| t.id() == mcp), "left open");
    assert_eq!(r.notice(), Some("Kept MCP (Shop prod) open: an MCP client is using it"));
    let at = r.tabs().iter().position(|t| t.id() == mcp).unwrap();
    r.send(Input::chord(&(at + 1).to_string(), M::CONTROL));
    r.key(NamedKey::Enter, M::CONTROL);
    r.answer(c);
    r.settle(Duration::from_millis(300));
    r.key(NamedKey::F10, M::SHIFT);
    r.menu_pick("This tab ▸");
    r.menu_pick("Close all");
    assert!(r.tabs().iter().all(|t| !t.is_mcp()), "idle, it closes");
}

/// No byte the app sent the client holds a marker value of the files.
fn canary(r: &Rig) {
    for line in r.answer_lines() {
        assert!(!line.contains("CANARY") && !line.contains("canary-1@"), "a value reached the client: {line}");
    }
}

/// Nothing shows that a SQL Server login with Entra ID only reads: it may write through a group. So
/// the user decides on every run and plan by itself, on a card that says so and offers no grant,
/// also on dev. The client sees the connection as open to runs, which it is.
#[test]
fn every_run_on_an_entra_login_is_the_users_to_decide() {
    let sql = |id: &str, name: &str, login: &str| {
        format!(
            "[[connection]]\nid = \"{id}\"\nname = \"{name}\"\nengine = \"mssql\"\nenv = \"dev\"\nhost = \"{id}\"\ndatabase = \"orders\"\nmcp = \"run\"\n{login}\n"
        )
    };
    let file =
        [sql("cli", "Cli", "auth = \"entra-cli\""), sql("token", "Token", "auth = \"entra-token\""), sql("login", "Login", "user = \"reader\"")].concat();
    let Some(mut r) = Rig::builder().connections(&file).mcp("/home/me/shop").scripted() else { return };
    let c = r.request(Request::ListConnections);
    let list = r.answer_to(c).unwrap();
    assert!(list["connections"].as_array().unwrap().iter().all(|c| c["access"] == "run"), "{list}");

    let warned = |r: &Rig| r.card().unwrap().card.warnings.iter().filter(|w| w.contains("Entra ID") && w.contains("group")).count();
    let hint = |r: &Rig| r.card().unwrap().card.hint.clone().unwrap();
    let run = |name: &str| Request::Run { connection: name.into(), sql: "SELECT 1".into(), note: String::new(), timespan: None };
    for (id, name) in [("cli", "Cli"), ("token", "Token")] {
        assert!(!r.grant(&r.conns().get(id).unwrap(), GrantFor::Session), "{name}: nothing to grant");
        let plan = Request::Explain { connection: name.into(), sql: "SELECT 1".into(), note: String::new() };
        for (n, (ask, button)) in [(run(name), "Run"), (run(name), "Run"), (plan, "Get plan")].into_iter().enumerate() {
            let c = r.request(ask);
            assert_eq!((r.answer_to(c), r.mcp_waiting()), (None, 1), "{name}: request {n} waits for the user");
            r.open_card();
            assert_eq!(warned(&r), 1, "{name}: request {n}");
            assert!(hint(&r).starts_with("Every request on this connection gets a card") && hint(&r).contains("Entra ID"), "{name}: {}", hint(&r));
            r.wait_armed();
            r.press(button);
            let tab = r.mcp_tab(id);
            assert_eq!(r.sent_sources(tab).len(), n + 1);
            assert!(r.sent_sources(tab).iter().all(|s| *s == HistorySource::McpApproved), "{name}: the engine knows that the user approved it");
            r.start(tab).done(&mut r);
        }
    }
    r.request(run("Login"));
    r.open_card();
    assert_eq!(warned(&r), 0, "a SQL login is shown to read or refused");
    assert!(hint(&r).starts_with("Grants run later requests"), "{}", hint(&r));
}
