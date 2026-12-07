//! The history the runtime records into, on SQLite files and Local, without Docker: one that
//! could not be opened at start is opened at the next run, and the end of a run says whether the
//! history has it.

mod common;

use std::time::Duration;

use common::{Harness, answers, hold_history, options, run_done, sqlite_connection};
use kvero_core::driver::Stage;
use kvero_engine::{Event, History, HistoryLimits, LOCAL_CONNECTION_ID, RunEvent};

const T: Duration = Duration::from_secs(20);

/// A history the engine cannot open at start is opened again at the next run: the runs from
/// then on are recorded. Before, the engine recorded nothing more until it was started again.
#[test]
fn history_is_recorded_once_it_can_be_opened() {
    let dir = tempfile::tempdir().unwrap();
    // The history's folder is a file at first, so the history cannot be opened.
    let state = dir.path().join("state");
    std::fs::write(&state, "").unwrap();
    let mut h = Harness::start(options(dir.path(), Vec::new(), Vec::new()), answers("unused"));
    let e = h.wait_for(T, |e| matches!(e, Event::Error(_)));
    assert!(matches!(&e, Event::Error(error) if error.stage == Stage::File && error.message.starts_with(&state.display().to_string())), "{e:?}");
    h.open(1, LOCAL_CONNECTION_ID);
    h.run(1, "SELECT 'lost' AS x", false);

    std::fs::remove_file(&state).unwrap();
    h.run(1, "SELECT 'kept' AS x", false);
    h.run(1, "SELECT 'also kept' AS x", false);
    h.stop();
    let hist = History::open(&state.join("history.db"), HistoryLimits::default()).unwrap();
    let sql: Vec<String> = hist.search("", None, 10).unwrap().into_iter().map(|e| e.sql).collect();
    assert_eq!(sql, ["SELECT 'also kept' AS x", "SELECT 'kept' AS x"]);
}

/// B72: the end of a run says whether the history has it, since the app asks before closing a
/// tab whose text is not there. A write that waited out the busy timeout on a locked history
/// file did not happen, and nothing is recorded without a history file.
#[test]
fn runs_say_whether_the_history_has_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 1;").unwrap();
    let recorded = |h: &mut Harness, sql: &str| {
        h.send_run(1, sql);
        match h.wait_for(T, |e| run_done(e, 1)).run() {
            Some((_, _, RunEvent::Done { recorded, .. })) => *recorded,
            _ => unreachable!(),
        }
    };
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    assert!(recorded(&mut h, "SELECT 1"));
    let lock = hold_history(dir.path());
    assert!(!recorded(&mut h, "SELECT 2"), "the history stayed locked");
    drop(lock);
    assert!(recorded(&mut h, "SELECT 3"));
    h.stop();

    let mut opts = options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new());
    opts.history = None;
    let mut h = Harness::start(opts, answers("unused"));
    h.open(1, "lite");
    assert!(!recorded(&mut h, "SELECT 1"));
    h.stop();
}
