//! An upload's target: its rows checked against their columns, then sent into the table made
//! for them by one of three ways in, the second read of the copy feeding each: `INSERT`s, cut
//! to the server's packet limit; PostgreSQL's `COPY`; or SQL Server's bulk load into a staging
//! table. A row the server refuses is named, with its key values; the INSERT and the bulk load
//! find it by halving their rows ([`bisect`]). Then the table's key, and on PostgreSQL its
//! statistics.

use std::future::Future;
use std::pin::Pin;

use kvero_core::driver::{DbError, Stage};
use kvero_core::upload::{self as up, Dialect, Fill, RowText, Rows, UploadColumn, table};
use tokio::sync::mpsc;

use super::source::{Batch, Read, SourceLink, refused_keys, source_gone};
use super::sql::{Collect, ask, ended, plain, quiet, settle, text_of};
use super::{AHEAD, Progress, Stop, refusal, row_error, thousands};
use crate::driver::{CopyData, CopyIn, LoadData, LoadIn};
use crate::runtime::job::{Halt, Ticket};
use crate::runtime::protocol::{UploadSpec, UploadStage};
use crate::session::DriverSession;

/// The first read: every value checked against its column, nothing sent. A value its column
/// cannot hold refuses the upload with its row.
pub(super) async fn check_rows(link: &SourceLink, rows: &Rows, ticket: &Ticket, progress: &mut Progress) -> Result<u64, Stop> {
    let mut batches = link.read(Read { rows: rows.clone(), from: 1, limit: None, text: false });
    let mut checked = 0;
    loop {
        // A cancel stops the read: the receiver dropped, the source stops sending.
        ticket.check()?;
        match batches.recv().await {
            Some(Batch::Rows { n, .. }) => {
                checked += n;
                progress.tell(UploadStage::Checking(checked));
            }
            Some(Batch::Refused { row, refused }) => {
                let why = format!("{refused}. Change the column's type, or the query, and upload again.");
                return Err(Stop::Refused(row_error(row, "", &why)));
            }
            Some(Batch::End(r)) => return r.map(|()| checked).map_err(Stop::refusing),
            None => return Err(Halt::Failed(source_gone()).into()),
        }
    }
}

/// The rows into the table made, then its key and, on PostgreSQL, its statistics: the rows
/// sent and whether the key is there.
pub(super) async fn fill(
    s: &mut DriverSession,
    ticket: &Ticket,
    link: &SourceLink,
    rows: &Rows,
    spec: &UploadSpec,
    packet: Option<u64>,
    progress: &mut Progress,
) -> Result<(u64, bool), Halt> {
    let engine = s.engine();
    progress.stage(UploadStage::Sending(0));
    let mut batches = link.read(Read { rows: rows.clone(), from: 1, limit: None, text: true });
    let sent = match rows.fill() {
        Fill::Copy => copy_rows(s, link, rows, &spec.name, &spec.columns, &mut batches, progress).await?,
        Fill::Load => load_rows(s, link, rows, &spec.name, &spec.columns, &mut batches, progress).await?,
        Fill::Insert => {
            // A batch stays below MySQL's packet limit, with room for what is around its rows.
            let cap = packet.map_or(up::BATCH_BYTES, |p| (p as usize).saturating_sub(4096).clamp(4096, up::BATCH_BYTES));
            let head = table::insert_head(engine, &spec.name, &spec.columns);
            insert_rows(s, rows.dialect(), &head, cap, &mut batches, progress).await?
        }
    };
    drop(batches);
    ticket.check()?;
    let key = match table::key_sql(engine, &spec.name, &spec.columns) {
        Some(sql) if up::key_fits(engine, &spec.columns) => {
            progress.stage(UploadStage::Key);
            if let Err(e) = quiet(s, &sql).await {
                ticket.check()?;
                return Err(duplicates(s, &spec.name, &spec.columns).await.unwrap_or(e).into());
            }
            true
        }
        _ => false,
    };
    if let Some(sql) = table::analyze_sql(engine, &spec.name) {
        // Without it the user's join is planned blind; with a failure it still runs.
        let _ = quiet(s, &sql).await;
    }
    ticket.check()?;
    Ok((sent, key))
}

