//! Uploads through the runtime (PLAN-UPLOAD) into the session of a tab on an SQLite file,
//! without Docker: the rows of a Local query in a temporary table the user's `UPDATE` joins,
//! the refusals before anything is made, a value only the server refuses found by the split,
//! duplicate keys, cancel, and the temporary tables asked after and dropped. The servers'
//! own tests are in `upload_servers.rs`.

mod common;

use std::time::Duration;

use common::upload::{columns, prepare, target_table, upload};
use common::{Harness, answers, options, sqlite_connection, tab_state};
use kvero_core::driver::Engine as Kind;
use kvero_engine::{Command, Event, JobEnd, LOCAL_CONNECTION_ID, TabEvent, TabState, TemporaryEvent, UploadEvent, UploadStage};

const T: Duration = Duration::from_secs(60);

/// The Local tab the rows come from, and the tab of the SQLite file they go to.
const LOCAL: u64 = 1;
const SHOP: u64 = 2;

/// An engine with the file `shop` (its table `orders` of 2,500 rows priced 1) and Local's table
/// `fix` with a new price for each of them, the tabs open.
fn shop() -> (tempfile::TempDir, Harness) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, price NUMERIC, name TEXT);
             INSERT INTO orders WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2500) SELECT x, 1, 'order ' || x FROM c;",
        )
        .unwrap();
    let mut read_only = sqlite_connection("shop_ro", &db);
    read_only.read_only = true;
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("shop", &db), read_only], Vec::new()), answers("unused"));
    h.open(LOCAL, LOCAL_CONNECTION_ID);
    h.open(SHOP, "shop");
    let o = h.run(
        LOCAL,
        "CREATE TABLE fix AS WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 2500) \
         SELECT x AS id, x * 1.5 AS price, 'order ' || x AS name FROM c",
        false,
    );
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    (dir, h)
}

/// The first value of `sql` run in `tab`. A run the tab refuses as busy is sent again: the
/// Local tab serves an upload's copy for a moment after the upload ends.
fn one(h: &mut Harness, tab: u64, sql: &str) -> String {
    let deadline = std::time::Instant::now() + T;
    loop {
        let run = h.send_run(tab, sql);
        let e = h.wait_for(T, |e| {
            matches!(e, Event::RunRefused { tab: t, run: r, .. } if *t == tab && *r == run)
                || matches!(e.run(), Some((t, r, kvero_engine::RunEvent::Started)) if t == tab && r == run)
        });
        if matches!(e, Event::RunRefused { .. }) {
            assert!(std::time::Instant::now() < deadline, "the tab stayed busy");
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        h.seen.push(e);
        let o = h.collect(tab, false, T);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        return o.text(0, 0, 0);
    }
}

/// The copies left in Local's scratch file.
fn copies(h: &mut Harness) -> String {
    one(h, LOCAL, "SELECT count(*) FROM sqlite_master WHERE name LIKE '\\_kvero\\_upload\\_tmp\\_%' ESCAPE '\\'")
}

/// The rows of a Local query go into a temporary table of the target tab's session, typed as
/// the target table's columns, with the key after them; the user's `UPDATE` joins it there.
#[test]
fn an_upload_fills_a_temporary_table_that_the_users_update_joins() {
    let (_dir, mut h) = shop();
    let prepared = prepare(&mut h, 1, Some(LOCAL), "SELECT id, price, name AS label FROM fix ORDER BY id;", SHOP).unwrap();
    assert_eq!(prepared.measure.rows, 2500);
    assert_eq!(prepared.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "price", "label"]);
    assert_eq!(copies(&mut h), "1", "the copy stays while the dialog is open");

    let target = target_table(&mut h, 1, "orders").unwrap();
    let shown: Vec<_> = target.iter().map(|c| format!("{} {}", c.name, c.type_sql)).collect();
    assert_eq!(shown, ["id INTEGER", "price NUMERIC", "name TEXT"]);
    assert!(target_table(&mut h, 1, "nothing").unwrap_err().message.contains("no table nothing"));
    assert!(target_table(&mut h, 1, "orders; DROP TABLE orders").unwrap_err().message.contains("not a table name"));

    let cols = columns(Kind::Sqlite, &prepared, &target, &["id"]);
    let u = upload(&mut h, 1, "fixes", cols).done();
    assert_eq!((u.table.as_str(), u.rows, u.key), ("fixes", 2500, true));
    let stages: Vec<_> = h.seen.iter().filter_map(|e| if let Event::Upload { event: UploadEvent::Progress(s), .. } = e { Some(*s) } else { None }).collect();
    assert!(stages.contains(&UploadStage::Checking(0)) && stages.contains(&UploadStage::Sending(0)) && stages.contains(&UploadStage::Key), "{stages:?}");
    assert_eq!(copies(&mut h), "0", "the copy is dropped before the end is told");

    assert_eq!(one(&mut h, SHOP, "SELECT count(*) || ' ' || sum(id) || ' ' || typeof(min(price)) FROM fixes"), "2500 3126250 real");
    let o = h.run(SHOP, "UPDATE orders SET price = f.price FROM fixes AS f WHERE orders.id = f.id", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM orders WHERE price = id * 1.5"), "2500");
    // The key is there: a second row of a key is refused.
    let o = h.run(SHOP, "INSERT INTO fixes (id, price, label) VALUES (1, 2, 'x')", false);
    assert!(o.summary.error.is_some_and(|e| e.message.contains("UNIQUE")));
    // Of Local's tables, only the source is left.
    let tables = one(&mut h, LOCAL, "SELECT group_concat(name) FROM sqlite_master WHERE type = 'table'");
    assert_eq!(tables, "fix");

    // The tab's temporary tables, asked after and dropped.
    h.send(Command::CheckTemporary { tab: SHOP, names: vec!["fixes".into(), "gone".into()] });
    assert_eq!(still(&mut h), ["fixes"]);
    // In the user's own transaction the check leaves it open, and the drop is refused: neither
    // commits nor rolls back what the user has not decided on.
    let o = h.run(SHOP, "BEGIN; CREATE TABLE undecided (x)", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    h.send(Command::CheckTemporary { tab: SHOP, names: vec!["fixes".into()] });
    assert_eq!(still(&mut h), ["fixes"]);
    h.send(Command::DropTemporary { tab: SHOP, name: "fixes".into() });
    let e = h.wait_for(T, |e| matches!(e, Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Dropped { .. }), .. }));
    let Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Dropped { result: Err(why), .. }), .. } = e else { panic!("{e:?}") };
    assert!(why.message.contains("in a transaction"), "{why:?}");
    let o = h.run(SHOP, "ROLLBACK", false);
    assert!(o.summary.error.is_none(), "the transaction was still open: {:?}", o.summary.error);
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM sqlite_master WHERE name = 'undecided'"), "0");
    h.send(Command::DropTemporary { tab: SHOP, name: "fixes".into() });
    let e = h.wait_for(T, |e| matches!(e, Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Dropped { .. }), .. }));
    assert!(matches!(e, Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Dropped { result: Ok(()), .. }), .. }), "{e:?}");
    h.send(Command::CheckTemporary { tab: SHOP, names: vec!["fixes".into()] });
    assert!(still(&mut h).is_empty());
}

