//! `connections.toml` read again when the window comes back, and profiles that change under the
//! tabs that use them.

use super::*;

/// A config file edited by hand is read again when the window comes back into focus.
#[test]
fn config_reload() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "First", "a.sqlite", "")).start() else { return };
    assert_eq!(r.conns().profiles().len(), 1);
    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&format!("{text}\n{}", sqlite_conn("b", "Second", "b.sqlite", "group = \"G\"").replace("$DIR", "/tmp")));
    assert_eq!(r.conns().profiles().len(), 2);
    assert!(r.sidebar().rows.contains(&kvero::sidebar::Row::Group(kvero::sidebar::Group::Named("G".into()))));
}

/// H5: a connections.toml that does not parse is never saved over.
#[test]
fn an_unreadable_config_is_not_saved_over() {
    let broken = "[[connection]\nid = \"oops";
    let Some(mut r) = Rig::builder().connections(broken).scripted() else { return };
    assert!(r.notice().unwrap().contains("connections.toml"), "{:?}", r.notice());
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    let f = r.modal_mut::<ConnForm>();
    f.set_name("New one");
    r.key(NamedKey::Enter, NONE); // Save, the form's default button
    let f = r.modal::<ConnForm>(); // the form stays open
    assert!(f.message().contains("cannot be read"), "{}", f.message());
    assert_eq!(std::fs::read_to_string(connections_path(r.dir.path())).unwrap(), broken, "as the user left it");
}

/// A profile whose database moves keeps the tab's results to be read, but pinning them or
/// exporting them in full, which runs their SQL again, would read the new database: both are
/// turned off until the query runs again, there.
#[test]
fn results_from_before_a_profile_change() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "old.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "old.sqlite");
    sqlite_file(r.dir.path(), "new.sqlite");
    // As the profile names it (`$DIR/new.sqlite`), which on Windows is not `join`'s backslash.
    let new = format!("{}/new.sqlite", r.dir.path().display());
    r.run_to_end(&format!(
        "ATTACH '{new}' AS n;\nCREATE TABLE n.items (marker TEXT);\nINSERT INTO n.items VALUES ('new');\nDETACH n;\nCREATE TABLE items (marker TEXT);\nINSERT INTO items VALUES ('old')"
    ));
    assert!(r.tab().summary().unwrap().error.is_none(), "{:?}", r.tab().summary());
    r.run_to_end("SELECT marker FROM items");
    let first = |r: &Rig| {
        let mut s = String::new();
        kvero_core::value::write_plain(r.tab().results()[0].set.cell(0, 0).unwrap(), &mut s);
        s
    };
    assert_eq!(first(&r), "old");

    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&text.replace("old.sqlite", "new.sqlite"));
    assert_eq!(r.tab().connection().database.as_deref(), Some(new.as_str()));
    assert_eq!(first(&r), "old", "the rows stay to be read");
    assert!(r.tab().messages().lines.iter().any(|l| l.text.contains("came from where it connected before")));

    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.no_modal());
    assert!(r.notice().unwrap().contains("run its query again to pin it"), "{:?}", r.notice());
    r.chord("e", M::CONTROL);
    let f = r.modal::<ExportForm>();
    assert!(!f.full_offered() && f.message().contains("before it changed"), "{}", f.message());
    r.key(NamedKey::Escape, NONE);

    // Run again, the result is the new database's, and pins as it shows.
    r.run_to_end("SELECT marker FROM items");
    assert_eq!(first(&r), "new");
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.top::<PinForm>().is_some(), "{:?}", r.notice());
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the pin", |a| a.pins().iter().any(|p| p.name == "items"));
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    r.run_to_end("SELECT marker FROM items");
    assert_eq!(first(&r), "new");
}