/// How an `INSERT` of the upload's ended.
enum Fail {
    Cancelled,
    /// MySQL changed a value to fit its column and only warned: the rows are in, changed.
    Warnings(Vec<String>),
    Error(DbError),
}

/// Runs one `INSERT` of `dialect` and settles its transaction.
async fn try_insert(s: &mut DriverSession, dialect: &Dialect, sql: &str) -> Result<(), Fail> {
    let mut c = Collect::default();
    let summary = s.run(sql, &mut c).await;
    let r = match (summary.error, summary.cancelled) {
        (Some(e), _) => Err(Fail::Error(plain(e))),
        (None, true) => Err(Fail::Cancelled),
        // A server that changes a value it cannot take and goes on says so only in warnings.
        (None, false) if dialect.warnings_fail() => {
            let warned = c.warnings();
            if warned.is_empty() { Ok(()) } else { Err(Fail::Warnings(warned.into_iter().map(str::to_string).collect())) }
        }
        (None, false) => Ok(()),
    };
    settle(s).await.map_err(Fail::Error)?;
    r
}

/// Why [`halves`] stopped.
enum Cut {
    /// The server refused row `row` alone, with this error.
    Row(u64, DbError),
    Halt(Halt),
}

/// Puts rows `first..=last` in as one statement, which `statement` writes for a range of them;
/// when the server refuses it, halves the rows and tries each half, until the row it refuses is
/// found (PLAN-UPLOAD section 6), which is named with the key values `keys` finds for it. The
/// halves that go in stay; a refused row ends the upload, which drops the table. Values the
/// server only warned of changing ([`Dialect::warnings_fail`]) end it too, with the rows they
/// are in.
async fn bisect(
    s: &mut DriverSession,
    dialect: &Dialect,
    first: u64,
    last: u64,
    statement: &dyn Fn(u64, u64) -> String,
    keys: impl AsyncFnOnce(u64) -> String,
) -> Result<(), Halt> {
    match halves(s, dialect, first, last, statement).await {
        Ok(()) => Ok(()),
        Err(Cut::Row(row, e)) => Err(Halt::Failed(row_error(row, &keys(row).await, &e.message))),
        Err(Cut::Halt(h)) => Err(h),
    }
}

/// How a failed statement for rows `first..=last` stops [`halves`]: `None` means cut the range in
/// two and try each half. A non-query failure or a lost session stops at once, also for one row,
/// keeping its own error and stage.
fn stop_on_error(e: DbError, alive: bool, first: u64, last: u64) -> Option<Cut> {
    if e.stage != Stage::Query || !alive {
        Some(Cut::Halt(Halt::Failed(e)))
    } else if first == last {
        Some(Cut::Row(first, e))
    } else {
        None
    }
}

fn halves<'a>(
    s: &'a mut DriverSession,
    dialect: &'a Dialect,
    first: u64,
    last: u64,
    statement: &'a dyn Fn(u64, u64) -> String,
) -> Pin<Box<dyn Future<Output = Result<(), Cut>> + 'a>> {
    Box::pin(async move {
        let e = match try_insert(s, dialect, &statement(first, last)).await {
            Ok(()) => return Ok(()),
            Err(Fail::Cancelled) => return Err(Cut::Halt(Halt::Cancelled)),
            Err(Fail::Warnings(w)) => {
                let why = format!(
                    "The server changed values to fit their columns and only warned (sql_mode is not strict), in the rows from {} on: {}",
                    thousands(first),
                    w.join("; ")
                );
                return Err(Cut::Halt(Halt::Failed(refusal(why))));
            }
            Err(Fail::Error(e)) => e,
        };
        if let Some(cut) = stop_on_error(e, s.is_alive(), first, last) {
            return Err(cut);
        }
        let mid = first + (last - first) / 2;
        halves(s, dialect, first, mid, statement).await?;
        halves(s, dialect, mid + 1, last, statement).await
    })
}

/// The `INSERT` of `rows`, after its `head`.
fn insert_sql(head: &str, rows: &[RowText]) -> String {
    let mut sql = String::with_capacity(head.len() + rows.iter().map(|r| r.text.len() + 1).sum::<usize>());
    sql.push_str(head);
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            sql.push(',');
        }
        sql.push_str(&r.text);
    }
    sql
}

