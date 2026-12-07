//! Pins into Local through the runtime, on SQLite files, without Docker: written while a Local
//! result is paused, their progress and cancel, a cancel of one that waits on its tab, and a drop
//! during its refresh.

mod common;

use std::time::Duration;

use common::{Harness, answers, hold_core, hold_history, options, paused, sqlite_connection, tab_state};
use kvero_core::result::ResultState;
use kvero_engine::{Command, Event, JobEnd, LOCAL_CONNECTION_ID, PinRequest, PinStage, TabId, TabState};

const T: Duration = Duration::from_secs(20);

/// A Local tab paused in a result does not keep pins out of Local: a new pin and the refresh of
/// the very table it reads are written at once, and the paused result goes on as it began.
#[test]
fn pins_are_written_while_a_local_result_is_paused() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.sqlite");
    let source = rusqlite::Connection::open(&db).unwrap();
    source
        .execute_batch(
            "CREATE TABLE big (x INTEGER);
             INSERT INTO big WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c;",
        )
        .unwrap();
    let mut opts = options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new());
    opts.settings.row_page = 100;
    let mut h = Harness::start(opts, answers("unused"));
    let pin = |h: &mut Harness, name: &str, sql: &str| {
        h.send(Command::Pin {
            pin: PinRequest { name: name.into(), connection: "lite".into(), sql: sql.into(), trim_trailing_spaces: false, range: None },
            tab: None,
        });
        let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name: n, .. } if n == name));
        let Event::PinDone { end, .. } = done else { unreachable!() };
        end
    };
    assert_eq!(pin(&mut h, "items", "SELECT x FROM big"), JobEnd::Done(5000));

    h.open(1, LOCAL_CONNECTION_ID);
    h.seen.clear();
    h.send_run(1, "SELECT x FROM items ORDER BY x");
    h.wait_for(T, |e| paused(e, 1));

    // Before, each of these waited out the busy timeout and failed with "database is locked".
    let t0 = std::time::Instant::now();
    assert_eq!(pin(&mut h, "more", "SELECT 1 AS one"), JobEnd::Done(1));
    source.execute_batch("INSERT INTO big VALUES (5001)").unwrap();
    h.send(Command::RefreshPins { refresh: 0, names: vec!["items".into()], then: None });
    let done = h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(done, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{done:?}");
    assert!(t0.elapsed() < Duration::from_secs(5), "the pins took {:?}", t0.elapsed());

    // The paused result reads on from the table as it was when it started.
    h.send(Command::FetchMore { tab: 1 });
    let o = h.collect(1, true, T);
    assert!(o.summary.error.is_none() && !o.summary.cancelled, "{:?}", o.summary);
    assert_eq!(o.sets[0].rows(), 5000);
    assert_eq!(o.sets[0].state(), ResultState::Complete);
    assert_eq!(h.run(1, "SELECT count(*) FROM items", false).text(0, 0, 0), "5001");
    assert_eq!(h.run(1, "SELECT one FROM more", false).text(0, 0, 0), "1");

    let scratch = h.scratch.clone();
    h.stop();
    let left: Vec<_> = std::fs::read_dir(&scratch).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the scratch database and its log are deleted on exit: {left:?}");
}

/// A pin that names an MCP tab runs on a session of its own: the client's session is read-only
/// and rolled back after each statement, and the tab is left as it was, never connected.
#[test]
fn a_pin_never_runs_on_an_mcp_tab() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1), (2);").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.send(Command::OpenMcp { tab: 2, session: 0, connection: "lite".into() });
    h.send(Command::Pin {
        pin: PinRequest { name: "from_mcp".into(), connection: "lite".into(), sql: "SELECT x FROM t".into(), trim_trailing_spaces: false, range: None },
        tab: Some(2),
    });
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "from_mcp"));
    assert!(matches!(done, Event::PinDone { end: JobEnd::Done(2), .. }), "{done:?}");
    let used = |e: &Event| matches!(e, Event::Tab { tab: 2, .. }) && !tab_state(e, 2, TabState::NotConnected);
    assert!(!h.seen.iter().any(used), "the MCP tab was used: {:?}", h.seen);
    h.stop();
}