/// M6, L29: a profile edited to connect elsewhere gives its tabs a new session (at once, or
/// once their transaction ends) and drops its schema; a new name or environment applies at
/// once without one. Until the replaced session reports its end, what it says is ignored.
#[test]
fn a_profile_that_moves_reconnects_its_tabs() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let opens = |rec: &Recorder| commands(rec, &format!("Open {{ tab: {tab},")).len();
    let rewrite = |r: &mut Rig, extra: &str, file: &str| r.rewrite_config(&sqlite_conn("a", "A2", file, extra));
    let before = opens(&rec);
    rewrite(&mut r, "env = \"prod\"", "a.sqlite");
    assert_eq!(opens(&rec), before, "a new name and environment need no new session");
    assert!(r.tab().connection().is_protected() && r.tab().connection().name == "A2");

    // The schema as loaded, then the file moves: a new session, and the schema loads anew.
    let request = schema(&r, "a").root_request();
    let part = kvero_core::schema::SchemaPart::Tables(vec![]);
    r.event(Event::Schema { connection: "a".into(), request, result: Ok(part) });
    assert!(matches!(schema(&r, "a").tree.top(), kvero_ui::widgets::tree::Children::Loaded(_)));
    let old = r.session_of(tab);
    rewrite(&mut r, "env = \"prod\"", "b.sqlite");
    assert_eq!(opens(&rec), before + 1);
    assert!(schema(&r, "a").untouched());
    // The old session's last words are not the new one's.
    let old_state = |state| Event::Tab { tab, session: old, event: TabEvent::State(state) };
    r.event(old_state(TabState::Idle));
    assert_eq!(r.tab().session_state(), TabState::NotConnected);
    r.event(old_state(TabState::Closed));
    r.tab_event(tab, TabEvent::State(TabState::Connecting));
    assert_eq!(r.tab().session_state(), TabState::Connecting);

    // A transaction open: the tab stays where it is until it ends.
    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Open));
    rewrite(&mut r, "env = \"prod\"", "c.sqlite");
    assert_eq!(opens(&rec), before + 1);
    assert!(r.tab().connection().database.as_deref().unwrap().ends_with("b.sqlite"));
    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Idle));
    assert_eq!(opens(&rec), before + 2);
    assert!(r.tab().connection().database.as_deref().unwrap().ends_with("c.sqlite"));
}

/// Writes the profile `id = "lite"` again with `extra` lines and its database `file`, and lets
/// the window come back into focus, which reads the file again.
fn rewrite_lite(r: &mut Rig, name: &str, file: &str, extra: &str) {
    r.rewrite_config(&sqlite_conn("lite", name, file, extra));
}

const ROWS_5000: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";

/// B17: a paused result keeps the tab's session while the profile moves to prod and read only
/// (a change of where it connects): the environment applies at once, so Protect asks before a
/// DELETE that runs in that tab.
#[test]
fn protect_while_a_profile_change_waits() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "dev.sqlite", "env = \"dev\"")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "dev.sqlite");
    r.run_to_end("CREATE TABLE orders (id INTEGER);\nINSERT INTO orders VALUES (1), (2), (3)");
    r.editor_mut(0).set_text(ROWS_5000);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    rewrite_lite(&mut r, "Lite", "dev.sqlite", "env = \"prod\"\nread_only = true");
    assert!(r.tab().pending_profile().is_some(), "the paused result keeps the session");
    assert!(r.tab().connection().is_protected(), "the environment applies at once");

    let before = r.tab().run_id();
    r.editor_mut(0).set_text("DELETE FROM orders WHERE id = 3");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert!(r.top::<Confirm>().is_some(), "Protect asks; notice {:?}", r.notice());
    // A safety question on production's strip, Cancel focused: a stray Enter runs nothing.
    let d = r.safety_card();
    assert_eq!(d.focused_button(), Some("Cancel"));
    assert!(d.env.as_ref().is_some_and(|s| s.solid && s.word.as_deref() == Some("prod")), "{:?}", d.env);
    assert!(d.verdict.as_ref().is_some_and(|v| v.word == "writes" && v.tables == ["orders"]), "{:?}", d.verdict);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    std::thread::sleep(Duration::from_millis(100));
    r.pump_now();
    assert_eq!(r.tab().run_id(), before, "not run");
}

/// B18: while a profile change waits for a paused result, that result came from where the
/// profile connected before: a full export, which runs on a session of its own and so where the
/// profile connects now, is not offered, and neither is pinning.
#[test]
fn full_export_while_a_profile_change_waits() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "old.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "old.sqlite");
    sqlite_file(r.dir.path(), "new.sqlite");
    let new = r.dir.path().join("new.sqlite").display().to_string();
    let fill = |marker: &str, table: &str| {
        format!("INSERT INTO {table} WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000) SELECT '{marker}' FROM c")
    };
    r.run_to_end(&format!(
        "ATTACH '{new}' AS n;\nCREATE TABLE n.items (marker TEXT);\n{};\nDETACH n;\nCREATE TABLE items (marker TEXT);\n{}",
        fill("new", "n.items"),
        fill("old", "items")
    ));
    assert!(r.tab().summary().unwrap().error.is_none(), "{:?}", r.tab().summary());
    r.editor_mut(0).set_text("SELECT marker FROM items");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);

    rewrite_lite(&mut r, "Lite", "new.sqlite", "");
    assert!(r.tab().pending_profile().is_some());
    assert!(r.tab().results()[0].profile.changed(), "marked as soon as the change waits");
    r.chord("e", M::CONTROL);
    let f = r.modal::<ExportForm>();
    assert!(!f.full_offered() && f.message().contains("before it changed"), "{}", f.message());
    r.key(NamedKey::Escape, NONE);
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.no_modal());
    assert!(r.notice().unwrap().contains("run its query again to pin it"), "{:?}", r.notice());
}