/// `rows`, the rows from row `first` on, in as few `INSERT`s as the server takes them.
async fn insert(s: &mut DriverSession, dialect: &Dialect, head: &str, rows: &[RowText], first: u64) -> Result<(), Halt> {
    let at = |row: u64| (row - first) as usize;
    let statement = |a: u64, b: u64| insert_sql(head, &rows[at(a)..=at(b)]);
    bisect(s, dialect, first, first + rows.len() as u64 - 1, &statement, async |row| rows[at(row)].keys.clone()).await
}

/// The second read into `INSERT` batches of at most [`up::BATCH_ROWS`] rows and `cap` bytes.
async fn insert_rows(
    s: &mut DriverSession,
    dialect: &Dialect,
    head: &str,
    cap: usize,
    batches: &mut mpsc::Receiver<Batch>,
    progress: &mut Progress,
) -> Result<u64, Halt> {
    let mut pending: Vec<RowText> = Vec::new();
    let mut bytes = head.len();
    let mut sent = 0u64;
    loop {
        match batches.recv().await.ok_or_else(source_gone)? {
            Batch::Rows { rows, .. } => {
                for row in rows {
                    if !pending.is_empty() && (pending.len() >= up::BATCH_ROWS || bytes + row.text.len() + 1 > cap) {
                        insert(s, dialect, head, &pending, sent + 1).await?;
                        sent += pending.len() as u64;
                        progress.tell(UploadStage::Sending(sent));
                        pending.clear();
                        bytes = head.len();
                    }
                    bytes += row.text.len() + 1;
                    pending.push(row);
                }
            }
            Batch::Refused { row, refused } => return Err(row_error(row, "", &refused.to_string()).into()),
            Batch::End(r) => {
                r?;
                if !pending.is_empty() {
                    insert(s, dialect, head, &pending, sent + 1).await?;
                    sent += pending.len() as u64;
                }
                return Ok(sent);
            }
        }
    }
}

/// Moves the second read's rows into a driver's own way in (PostgreSQL's `COPY`, SQL Server's
/// bulk load) through `tx`: each batch as `data` makes it of its rows and the number of its
/// first row, then `end` once all came. A source that failed ends it by closing the channel,
/// which aborts what the driver does; a driver that stopped taking rows ends it with the rows
/// sent so far, its own error saying why.
async fn pump<D>(
    batches: &mut mpsc::Receiver<Batch>,
    tx: mpsc::Sender<D>,
    data: impl Fn(Vec<RowText>, u64) -> D,
    end: D,
    progress: &mut Progress,
) -> Result<u64, Halt> {
    let mut sent = 0u64;
    loop {
        match batches.recv().await.ok_or_else(source_gone)? {
            Batch::Rows { n, rows } => {
                if tx.send(data(rows, sent + 1)).await.is_err() {
                    return Ok(sent);
                }
                sent += n;
                progress.tell(UploadStage::Sending(sent));
            }
            Batch::Refused { row, refused } => return Err(row_error(row, "", &refused.to_string()).into()),
            Batch::End(Ok(())) => {
                let _ = tx.send(end).await;
                return Ok(sent);
            }
            Batch::End(Err(h)) => return Err(h),
        }
    }
}

/// The second read through [`pump`] into `work`, which takes the rows from its channel, side
/// by side: what the pump sent, and what the work did. The read is closed after: the source may
/// still be sending into a read the work gave up, and stops, so that it can serve the read of a
/// refused row's keys.
async fn stream<D, R>(
    batches: &mut mpsc::Receiver<Batch>,
    data: impl Fn(Vec<RowText>, u64) -> D,
    end: D,
    progress: &mut Progress,
    work: impl AsyncFnOnce(mpsc::Receiver<D>) -> R,
) -> (Result<u64, Halt>, R) {
    let (tx, rx) = mpsc::channel(AHEAD);
    let (pumped, done) = tokio::join!(pump(batches, tx, data, end, progress), work(rx));
    batches.close();
    (pumped, done)
}