fn still(h: &mut Harness) -> Vec<String> {
    let e = h.wait_for(T, |e| matches!(e, Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Still { .. }), .. }));
    let Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Still { there, .. }), .. } = e else { unreachable!() };
    there.unwrap()
}

/// What is refused before anything is made leaves the upload ready for another try with other
/// choices; a value only the server refuses is found by halving the batch, and the error names
/// its row and key, the table gone with it.
#[test]
fn refusals_leave_the_upload_ready_and_the_split_names_the_row() {
    let (_dir, mut h) = shop();
    let prepared = prepare(&mut h, 1, None, "SELECT id, price, name FROM fix ORDER BY id", SHOP).unwrap();
    let target = target_table(&mut h, 1, "orders").unwrap();
    let cols = columns(Kind::Sqlite, &prepared, &target, &["id"]);

    assert!(upload(&mut h, 1, "orders", cols.clone()).refused().contains("names a table or view already"));
    assert!(upload(&mut h, 1, "Select", cols.clone()).refused().contains("reserved word"));
    assert!(upload(&mut h, 1, "_kvero_x", cols.clone()).refused().contains("reserved"));
    // A value its column cannot hold, found before the table is made.
    let mut wrong = cols.clone();
    wrong[2].type_sql = "INTEGER".into();
    let why = upload(&mut h, 1, "fixes", wrong).refused();
    assert!(why.starts_with("Row 1: name "), "{why}");
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM sqlite_temp_master"), "0");
    // In a transaction, the tab refuses.
    one(&mut h, SHOP, "BEGIN; SELECT 1");
    assert!(upload(&mut h, 1, "fixes", cols.clone()).refused().contains("commit or roll back first"));
    one(&mut h, SHOP, "ROLLBACK; SELECT 1");

    // Only the server refuses row 1,234: the batches are halved until it is found.
    let mut checked = cols.clone();
    checked[0].type_sql = "INTEGER CHECK (id <> 1234)".into();
    let why = upload(&mut h, 1, "fixes", checked).failed();
    assert!(why.starts_with("Row 1,234 (id = 1234): ") && why.contains("CHECK"), "{why}");
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM sqlite_temp_master"), "0", "the table that held some rows is dropped");
    // The upload is over, its copy gone.
    assert!(upload_after_end(&mut h).is_none());
    assert_eq!(copies(&mut h), "0");
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM orders"), "2500");
}

/// An upload that is over takes no further `Upload`: nothing comes.
fn upload_after_end(h: &mut Harness) -> Option<Event> {
    h.send(Command::Upload { upload: 1, spec: kvero_engine::UploadSpec { name: "late".into(), columns: Vec::new() } });
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        if let Some(e) = h.next(Duration::from_millis(100))
            && matches!(e, Event::Upload { upload: 1, .. })
        {
            return Some(e);
        }
    }
    None
}