/// A pin shows from the moment it is asked for, counts its rows while they come, can be stopped,
/// and does not get in the way of another pin running beside it.
#[test]
fn pins_report_progress_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("big.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE small (id INTEGER, name TEXT); INSERT INTO small VALUES (1, 'a'), (2, 'b'), (3, 'c');")
        .unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    let pin = |name: &str, sql: &str| Command::Pin {
        pin: PinRequest { name: name.into(), connection: "lite".into(), sql: sql.into(), trim_trailing_spaces: false, range: None },
        tab: None,
    };
    let endless = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x, 'row ' || x AS label FROM c";

    // The big one starts and is told before any row; the small one beside it finishes.
    h.send(pin("big", endless));
    let first = h.wait_for(T, |e| matches!(e, Event::PinProgress { .. }));
    assert!(
        matches!(&first, Event::PinProgress { name, connection_name, stage: PinStage::Connecting } if name == "big" && connection_name == "file lite"),
        "{first:?}"
    );
    h.wait_for(T, |e| matches!(e, Event::PinProgress { name, stage: PinStage::Rows(n), .. } if name == "big" && *n > 0));
    h.send(pin("small", "SELECT id, name FROM small"));
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "small"));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Done(3), .. }), "{done:?}");

    // The same table is not pinned twice at once, also not under its name in other letters'
    // case, which SQLite takes for the same table. The refusal is not the running pin's end,
    // which goes on.
    h.send(pin("big", "SELECT 1"));
    let twice = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } | Event::PinRefused { name, .. } if name == "big"));
    assert!(matches!(&twice, Event::PinRefused { error, .. } if error.message.contains("being pinned already")), "{twice:?}");
    h.send(pin("BIG", "SELECT 1"));
    let twice = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } | Event::PinRefused { name, .. } if name == "BIG"));
    assert!(matches!(&twice, Event::PinRefused { error, .. } if error.message.contains("being pinned already")), "{twice:?}");
    h.seen.clear();
    h.wait_for(T, |e| matches!(e, Event::PinProgress { name, stage: PinStage::Rows(_), .. } if name == "big"));

    // Cancelling ends the big one; nothing of it stays.
    h.send(Command::CancelPin { name: "big".into() });
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "big"));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Cancelled, .. }), "{done:?}");
    h.open(1, LOCAL_CONNECTION_ID);
    let o = h.run(1, "SELECT name FROM sqlite_master ORDER BY name", false);
    assert_eq!(o.rows(0), [["small"]]);
    let o = h.run(1, "SELECT name FROM small ORDER BY id", false);
    assert_eq!(o.rows(0), [["a"], ["b"], ["c"]]);

    // The name is free again after the cancel.
    h.send(pin("big", "SELECT id FROM small"));
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "big"));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Done(3), .. }), "{done:?}");

    // `Big` replaces `big`: one table, one pin, under the name as spelled now. Refreshing and
    // dropping find it under either spelling.
    h.seen.clear();
    h.send(pin("Big", "SELECT id FROM small WHERE id < 3"));
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "Big"));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Done(2), .. }), "{done:?}");
    let pins = |h: &Harness| -> Vec<String> {
        h.seen.iter().rev().find_map(|e| if let Event::Pins(p) = e { Some(p.iter().map(|p| p.name.clone()).collect()) } else { None }).unwrap()
    };
    assert_eq!(pins(&h), ["small", "Big"]);
    let o = h.run(1, "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name", false);
    assert_eq!(o.rows(0), [["Big"], ["small"]]);
    h.send(Command::RefreshPins { refresh: 0, names: vec!["BIG".into()], then: None });
    let done = h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(done, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{done:?}");
    assert_eq!(h.run(1, "SELECT count(*) FROM big", false).text(0, 0, 0), "2");
    h.send(Command::DropPin { name: "big".into() });
    let left = h.wait_for(T, |e| matches!(e, Event::Pins(p) if p.len() == 1));
    assert!(matches!(&left, Event::Pins(p) if p[0].name == "small"), "{left:?}");
    h.stop();
}

/// The tables in the Local file, staging tables included.
fn local_tables(h: &mut Harness, tab: TabId) -> Vec<String> {
    let o = h.run(tab, "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name", false);
    o.rows(0).into_iter().map(|mut r| r.remove(0)).collect()
}