/// The second read into PostgreSQL's `COPY`. A value the server refuses ends it, and the error
/// names the row (the line `COPY` names), with its key values read from the copy again.
async fn copy_rows(
    s: &mut DriverSession,
    link: &SourceLink,
    rows: &Rows,
    name: &str,
    columns: &[UploadColumn],
    batches: &mut mpsc::Receiver<Batch>,
    progress: &mut Progress,
) -> Result<u64, Halt> {
    let sql = table::copy_sql(name, columns);
    let lines = |rows: Vec<RowText>, _| {
        let mut data = Vec::with_capacity(rows.iter().map(|r| r.text.len() + 1).sum());
        for r in rows {
            data.extend_from_slice(r.text.as_bytes());
            data.push(b'\n');
        }
        CopyData::Rows(data)
    };
    let (sent, (summary, at)) = stream(batches, lines, CopyData::End, progress, async |mut rx| {
        let mut copy = CopyIn { data: &mut rx, refused_at: None };
        let summary = s.copy_in(&sql, &mut copy, &mut Collect::default()).await;
        (summary, copy.refused_at)
    })
    .await;
    let sent = sent?;
    match (ended(summary), at) {
        (Err(Halt::Failed(e)), Some((line, column))) => {
            let keys = refused_keys(link, rows, line).await;
            let what = match column {
                Some(c) => format!("{c}: {}", e.message),
                None => e.message.clone(),
            };
            Err(Halt::Failed(DbError { message: row_error(line, &keys, &what).message, ..e }))
        }
        (r, _) => r.map(|()| sent),
    }
}

/// The second read into SQL Server's bulk load (PLAN-UPLOAD U5): every row into the staging
/// table ([`table::LOAD_TABLE`]), as text or bytes, then all of them into the upload's table with
/// one `INSERT … SELECT`, where the server converts each value as it converts an `INSERT`'s
/// literal. A value it refuses is found by halving the rows ([`bisect`]). The staging table is
/// dropped whatever happens.
async fn load_rows(
    s: &mut DriverSession,
    link: &SourceLink,
    rows: &Rows,
    name: &str,
    columns: &[UploadColumn],
    batches: &mut mpsc::Receiver<Batch>,
    progress: &mut Progress,
) -> Result<u64, Halt> {
    quiet(s, &table::load_create_sql(columns)).await?;
    let r = load_staged(s, link, rows, name, columns, batches, progress).await;
    if s.is_alive() {
        let _ = quiet(s, &table::load_drop_sql()).await;
    }
    r
}

async fn load_staged(
    s: &mut DriverSession,
    link: &SourceLink,
    rows: &Rows,
    name: &str,
    columns: &[UploadColumn],
    batches: &mut mpsc::Receiver<Batch>,
    progress: &mut Progress,
) -> Result<u64, Halt> {
    let values = |rows: Vec<RowText>, first| LoadData::Rows { first, rows: rows.into_iter().map(|r| r.values).collect() };
    let staging = &mut *s;
    let (sent, summary) = stream(batches, values, LoadData::End, progress, async |mut rx| {
        let mut load = LoadIn { data: &mut rx };
        staging.load_in(table::LOAD_TABLE, &mut load, &mut Collect::default()).await
    })
    .await;
    let sent = sent?;
    ended(summary)?;
    // Under `IMPLICIT_TRANSACTIONS` the load opened a transaction: committed now, the staged rows
    // stay when a value the server refuses below rolls back the transaction of its statement.
    settle(s).await?;
    if sent > 0 {
        // The first statement moves all of them, and writes no range.
        let statement = |a: u64, b: u64| table::load_insert_sql(name, columns, ((a, b) != (1, sent)).then_some((a, b)));
        bisect(s, rows.dialect(), 1, sent, &statement, async |row| refused_keys(link, rows, row).await).await?;
    }
    Ok(sent)
}