/// R5: the jump host of the connection's SSH profile changes while a transaction keeps the
/// tab's session, then the connection is renamed. The rename does not take the waiting change
/// back: the tab connects again, through the new jump host, once the transaction ends.
#[test]
fn a_waiting_ssh_route_change_survives_a_rename() {
    let conf = |jump: &str, name: &str| {
        format!(
            "[ssh.web]\nhost = \"web.example\"\njump = \"{jump}\"\n\n[ssh.j1]\nhost = \"j1.example\"\n\n[ssh.j2]\nhost = \"j2.example\"\n\n\
             [[connection]]\nid = \"pg\"\nname = \"{name}\"\nengine = \"postgres\"\nhost = \"db\"\nuser = \"u\"\nssh = \"web\"\n"
        )
    };
    let Some(mut r) = Rig::builder().connections(&conf("j1", "Shop")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    assert_eq!(r.tab().connection().id, "pg");
    let opens = |rec: &Recorder| commands(rec, &format!("Open {{ tab: {tab},")).len();
    let rewrite = |r: &mut Rig, text: String| r.rewrite_config(&text);
    let before = opens(&rec);
    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Open));
    rewrite(&mut r, conf("j2", "Shop"));
    assert!(r.tab().pending_profile().is_some(), "the transaction keeps the session on j1");
    rewrite(&mut r, conf("j2", "Shop renamed"));
    assert!(r.tab().pending_profile().is_some(), "the rename leaves the session on j1, so the change still waits");
    assert_eq!(r.tab().connection().name, "Shop renamed");
    assert_eq!(opens(&rec), before);
    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Idle));
    assert_eq!(opens(&rec), before + 1, "a new session, as the profiles are now (through j2)");
    assert!(r.tab().pending_profile().is_none());
}

/// R11: a change that waits for a paused result is taken back by the next one: the profile
/// connects where the session does again, so the change applies as a plain one. Protect then
/// follows the profile's environment, and the result can be pinned and exported in full
/// again. While the session still goes to the prod place, Protect stays on.
#[test]
fn a_waiting_change_taken_back_applies_as_a_plain_one() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "env = \"prod\"")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let opens = |rec: &Recorder| commands(rec, &format!("Open {{ tab: {tab},")).len();
    let rewrite = |r: &mut Rig, file: &str, extra: &str| r.rewrite_config(&sqlite_conn("a", "A", file, extra));
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = last_run(&rec, tab);
    r.run_of(tab, run).one_row(&mut r, false);
    let before = opens(&rec);

    // To another file on dev: it waits, and the session is still prod's.
    rewrite(&mut r, "b.sqlite", "env = \"dev\"");
    assert!(r.tab().pending_profile().is_some() && r.tab().is_protected());
    assert!(r.tab().results()[0].profile.changed());
    // Yet another file: still prod's session.
    rewrite(&mut r, "c.sqlite", "env = \"dev\"");
    assert!(r.tab().pending_profile().is_some() && r.tab().is_protected());
    // Back to the prod file, still saying prod: nothing waits, Protect by the environment.
    rewrite(&mut r, "a.sqlite", "env = \"prod\"");
    assert!(r.tab().pending_profile().is_none() && r.tab().is_protected());
    assert!(!r.tab().results()[0].profile.changed(), "the result came from where the profile connects");

    // Away and back again, now saying dev: a plain change of the environment.
    rewrite(&mut r, "b.sqlite", "env = \"dev\"");
    assert!(r.tab().pending_profile().is_some() && r.tab().is_protected() && r.tab().results()[0].profile.changed());
    rewrite(&mut r, "a.sqlite", "env = \"dev\"");
    assert!(r.tab().pending_profile().is_none());
    assert!(!r.tab().is_protected(), "Protect follows the profile again");
    assert!(!r.tab().results()[0].profile.changed());
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.top::<PinForm>().is_some(), "pinning is offered again: {:?}", r.notice());
    r.key(NamedKey::Escape, NONE);

    // The run ends: the session stays, it is where the profile connects.
    r.run_of(tab, run).send(&mut r, RunEvent::Done { summary: Summary { result_sets: 1, rows: 1, ..Summary::default() }, recorded: true });
    assert_eq!(opens(&rec), before, "no new session");
}