/// CancelPin for a pin that waits on its tab stops that pin when its turn comes, and nothing
/// else. Before, the pin was not stopped at all, and a run of the tab's ahead of it was
/// cancelled in its place.
#[test]
fn cancelling_a_pin_queued_on_its_tab_stops_that_pin_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE big (x INTEGER);
             INSERT INTO big WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c;",
        )
        .unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    h.open(2, "lite");
    h.open(3, LOCAL_CONNECTION_ID);
    let pin = |name: &str| Command::Pin {
        pin: PinRequest { name: name.into(), connection: "lite".into(), sql: "SELECT x FROM big".into(), trim_trailing_spaces: false, range: None },
        tab: Some(1),
    };
    let cancelled = |e: &Event| matches!(e, Event::PinDone { end: JobEnd::Cancelled, .. });
    // The engine has made the history file by the time a run is done.
    h.run(2, "SELECT 1", false);

    // Pin and cancel are taken up together: the pin is still waiting for the tab's task.
    let lock = hold_history(dir.path());
    hold_core(&mut h, 2);
    h.send(pin("first"));
    h.send(Command::CancelPin { name: "first".into() });
    h.collect(2, false, T);
    drop(lock);
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "first"));
    assert!(cancelled(&done), "{done:?}");

    // The pin waits behind a run of the tab's, paused at its first page: the cancel is the pin's.
    let lock = hold_history(dir.path());
    hold_core(&mut h, 2);
    h.send_run(1, "SELECT x FROM big ORDER BY x");
    h.send(pin("second"));
    h.collect(2, false, T);
    drop(lock);
    h.wait_for(T, |e| paused(e, 1));
    h.send(Command::CancelPin { name: "second".into() });
    h.send(Command::FetchMore { tab: 1 });
    let o = h.collect(1, true, T);
    assert!(!o.summary.cancelled && o.summary.error.is_none(), "the run is not cancelled: {:?}", o.summary);
    assert_eq!(o.sets[0].rows(), 5000);
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name, .. } if name == "second"));
    assert!(cancelled(&done), "{done:?}");
    assert!(local_tables(&mut h, 3).is_empty(), "nothing was pinned");
    h.stop();
}

/// DropPin while the pin is being refreshed drops it for good. Before, the refresh put its new
/// table in place afterwards, and the pin was back.
#[test]
fn dropping_a_pin_during_its_refresh_drops_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.sqlite");
    let source = rusqlite::Connection::open(&db).unwrap();
    source.execute_batch("CREATE TABLE src (x INTEGER); INSERT INTO src VALUES (1), (2), (3);").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    h.open(3, LOCAL_CONNECTION_ID);
    let pin = |h: &mut Harness, name: &str| {
        h.send(Command::Pin {
            pin: PinRequest { name: name.into(), connection: "lite".into(), sql: "SELECT x FROM src".into(), trim_trailing_spaces: false, range: None },
            tab: None,
        });
        let done = h.wait_for(T, |e| matches!(e, Event::PinDone { name: n, .. } if n == name));
        assert!(matches!(&done, Event::PinDone { end: JobEnd::Done(3), .. }), "{done:?}");
    };
    pin(&mut h, "items");
    pin(&mut h, "other");

    // The refresh is under way, writing rows, when the drop comes.
    source
        .execute_batch(
            "DROP TABLE src;
             CREATE VIEW src AS WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2000000) SELECT x FROM c;",
        )
        .unwrap();
    h.seen.clear();
    h.send(Command::RefreshPins { refresh: 0, names: vec!["items".into()], then: None });
    h.wait_for(T, |e| matches!(e, Event::PinProgress { name, stage: PinStage::Rows(_), .. } if name == "items"));
    h.send(Command::DropPin { name: "items".into() });
    h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    let pins = h.wait_for(T, |e| matches!(e, Event::Pins(p) if p.len() == 1));
    assert!(matches!(&pins, Event::Pins(p) if p[0].name == "other"), "{pins:?}");
    // Nothing puts it back afterwards.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(local_tables(&mut h, 3), ["other"]);
    assert!(!h.seen.iter().any(|e| matches!(e, Event::Pins(p) if p.len() != 1)), "the pin came back");

    // The refresh is asked for and the drop comes at once, before the refresh starts.
    let lock = hold_history(dir.path());
    hold_core(&mut h, 1);
    h.send(Command::RefreshPins { refresh: 0, names: Vec::new(), then: None });
    h.send(Command::DropPin { name: "other".into() });
    h.collect(1, false, T);
    drop(lock);
    let done = h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(done, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{done:?}");
    h.wait_for(T, |e| matches!(e, Event::Pins(p) if p.is_empty()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(local_tables(&mut h, 3).is_empty());
    assert!(!h.seen.iter().any(|e| matches!(e, Event::PinProgress { name, .. } if name == "other")), "the dropped pin was refreshed");
    h.stop();
}