/// When the key could not be added: the keys the rows hold more than once, as the server finds
/// them under its own rules, or `None` when it finds none (the key failed for another reason).
async fn duplicates(s: &mut DriverSession, name: &str, columns: &[UploadColumn]) -> Option<DbError> {
    let sql = table::duplicates_sql(s.engine(), name, columns)?;
    let c = ask(s, &sql).await.ok()?;
    let _ = settle(s).await;
    let keys: Vec<&str> = columns.iter().filter(|c| c.key).map(|c| c.name.as_str()).collect();
    let found: Vec<String> = c
        .rows()
        .map(|(chunk, r)| {
            let values: Vec<String> =
                keys.iter().enumerate().map(|(i, k)| format!("{k} = {}", text_of(chunk, r, i).unwrap_or_else(|| "NULL".into()))).collect();
            let n = text_of(chunk, r, keys.len()).unwrap_or_default();
            format!("{} ({n} rows)", values.join(", "))
        })
        .collect();
    if found.is_empty() {
        return None;
    }
    let more = if found.len() >= table::DUPLICATES_SHOWN { ", and maybe more" } else { "" };
    Some(refusal(format!(
        "The key ({}) is not unique on the server: {}{more}. Two rows for one target row would update it with either one, so the table was dropped.",
        keys.join(", "),
        found.join("; ")
    )))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc as std_mpsc};

    use rusqlite::Connection;

    use super::*;
    use crate::runtime::EventTx;
    use crate::runtime::job::Throttle;
    use crate::sqlite::{OpenMode, SqliteSession};

    fn progress() -> Progress {
        let (events, _) = std_mpsc::channel();
        Progress { ev: EventTx { tx: events, wake: Arc::new(|| {}) }, upload: 1, throttle: Throttle::progress() }
    }

    fn rows(texts: &[&str]) -> Vec<RowText> {
        texts.iter().map(|t| RowText { text: t.to_string(), ..RowText::default() }).collect()
    }

    /// The pump hands each batch on as the driver's data, numbered from its first row, and the
    /// end marker once all came; what the source refuses, or a source that went, ends it.
    #[tokio::test(flavor = "current_thread")]
    async fn the_pump_numbers_its_batches_and_ends_as_the_source_does() {
        let (to, mut batches) = mpsc::channel(8);
        to.send(Batch::Rows { n: 2, rows: rows(&["a", "b"]) }).await.unwrap();
        to.send(Batch::Rows { n: 1, rows: rows(&["c"]) }).await.unwrap();
        to.send(Batch::End(Ok(()))).await.unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let data = |rows: Vec<RowText>, first: u64| Some((first, rows.into_iter().map(|r| r.text).collect::<Vec<_>>()));
        let sent = pump(&mut batches, tx, data, None, &mut progress()).await;
        assert!(matches!(sent, Ok(3)));
        assert_eq!(rx.recv().await, Some(Some((1, vec!["a".to_string(), "b".to_string()]))));
        assert_eq!(rx.recv().await, Some(Some((3, vec!["c".to_string()]))));
        assert_eq!(rx.recv().await, Some(None), "the end marker");

        let (to, mut batches) = mpsc::channel(8);
        to.send(Batch::Rows { n: 1, rows: rows(&["a"]) }).await.unwrap();
        drop(to);
        let (tx, _rx) = mpsc::channel(8);
        let gone = pump(&mut batches, tx, |_, first| first, 0, &mut progress()).await;
        assert!(matches!(gone, Err(Halt::Failed(e)) if e.message == source_gone().message));

        let (to, mut batches) = mpsc::channel(8);
        to.send(Batch::End(Err(Halt::Cancelled))).await.unwrap();
        let (tx, _rx) = mpsc::channel(8);
        assert!(matches!(pump(&mut batches, tx, |_, first| first, 0, &mut progress()).await, Err(Halt::Cancelled)));

        // The driver stopped taking rows: its own error says why.
        let (to, mut batches) = mpsc::channel(8);
        to.send(Batch::Rows { n: 1, rows: rows(&["a"]) }).await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        drop(rx);
        assert!(matches!(pump(&mut batches, tx, |_, first| first, 0, &mut progress()).await, Ok(0)));
    }

    /// Rows 1 to 8 into a table that refuses values of 5 and more: the halves before the
    /// refused row go in, and the refused row is named with the keys found for it.
    #[tokio::test(flavor = "current_thread")]
    async fn bisect_finds_the_refused_row_and_keeps_what_went_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (x INTEGER CHECK (x < 5))").unwrap();
        let mut s = crate::session::DriverSession::Sqlite(SqliteSession::open(path.clone(), OpenMode::Existing).await.unwrap());
        let statement = |a: u64, b: u64| format!("INSERT INTO t VALUES {}", (a..=b).map(|x| format!("({x})")).collect::<Vec<_>>().join(","));
        let dialect = Dialect::of(kvero_core::sql::Dialect::Sqlite);
        let r = bisect(&mut s, &dialect, 1, 8, &statement, async |row| format!("x = {row}")).await;
        let Err(Halt::Failed(e)) = r else { panic!("{r:?}") };
        assert!(e.message.starts_with("Row 5 (x = 5): "), "{}", e.message);
        let kept: Vec<i64> =
            Connection::open(&path).unwrap().prepare("SELECT x FROM t ORDER BY x").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(kept, [1, 2, 3, 4]);
    }

    #[test]
    fn an_insert_writes_its_rows_after_its_head() {
        assert_eq!(insert_sql("INSERT INTO t VALUES ", &rows(&["(1)", "(2)"])), "INSERT INTO t VALUES (1),(2)");
    }

    /// A single-row query failure names the row with its keys in one attempt; a lost session or
    /// non-query failure stops at once without splitting or looking up keys.
    #[tokio::test(flavor = "current_thread")]
    async fn bisect_handles_single_row_and_non_query_failures_without_splitting() {
        use std::cell::Cell;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("single.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (x INTEGER CHECK (x < 5))").unwrap();
        let mut s = crate::session::DriverSession::Sqlite(SqliteSession::open(path, OpenMode::Existing).await.unwrap());
        let dialect = Dialect::of(kvero_core::sql::Dialect::Sqlite);

        let calls = Cell::new(0usize);
        let statement = |a: u64, b: u64| {
            calls.set(calls.get() + 1);
            format!("INSERT INTO t VALUES {}", (a..=b).map(|x| format!("({x})")).collect::<Vec<_>>().join(","))
        };
        let r = bisect(&mut s, &dialect, 5, 5, &statement, async |row| format!("x = {row}")).await;
        let Err(Halt::Failed(e)) = r else { panic!("{r:?}") };
        assert_eq!(calls.get(), 1);
        assert_eq!(e.stage, Stage::Query);
        assert!(e.message.starts_with("Row 5 (x = 5): "), "{}", e.message);

        // Once the session is lost, neither a multi-row range nor a single row splits or looks up keys.
        s.give_up();
        for (first, last) in [(1, 8), (5, 5)] {
            calls.set(0);
            let keys_called = Cell::new(false);
            let r = bisect(&mut s, &dialect, first, last, &statement, async |_| {
                keys_called.set(true);
                String::new()
            })
            .await;
            let Err(Halt::Failed(e)) = r else { panic!("{r:?}") };
            assert_eq!(calls.get(), 1, "range {first}..={last} must not split");
            assert!(!keys_called.get(), "range {first}..={last} must not look up keys");
            assert!(!e.message.starts_with("Row "), "{}", e.message);
        }
    }

    /// A non-query error (such as a disconnect) keeps its stage on both a single row and a range,
    /// without cutting or turning into a row error.
    #[test]
    fn non_query_error_preserves_stage_even_for_one_row() {
        let disconnected = DbError::new(Stage::Disconnected, "connection closed");
        assert!(matches!(stop_on_error(disconnected.clone(), true, 5, 5), Some(Cut::Halt(Halt::Failed(e))) if e.stage == Stage::Disconnected));
        assert!(matches!(stop_on_error(disconnected, true, 1, 8), Some(Cut::Halt(Halt::Failed(e))) if e.stage == Stage::Disconnected));

        let query = DbError::new(Stage::Query, "check failed");
        assert!(matches!(stop_on_error(query.clone(), true, 5, 5), Some(Cut::Row(5, e)) if e.stage == Stage::Query));
        assert!(stop_on_error(query.clone(), true, 1, 8).is_none());
        assert!(matches!(stop_on_error(query, false, 5, 5), Some(Cut::Halt(Halt::Failed(e))) if e.stage == Stage::Query));
    }
}