/// A run sent and not started yet keeps the tab's session through a change of where the
/// profile connects, from prod to dev. The engine refuses the run, so nothing keeps the session
/// any more: the change applies then, and the next run goes where the profile connects now,
/// without Protect asking for the prod session it no longer uses.
#[test]
fn a_waiting_change_applies_once_the_run_it_waited_for_is_refused() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "env = \"prod\"")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let opens = |rec: &Recorder| commands(rec, &format!("Open {{ tab: {tab},")).len();
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = last_run(&rec, tab);
    let before = opens(&rec);

    r.rewrite_config(&sqlite_conn("a", "A", "b.sqlite", "env = \"dev\""));
    assert!(r.tab().pending_profile().is_some() && r.tab().is_protected(), "the run sent keeps the prod session");
    assert_eq!(opens(&rec), before);

    r.event(Event::RunRefused { tab, run, why: Refusal::Busy });
    assert_eq!(opens(&rec), before + 1, "a new session, as the profile is now");
    assert!(r.tab().pending_profile().is_none() && !r.tab().is_protected());
    assert!(r.tab().connection().database.as_deref().unwrap().ends_with("b.sqlite"));
}

// ---------------------------------------------------------------------------------------------
// A tab whose connection is replaced, and profile changes that wait for the tab.

fn via_ssh() -> String {
    "[ssh.gw]\nhost = \"gw\"\nuser = \"u\"\nauth = \"agent\"\n\n[ssh.gw2]\nhost = \"gw2\"\nuser = \"u\"\nauth = \"agent\"\n\n\
[[connection]]\nid = \"pg\"\nname = \"PG\"\nengine = \"postgres\"\nssh = \"gw\"\nhost = \"db\"\nuser = \"u\"\n\n\
[[connection]]\nid = \"pg2\"\nname = \"Other\"\nengine = \"postgres\"\nssh = \"gw2\"\nhost = \"db\"\nuser = \"u\"\n\n"
        .to_string()
}

/// The tab switches to another connection while its session still connects. The old session's
/// last words (connecting stopped, its run's end, its task's `Closed`, all under the tab's id)
/// come after the new session's first: they are not the new session's. The tab stays, shows
/// the new connection as not connected yet, and its next run works there.
#[test]
fn the_old_sessions_end_does_not_end_the_new_one() {
    let Some(mut r) = Rig::builder().connections(&via_ssh()).scripted() else { return };
    let tab = r.tab_id();
    assert_eq!(r.tab_of(tab).connection().id, "pg");
    r.run_all("SELECT 1 AS one");
    let old = r.begin(tab);
    r.tab_state(tab, TabState::Connecting);
    assert!(r.status().iter().any(|s| s == "via gw") && r.status().iter().any(|s| s == "connecting…"), "{:?}", r.status());

    r.switch_to("Other");
    assert_eq!(r.tab_of(tab).connection().id, "pg2");
    // The engine: the new tab says it is there, then the old task stops connecting, ends its
    // run and ends.
    r.tab_state(tab, TabState::NotConnected);
    r.tab_state(tab, TabState::Disconnected);
    r.login_failed(&old, DbError::new(Stage::Login, "connecting was cancelled"));
    r.tab_state(tab, TabState::Closed);
    assert!(r.has_tab(tab), "the tab stays");
    let status = r.status();
    assert!(status.iter().any(|s| s == "via gw2") && !status.iter().any(|s| s == "not connected"), "{status:?}");
    assert!(!r.messages(tab).iter().any(|m| m.contains("connecting was cancelled")), "{:?}", r.messages(tab));

    r.run_all("SELECT 2 AS two");
    let new = r.begin(tab);
    r.tab_state(tab, TabState::Connecting);
    assert!(r.status().iter().any(|s| s == "connecting…"), "{:?}", r.status());
    r.login_ok(tab);
    r.tab_state(tab, TabState::Running);
    new.select(&mut r, "two", &[2]);
    new.done(&mut r);
    assert!(r.status().iter().any(|s| s == "via gw2") && !r.status().iter().any(|s| s == "connecting…"), "{:?}", r.status());
    assert_eq!(r.results(tab), ["SELECT 2 AS two"]);
}

