//! Open transactions: shown in the status bar, and asked about when closing the tab, switching
//! its connection or quitting would end them.

use super::*;

/// The status bar shows an open transaction while it is open, and the database a session
/// works in after `USE` (as the engine reports it).
#[test]
fn transaction_and_database_in_the_status_bar() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("CREATE TABLE t (x INTEGER)");
    assert!(!r.status().iter().any(|s| s.contains("transaction")));
    r.run_to_end("BEGIN; INSERT INTO t VALUES (1)");
    r.pump_until("the transaction", |a| a.tabs()[0].tx() == kvero_engine::TxState::Open);
    assert!(r.status().contains(&"transaction open".to_string()), "{:?}", r.status());
    r.run_to_end("COMMIT");
    r.pump_until("the end of it", |a| a.tabs()[0].tx() == kvero_engine::TxState::Idle);
    assert!(!r.status().iter().any(|s| s.contains("transaction")));

    // `USE` on a server: the engine reports the session's new database.
    let Some(mut s) = Rig::builder()
        .connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    assert!(s.status().contains(&"erp".to_string()));
    let tab = s.tabs()[0].id();
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: None,
        database: Some("archive".into()),
        schema: None,
        tls: false,
        legacy_tls: false,
        signed_in: None,
    };
    s.tab_event(tab, TabEvent::Connected(info));
    let texts = s.status();
    assert!(texts.contains(&"archive".to_string()) && !texts.contains(&"erp".to_string()), "{texts:?}");
    s.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Failed));
    assert!(s.status().iter().any(|t| t.contains("transaction failed")));
}

/// M12: closing a tab, switching its connection or quitting with a transaction open asks:
/// commit first, or let the server roll it back.
#[test]
fn open_transactions_are_asked_about() {
    use kvero::state::{AfterTx, Confirm};
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    let count = |r: &mut Rig| {
        r.run_to_end("SELECT count(*) FROM t");
        let mut s = String::new();
        kvero_core::value::write_plain(r.tab().results()[0].set.cell(0, 0).unwrap(), &mut s);
        s
    };
    r.run_to_end("CREATE TABLE t (x INTEGER)");
    r.chord("t", M::CONTROL);
    r.run_to_end("BEGIN; INSERT INTO t VALUES (1)");
    r.pump_until("the transaction", |a| a.tabs().active().tx() == kvero_engine::TxState::Open);
    r.chord("w", M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Close(_)))));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.tabs().len(), 2, "Cancel keeps it");
    r.chord("w", M::CONTROL);
    r.key(NamedKey::Enter, NONE); // "Commit and close" has the focus
    r.pump_until("the commit, then the close", |a| a.tabs().len() == 1);
    assert_eq!(count(&mut r), "1", "committed");

    // Rolled back: the tab closes at once and the server drops the change.
    r.chord("t", M::CONTROL);
    r.run_to_end("BEGIN; INSERT INTO t VALUES (2)");
    r.pump_until("the transaction", |a| a.tabs().active().tx() == kvero_engine::TxState::Open);
    r.chord("w", M::CONTROL);
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::Enter, NONE); // "Roll back and close"
    assert_eq!(r.tabs().len(), 1);
    assert_eq!(count(&mut r), "1", "rolled back");

    // Switching the connection asks as well.
    r.run_to_end("BEGIN; INSERT INTO t VALUES (3)");
    r.pump_until("the transaction", |a| a.tabs().active().tx() == kvero_engine::TxState::Open);
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Switch { .. }))));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.tab().connection().id, "a");

    // Quitting: the window waits for the commit.
    assert!(!r.request_quit());
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Quit))));
    r.key(NamedKey::Enter, NONE); // "Commit and quit"
    assert!(!r.quit_ready());
    r.pump_until("the commit before quitting", |a| a.quit_ready());
    assert_eq!(r.tab().tx(), kvero_engine::TxState::Idle);
    r.quit();
}

// ---------------------------------------------------------------------------------------------
// The wait for a COMMIT before a tab closes, switches or the window quits.

/// Opens a transaction in the active tab with a run of `BEGIN`, recorded in the history.
pub(super) fn open_transaction(r: &mut Rig) -> TabId {
    let tab = r.tab_id();
    r.run_all("BEGIN");
    let run = r.start(tab);
    run.statement(r, 0, 0..run.sql.len());
    run.statement_done(r, 0, Summary::default());
    run.end(r, Summary::default(), Some(TxState::Open));
    assert!(r.status().iter().any(|s| s == "transaction open"), "{:?}", r.status());
    tab
}

/// The COMMIT's run ends as `summary` says, the transaction state as `tx` says.
pub(super) fn play_commit(r: &mut Rig, tab: TabId, summary: Summary, tx: Option<TxState>) {
    let run = r.start(tab);
    assert_eq!(run.sql, "COMMIT");
    run.statement(r, 0, 0..run.sql.len());
    run.statement_done(r, 0, summary.clone());
    run.end(r, summary, tx);
}

/// Two tabs on A, a transaction open in the second (the active one).
fn two_tabs_with_a_transaction() -> Option<(Rig, TabId)> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    r.chord("t", M::CONTROL);
    let tab = open_transaction(&mut r);
    Some((r, tab))
}

/// Asks to close the active tab and answers "Commit and close".
pub(super) fn commit_and_close(r: &mut Rig) {
    r.chord("w", M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Close(_)))), "the transaction is asked about");
    r.key(NamedKey::Enter, NONE); // "Commit and close" has the focus
}