/// Keys the rows hold twice keep the key from being added: the duplicates are named, and the
/// table is dropped, as an `UPDATE` would take either row.
#[test]
fn duplicate_keys_are_named_and_the_table_dropped() {
    let (_dir, mut h) = shop();
    let prepared = prepare(&mut h, 1, Some(LOCAL), "SELECT id % 1000 AS k, price FROM fix", SHOP).unwrap();
    let cols = columns(Kind::Sqlite, &prepared, &[], &["k"]);
    let why = upload(&mut h, 1, "fixes", cols).failed();
    assert!(why.starts_with("The key (k) is not unique on the server: "), "{why}");
    assert!(
        why.contains(" (3 rows); ") && why.ends_with("and maybe more. Two rows for one target row would update it with either one, so the table was dropped."),
        "{why}"
    );
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM sqlite_temp_master WHERE type = 'table'"), "0");
}

/// A cancel stops the upload and drops what it made; the tab and Local go on.
#[test]
fn a_cancelled_upload_leaves_nothing() {
    let (_dir, mut h) = shop();
    let big = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 300000) SELECT x AS id, printf('%040d', x) AS pad FROM c";
    let prepared = prepare(&mut h, 1, Some(LOCAL), big, SHOP).unwrap();
    assert_eq!(prepared.measure.rows, 300_000);
    let cols = columns(Kind::Sqlite, &prepared, &[], &["id"]);
    h.send(Command::Upload { upload: 1, spec: kvero_engine::UploadSpec { name: "big".into(), columns: cols } });
    h.send(Command::CancelUpload { upload: 1 });
    let e = h.wait_for(T, |e| matches!(e, Event::Upload { event: UploadEvent::Done(_), .. }));
    let Event::Upload { event: UploadEvent::Done(r), .. } = e else { unreachable!() };
    assert_eq!(r, JobEnd::Cancelled);
    assert_eq!(one(&mut h, SHOP, "SELECT count(*) FROM sqlite_temp_master"), "0");
    assert_eq!(copies(&mut h), "0");

    // Cancelled while the dialog is open, the copy goes.
    prepare(&mut h, 2, Some(LOCAL), "SELECT 1 AS one", SHOP).unwrap();
    assert_eq!(copies(&mut h), "1");
    h.send(Command::CancelUpload { upload: 2 });
    let e = h.wait_for(T, |e| matches!(e, Event::Upload { upload: 2, event: UploadEvent::Done(_) }));
    assert!(matches!(e, Event::Upload { event: UploadEvent::Done(JobEnd::Cancelled), .. }), "{e:?}");
    assert_eq!(copies(&mut h), "0");

    // The Local tab it came from closed first: the copy, a table of the scratch file, is
    // dropped on a session of the upload's own.
    const OTHER: u64 = 5;
    h.open(OTHER, LOCAL_CONNECTION_ID);
    prepare(&mut h, 3, Some(OTHER), "SELECT 1 AS one", SHOP).unwrap();
    assert_eq!(copies(&mut h), "1");
    h.send(Command::Close { tab: OTHER });
    h.wait_for(T, |e| tab_state(e, OTHER, TabState::Closed));
    h.send(Command::CancelUpload { upload: 3 });
    let e = h.wait_for(T, |e| matches!(e, Event::Upload { upload: 3, event: UploadEvent::Done(_) }));
    assert!(matches!(e, Event::Upload { event: UploadEvent::Done(JobEnd::Cancelled), .. }), "{e:?}");
    assert_eq!(copies(&mut h), "0");
}

/// What cannot be uploaded at all is refused before any copy is made.
#[test]
fn what_cannot_be_uploaded_is_refused_at_once() {
    let (_dir, mut h) = shop();
    h.open(3, "shop_ro");
    let why = prepare(&mut h, 1, None, "SELECT 1 AS one", 3).unwrap_err().message;
    assert!(why.contains("read-only") && why.contains("VALUES table"), "{why}");
    h.open(4, LOCAL_CONNECTION_ID);
    assert!(prepare(&mut h, 2, None, "SELECT 1 AS one", 4).unwrap_err().message.contains("in Local already"));
    let why = prepare(&mut h, 3, None, "DELETE FROM fix", SHOP).unwrap_err().message;
    assert!(why.contains("must only read"), "{why}");
    assert!(prepare(&mut h, 4, None, "SELECT 1; SELECT 2", SHOP).unwrap_err().message.contains("one Local query"));
    assert!(prepare(&mut h, 5, Some(SHOP), "SELECT 1", SHOP).unwrap_err().message.contains("Local tab"));
    assert!(prepare(&mut h, 6, None, "SELECT * FROM nothing_here", SHOP).unwrap_err().message.contains("nothing_here"));
    assert_eq!(copies(&mut h), "0");
}