/// As above, but the new session's first run starts before the old session's last state comes:
/// the engine runs the two sessions in two tasks, so the old run's cancel can end after the new
/// run started (the engine's `an_open_on_a_tab_replaces_it_and_the_old_task_ends_after` sees
/// this order on SQLite). The status bar still shows the new session connecting.
#[test]
fn the_old_sessions_last_state_after_the_new_run_started_is_not_shown() {
    let Some(mut r) = Rig::builder().connections(&via_ssh()).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let old = r.start(tab);
    old.statement(&mut r, 0, 0..old.sql.len());
    old.columns(&mut r, 0, &["n"]);
    old.rows(&mut r, 0, &[1]);

    r.switch_to("Other");
    r.tab_state(tab, TabState::NotConnected);
    r.run_all("SELECT 2 AS two");
    let new = r.begin(tab);
    r.tab_state(tab, TabState::Connecting);
    // The old session's cancelled run ends: its result, the tab idle, its end, the task's end.
    old.cancelled(&mut r, &[0]);
    r.tab_state(tab, TabState::Closed);
    let status = r.status();
    assert!(status.iter().any(|s| s == "connecting…") && status.iter().any(|s| s == "via gw2"), "the new session still connects: {status:?}");
    r.login_ok(tab);
    r.tab_state(tab, TabState::Running);
    new.select(&mut r, "two", &[2]);
    new.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 2 AS two"]);
}

/// A profile edited to connect elsewhere while a run was sent and has not started: the tab
/// keeps its session until that run ended, so the run is not lost with the old session; then
/// the tab gets a new one.
#[test]
fn a_profile_change_waits_for_a_run_sent_and_not_started() {
    let conns = sqlite("a", "A");
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT 1 AS one");
    let opens = r.opens(tab);
    r.rewrite_config(&conns.replace("a.sqlite", "moved.sqlite"));
    assert_eq!(r.opens(tab), opens, "the session stays while the run waits");

    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 1 AS one");
    run.select(&mut r, "one", &[1]);
    assert_eq!(r.opens(tab), opens);
    run.done(&mut r);
    assert_eq!(r.opens(tab), opens + 1, "a new session once the run ended");
    assert_eq!(r.results(tab), ["SELECT 1 AS one"]);
    assert!(r.tab_of(tab).connection().database.as_deref().unwrap().ends_with("moved.sqlite"));
}

/// A profile change waiting for a paused result, and a run sent while it is paused: the
/// paused run's end does not take the session away from the run sent after it, which runs
/// first; then the tab gets a new session.
#[test]
fn a_profile_change_lets_the_run_sent_after_a_paused_result_go_first() {
    let conns = sqlite("a", "A");
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2, 3]);
    first.pause(&mut r, 0);
    let opens = r.opens(tab);
    r.rewrite_config(&conns.replace("a.sqlite", "moved.sqlite"));
    assert_eq!(r.opens(tab), opens, "the paused result keeps the session");

    r.run_all("SELECT 2 AS two");
    first.cancelled(&mut r, &[0]);
    assert_eq!(r.opens(tab), opens, "the run sent after the pause still waits for the session");
    let second = r.start(tab);
    assert_eq!(second.sql, "SELECT 2 AS two");
    second.select(&mut r, "two", &[2]);
    second.done(&mut r);
    assert_eq!(r.opens(tab), opens + 1);
    assert_eq!(r.results(tab), ["SELECT 2 AS two"]);
}

/// A tab closed with its results and reopened after its profile was renamed has them as they
/// were. Reopened after the profile moved to another database, it has them to be read, marked
/// as from before: pinning them or exporting them in full, which runs their SQL again, would
/// read the new database, so both wait for the query to run again.
#[test]
fn a_tab_reopened_after_its_profile_moved() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "old.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "old.sqlite");
    sqlite_file(r.dir.path(), "new.sqlite");
    r.run_to_end("SELECT 1 AS marker");
    let changed = |r: &Rig| r.tab().results()[0].profile.changed();

    r.chord("w", M::CONTROL);
    r.rewrite_config(&sqlite_conn("lite", "Renamed", "old.sqlite", ""));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.tab().results().len(), 1, "it came back with its result");
    assert!(!changed(&r), "a new name moves nothing");
    assert_eq!(r.notice(), Some("Reopened untitled (Renamed) with its results, on a new session"));

    r.chord("w", M::CONTROL);
    r.rewrite_config(&sqlite_conn("lite", "Renamed", "new.sqlite", ""));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.tab().results().len(), 1, "the rows stay to be read");
    assert!(changed(&r));
    assert!(r.notice().is_some_and(|n| n.contains("its results came from where its connection pointed before it changed")), "{:?}", r.notice());
    assert!(r.tab().messages().lines.iter().any(|l| l.text.contains("came from where it connected before")));
    r.chord("e", M::CONTROL);
    let f = r.modal::<ExportForm>();
    assert!(!f.full_offered() && f.message().contains("before it changed"), "{}", f.message());
}