/// "Commit and close" sends a COMMIT and closes the tab once it worked.
#[test]
fn commit_and_close_closes_once_the_commit_worked() {
    let Some((mut r, tab)) = two_tabs_with_a_transaction() else { return };
    commit_and_close(&mut r);
    assert_eq!(r.sent_runs(tab).last().map(String::as_str), Some("COMMIT"));
    assert_eq!(r.notice().unwrap_or_default(), "Committing…");
    assert!(r.has_tab(tab) && !r.closed(tab), "it waits for the COMMIT");
    play_commit(&mut r, tab, Summary::default(), Some(TxState::Idle));
    assert!(!r.has_tab(tab) && r.closed(tab), "closed once committed; notice {:?}", r.notice().unwrap_or_default());
}

/// A COMMIT that fails keeps the tab and says why.
#[test]
fn a_failed_commit_keeps_the_tab() {
    let Some((mut r, tab)) = two_tabs_with_a_transaction() else { return };
    commit_and_close(&mut r);
    let e = DbError::new(Stage::Query, "FOREIGN KEY constraint failed");
    play_commit(&mut r, tab, Summary { error: Some(e), ..Summary::default() }, None);
    assert!(r.has_tab(tab) && !r.closed(tab));
    assert!(
        r.notice().unwrap_or_default().starts_with("Not committed (") && r.notice().unwrap_or_default().ends_with("nothing was closed"),
        "{}",
        r.notice().unwrap_or_default()
    );
    assert!(r.status().iter().any(|s| s == "transaction open"), "{:?}", r.status());
}

/// A COMMIT the engine refused (the tab was busy) keeps the tab, its transaction open, and the
/// notice says why. (Today the refusal's own text replaces the "Not committed (…)" notice at
/// once; either says why.)
#[test]
fn a_refused_commit_keeps_the_tab() {
    let Some((mut r, tab)) = two_tabs_with_a_transaction() else { return };
    commit_and_close(&mut r);
    r.refuse(tab, "a query is still running in this tab; cancel it first");
    assert!(r.has_tab(tab) && !r.closed(tab));
    assert!(r.notice().unwrap_or_default().contains("a query is still running in this tab; cancel it first"), "{}", r.notice().unwrap_or_default());
    assert!(r.messages(tab).iter().any(|m| m.ends_with("a query is still running in this tab; cancel it first")), "{:?}", r.messages(tab));
    assert!(r.status().iter().any(|s| s == "transaction open"), "{:?}", r.status());
}

/// The user's own COMMIT, sent before "Commit and close" and not started yet, runs first and
/// commits. The tab closes then: what the user asked for is done, and the app's COMMIT, which
/// would find no transaction, does not stop it. (If the app waits for its own COMMIT, the
/// engine runs it: SQLite says there is no transaction.)
#[test]
fn the_users_commit_sent_before_ends_the_transaction_and_the_tab_closes() {
    let Some((mut r, tab)) = two_tabs_with_a_transaction() else { return };
    r.run_all("COMMIT");
    commit_and_close(&mut r);
    assert_eq!(r.sent_runs(tab), ["BEGIN", "COMMIT", "COMMIT"], "the user's, then the app's");
    play_commit(&mut r, tab, Summary::default(), Some(TxState::Idle));
    if r.has_tab(tab) && !r.closed(tab) {
        let e = DbError::new(Stage::Query, "cannot commit - no transaction is active");
        play_commit(&mut r, tab, Summary { error: Some(e), ..Summary::default() }, None);
    }
    assert!(!r.has_tab(tab) && r.closed(tab), "notice {:?}", r.notice().unwrap_or_default());
    assert!(!r.notice().unwrap_or_default().starts_with("Not committed"), "{}", r.notice().unwrap_or_default());
}

/// The app's COMMIT is refused, and the user's own COMMIT, sent after it, runs and commits: the
/// close was stopped by the refusal and stays stopped; nothing closes by itself later.
#[test]
fn a_refused_commit_stops_the_close_even_when_the_users_commit_runs_after_it() {
    let Some((mut r, tab)) = two_tabs_with_a_transaction() else { return };
    commit_and_close(&mut r);
    r.refuse(tab, "a query is still running in this tab; cancel it first");
    assert!(r.notice().unwrap_or_default().contains("a query is still running in this tab"), "{}", r.notice().unwrap_or_default());
    r.run_all("COMMIT");
    play_commit(&mut r, tab, Summary::default(), Some(TxState::Idle));
    assert!(r.has_tab(tab) && !r.closed(tab));
    assert!(!r.status().iter().any(|s| s == "transaction open"), "{:?}", r.status());
}

/// "Commit and quit" with transactions open in two tabs: the window may close once both
/// COMMITs worked, whichever ends first; one that fails stops it.
#[test]
fn commit_and_quit_waits_for_every_commit() {
    for second_fails in [false, true] {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
        let one = open_transaction(&mut r);
        r.chord("t", M::CONTROL);
        let two = open_transaction(&mut r);
        assert!(!r.request_quit());
        assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Quit))));
        r.key(NamedKey::Enter, NONE); // "Commit and quit"
        assert_eq!((r.sent_runs(one).last().unwrap().as_str(), r.sent_runs(two).last().unwrap().as_str()), ("COMMIT", "COMMIT"));
        play_commit(&mut r, two, Summary::default(), Some(TxState::Idle));
        assert!(!r.quit_ready(), "the other COMMIT is still to come");
        if second_fails {
            let e = DbError::new(Stage::Query, "database is locked");
            play_commit(&mut r, one, Summary { error: Some(e), ..Summary::default() }, None);
            assert!(!r.quit_ready());
            assert!(r.notice().unwrap_or_default().starts_with("Not committed"), "{}", r.notice().unwrap_or_default());
        } else {
            play_commit(&mut r, one, Summary::default(), Some(TxState::Idle));
            assert!(r.quit_ready());
        }
    }
}
