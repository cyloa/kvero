//! Local: a scratch SQLite database for joining results from different servers (PLAN section 9).
//!
//! A query result is pinned under a name by re-running its SQL on the source connection into a
//! [`PinSink`], which streams the rows into a table through the same [`Sink`] interface the grid
//! uses, without going through the grid store. The rows are written by one writer thread with its
//! own connection; Local query tabs read through ordinary SQLite sessions on the same file. The
//! file is in write-ahead-log mode, so a Local tab that reads, or holds a paused result, does not
//! keep the writer out (and sees the tables as they were when its statement started).
//!
//! The file holds customer data: it is private to the user (0600 in a 0700 folder under the
//! runtime directory; SQLite gives its `-wal` and `-shm` files the same mode), has a page cache
//! capped at 8 MB, so large pins cost disk rather than memory, and it is deleted when the engine
//! stops. One left by a crash is deleted on the next start.
//!
//! Numbers stay numbers where SQLite holds them exactly. Before the first value of a number
//! column that it cannot hold (a decimal of more than 15 significant digits, an unsigned key
//! beyond `i64::MAX`, NaN) is written, the column is rewritten into a [`LOCAL_EXACT_TYPE`] column
//! of exact text that compares and sorts as numbers, and the pin names it
//! ([`PinInfo::exact_columns`]) so the user is told.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use kvero_core::collate::{Collate, Order};
use kvero_core::config::Connection;
use kvero_core::driver::{Column, ColumnKind, DbError, Engine, Flow, FromSchema, Message, PauseGate, RunRange, Sink, Stage, Summary, pause};
use kvero_core::local::{
    LOCAL_EXACT_FUNCTION, LOCAL_EXACT_TYPE, LocalValue, local_column_type_of, local_exact_text, local_exact_value, local_may_need_exact, local_value,
};
use kvero_core::query_store::watch::{self, Seen};
use kvero_core::result::Chunk;
use kvero_core::upload::{FRAC_DIGITS_FUNCTION, INT_DIGITS_FUNCTION, digits};
use kvero_core::value::Cell;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{OpenFlags, TransactionBehavior};
use tokio::sync::oneshot;

use crate::sqlite::{Options, open_connection};

/// The id of the built-in Local connection, usable wherever a connection id is.
pub const LOCAL_CONNECTION_ID: &str = kvero_core::config::LOCAL_ID;

/// Whether the connection id `id` names Local, which is no profile of the user's: its sessions
/// open the scratch file, and it is never a pin's source or an MCP client's. The engine tells
/// Local from the user's connections here and nowhere else.
pub(crate) fn is_local(id: &str) -> bool {
    id == LOCAL_CONNECTION_ID
}

/// The Local connection as the connection list shows it.
pub fn local_connection() -> Connection {
    let mut c = Connection::new(Engine::Sqlite);
    c.id = LOCAL_CONNECTION_ID.to_string();
    c.name = "Local".to_string();
    c
}

/// How the writer and every Local session open the scratch file with the SQLite driver.
///
/// - Created if missing.
/// - A write-ahead log, so that a Local tab reading (or paused in) a result does not lock the
///   pins out, and the pins do not lock out the readers. Without it, a reader holds a lock on the
///   whole file until its statement ends. The log is cut back to 16 MB once its pages are in the
///   file; it grows beyond that only while a reader holds an older state of the file.
/// - Nothing is synced: the file goes with the process.
/// - The page cache is capped at 8 MB (PLAN section 9), so large pins cost disk, not memory.
/// - The collations of its columns are registered ([`register`]).
/// - In a Local tab's statements (the writer runs only SQL of its own), number literals that
///   SQLite would round are written as strings before SQLite reads them
///   (`kvero_core::sql::quote_inexact_numbers`, PLAN section 9), so that they compare exactly
///   with exact decimal columns; errors still point at the statement as written.
/// - A statement that compares two columns of different text rules says which rule it compares
///   them by ([`mixed::notices`]).
/// - The sidebar leaves out the pins' and the uploads' staging tables, whose names only Local
///   gives a table: a user's file shows every table it has.
pub(crate) const OPTIONS: Options = Options {
    flags: OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_CREATE),
    pragmas: "PRAGMA busy_timeout = 10000; PRAGMA journal_mode = WAL; PRAGMA journal_size_limit = 16777216; \
              PRAGMA synchronous = OFF; PRAGMA cache_size = -8192;",
    setup: register,
    rewrite: kvero_core::sql::quote_inexact_numbers,
    notices: mixed::notices,
    hidden: &[TMP_PREFIX, kvero_core::upload::COPY_PREFIX],
};

mod mixed;

/// Gives a connection to Local what its tables need: the collations its columns compare by
/// (exact decimals, dates and times, intervals, text by its server's rules). Without them, every
/// statement that compares or sorts such a column fails.
pub(crate) fn register(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    for c in Collate::all() {
        conn.create_collation(c.name().as_str(), move |a, b| c.compare(a, b))?;
    }
    conn.collation_needed(register_order)?;
    // The digits an upload measures of a column ([`kvero_core::upload::measure`]): before and
    // after the point, of every number as written out in full; NULL for what is no number.
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function(INT_DIGITS_FUNCTION, 1, flags, |ctx| Ok(cell_digits(ctx.get_raw(0)).map(|(i, _)| i64::from(i))))?;
    conn.create_scalar_function(FRAC_DIGITS_FUNCTION, 1, flags, |ctx| Ok(cell_digits(ctx.get_raw(0)).map(|(_, f)| i64::from(f))))?;
    Ok(())
}

/// [`kvero_core::upload::digits`] of a value as SQLite holds it.
fn cell_digits(v: ValueRef<'_>) -> Option<(u32, u32)> {
    match v {
        ValueRef::Integer(i) => digits(Cell::Int(i)),
        ValueRef::Real(f) => digits(Cell::Float(f)),
        ValueRef::Text(t) => digits(Cell::Text(std::str::from_utf8(t).ok()?)),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

/// Registers the collation of an enum, set, address or array column when SQLite first meets
/// it: its name holds what it compares by ([`Order::from_name`]), so any connection to Local can
/// compare a pinned table's columns without knowing its pins. The names that stand for a
/// statement's own collations while the notices read its program ([`mixed::is_mark`]) compare
/// as binary. A name that is none of these stays unknown, and SQLite says so.
fn register_order(conn: &rusqlite::Connection, name: &str) -> rusqlite::Result<()> {
    match Order::from_name(name) {
        Some(order) => conn.create_collation(name, move |a, b| order.compare(a, b)),
        None if mixed::is_mark(name) => conn.create_collation(name, |a, b| a.cmp(b)),
        None => Ok(()),
    }
}

/// [`LOCAL_EXACT_FUNCTION`], the SQL function the writer rewrites a column into exact text with:
/// a value as [`local_exact_value`] stores it.
fn exact_value(v: ValueRef<'_>) -> Value {
    let v = match v {
        ValueRef::Null => LocalValue::Null,
        ValueRef::Integer(i) => LocalValue::Integer(i),
        ValueRef::Real(f) => LocalValue::Real(f),
        ValueRef::Text(t) => return Value::Text(local_exact_text(&String::from_utf8_lossy(t)).into_owned()),
        ValueRef::Blob(b) => LocalValue::Blob(b),
    };
    match local_exact_value(v) {
        LocalValue::Null => Value::Null,
        LocalValue::Text(t) => Value::Text(t.into_owned()),
        LocalValue::Blob(b) => Value::Blob(b.to_vec()),
        LocalValue::Integer(i) => Value::Integer(i),
        LocalValue::Real(f) => Value::Real(f),
    }
}

const TMP_PREFIX: &str = "_kvero_pin_tmp_";

/// Numbers the pins' staging tables, so each has its own: SQLite's names ignore the case of
/// ASCII letters, and two pins whose names differ only in it would otherwise write into one.
static PIN_SEQ: AtomicU64 = AtomicU64::new(0);

/// What a watch looked at ([`crate::Command::Watch`]), whose table stands among the pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watched {
    pub database: String,
    /// The one query it looked for; `None` for all that ran in the database.
    pub query: Option<i64>,
}

/// What a watch saw at one look, and what it learned since of the statements it saw before, for
/// its tables ([`Local::keep_watched`]).
#[derive(Debug, Default)]
pub(crate) struct Look {
    /// When it looked, in UTC as SQLite writes a time, and the seconds the look stands for.
    pub time_utc: String,
    pub seconds: f64,
    /// Each request, with the number of its statement and its query where that is known.
    pub seen: Vec<(Seen, i64, Option<i64>)>,
    /// The statements seen for the first time, by their number.
    pub statements: Vec<(i64, String)>,
    /// Which query a statement of an earlier look is.
    pub queries: Vec<(i64, i64)>,
}

/// The index of a watch's samples `table` by their statement.
fn watch_index(table: &str) -> String {
    format!("{table}_statement")
}

/// A pinned result: where it came from, so it can be refreshed, and what it holds. A watch's
/// table is one too, of a kind of its own ([`PinInfo::watch`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinInfo {
    /// The table name in Local.
    pub name: String,
    /// The source connection's id and name.
    pub connection: String,
    pub connection_name: String,
    pub sql: String,
    pub rows: u64,
    pub pinned_at: SystemTime,
    pub trim_trailing_spaces: bool,
    /// The number columns that hold exact text ([`LOCAL_EXACT_TYPE`]) because SQLite's numbers
    /// could not hold all of their values, as the table names them. The user is told.
    pub exact_columns: Vec<String>,
    /// The time range the pin was sent with (Azure Monitor Logs): the result's when it was
    /// pinned, a new one made from the range as chosen when it was refreshed.
    pub range: Option<RunRange>,
    /// The table's columns with their types on the source server, in their order: an upload
    /// of the pin to a server of the source's engine offers those types (PLAN-UPLOAD section 4).
    pub columns: Vec<PinColumn>,
    /// The table holds what a watch saw: it has no SQL to run again, so no refresh, and a second
    /// table beside it has the statements ([`kvero_core::query_store::watch::texts_table`]).
    pub watch: Option<Watched>,
}

/// A column of a pinned table: its name in Local and its type as the source server named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinColumn {
    pub name: String,
    pub type_name: String,
}

/// A pin put in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub rows: u64,
    /// See [`PinInfo::exact_columns`].
    pub exact_columns: Vec<String>,
    /// See [`PinInfo::columns`].
    pub columns: Vec<PinColumn>,
}

/// What the schema says of a pin's columns where the result does not, one per column, as it
/// comes from the connection's schema session ([`PinSink::ask_schema`]).
pub type SchemaComing = std_mpsc::Receiver<Vec<FromSchema>>;

/// What asks the schema about a pin's columns once they are known ([`PinSink::ask_schema`]).
type AskSchema = Box<dyn FnOnce(&[Column]) -> Option<SchemaComing>>;

/// How long the writer waits for the schema's answer before it makes the table without it:
/// the schema session answers from the catalog, within its statement timeout.
const SCHEMA_WAIT: Duration = Duration::from_secs(30);

enum WriteOp {
    /// Makes a pin's staging table for `columns`, once what the schema says of them came
    /// (`schema`), or did not in time.
    Begin {
        table: String,
        columns: Vec<Column>,
        trim: bool,
        schema: Option<SchemaComing>,
    },
    Rows {
        table: String,
        chunk: Chunk,
        gate: PauseGate,
    },
    /// Puts the table in place, its columns first compared by the orders in `late` that the
    /// schema had not given at the start ([`PinSink::late_schema`]).
    Finish {
        table: String,
        name: String,
        cancelled: bool,
        late: Option<Vec<FromSchema>>,
        reply: oneshot::Sender<Result<Pinned, DbError>>,
    },
    Drop {
        names: Vec<String>,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    /// Makes the tables of a watch of `database` under the first name that is free, and says it.
    Watch {
        database: String,
        taken: Vec<String>,
        reply: oneshot::Sender<Result<String, DbError>>,
    },
    /// Adds what a watch saw to its tables.
    Looks {
        table: String,
        looks: Vec<Look>,
        wait: Duration,
        reply: oneshot::Sender<Result<Vec<Look>, DbError>>,
    },
}

/// The scratch database: its file and the thread that writes pins into it.
pub struct Local {
    path: PathBuf,
    /// Tells another instance that the file is in use until it is removed
    /// ([`kvero_platform::paths::owned_file`]).
    _held: kvero_platform::paths::Held,
    writer: Option<std_mpsc::Sender<WriteOp>>,
    thread: Option<JoinHandle<()>>,
}

fn io_error(what: &str, path: &Path, e: std::io::Error) -> DbError {
    DbError::new(Stage::File, format!("{what} {}: {e}", path.display()))
}

impl Local {
    /// Creates a new, empty scratch database in `dir` (made private if needed), named
    /// `local-<process>-<n>.sqlite`, and removes those, with their logs, that crashed instances
    /// left there.
    pub fn create(dir: &Path) -> Result<Local, DbError> {
        kvero_platform::paths::create_private_dir(dir).map_err(|e| io_error("cannot create", dir, e))?;
        let (path, file) =
            kvero_platform::paths::owned_file(dir, "local-", ".sqlite", true).map_err(|e| io_error("cannot create the scratch database in", dir, e))?;
        let held = kvero_platform::paths::Held::new(file);
        // A log that an earlier process with this one's id left under this name would be
        // replayed into the new file.
        remove_logs(&path);
        let conn = open_connection(&path, &OPTIONS)?;
        conn.execute_batch("PRAGMA legacy_alter_table = ON;")
            .and_then(|()| {
                conn.create_scalar_function(LOCAL_EXACT_FUNCTION, 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
                    Ok(exact_value(ctx.get_raw(0)))
                })
            })
            .map_err(|e| DbError::new(Stage::File, e.to_string()))?;
        let (tx, rx) = std_mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("kvero-local".into())
            .spawn(move || Writer { conn, current: HashMap::new() }.serve(rx))
            .map_err(|e| DbError::new(Stage::Driver, format!("cannot start the Local writer: {e}")))?;
        Ok(Local { path, _held: held, writer: Some(tx), thread: Some(thread) })
    }

    /// The scratch file, for Local sessions.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn send(&self, op: WriteOp) -> bool {
        self.writer.as_ref().is_some_and(|w| w.send(op).is_ok())
    }

    /// A sink that pins the first result set it receives as table `name`, replacing a table of
    /// that name once all rows are in. `trim_trailing_spaces` cuts the padding of `char` keys.
    pub fn pin_sink(&self, name: &str, trim_trailing_spaces: bool) -> Result<PinSink, DbError> {
        let n = name.trim();
        if n.is_empty() {
            return Err(DbError::new(Stage::Query, "a pinned result needs a table name"));
        }
        let lower = n.to_ascii_lowercase();
        if lower.starts_with("sqlite_") || lower.starts_with(TMP_PREFIX) {
            return Err(DbError::new(Stage::Query, format!("\"{n}\" is a reserved table name")));
        }
        Ok(PinSink {
            tx: self.writer.clone().ok_or_else(writer_gone)?,
            name: n.to_string(),
            table: format!("{TMP_PREFIX}{}_{n}", PIN_SEQ.fetch_add(1, Ordering::Relaxed)),
            trim: trim_trailing_spaces,
            set: PinnedSet::NotYet,
            sent: 0,
            progress: None,
            ask_schema: None,
            late: None,
        })
    }

    /// Drops the tables of a pin or a watch.
    pub async fn drop_tables(&self, names: Vec<String>) -> Result<(), DbError> {
        self.written(|reply| WriteOp::Drop { names, reply }).await
    }

    /// Makes the two tables of a watch of `database`: the samples' is named as the result says,
    /// the first of its names that is no table yet and not among `taken`, the pins' under way.
    pub(crate) async fn begin_watch(&self, database: &str, taken: Vec<String>) -> Result<String, DbError> {
        self.written(|reply| WriteOp::Watch { database: database.to_string(), taken, reply }).await
    }

    /// Adds what a watch saw at `looks` to its tables, all of them or none. Returns those that are
    /// still to be added: all of them where something else writes into Local and does not end
    /// within `wait`, so that a watch neither stops for it nor loses them.
    pub(crate) async fn keep_watched(&self, table: &str, looks: Vec<Look>, wait: Duration) -> Result<Vec<Look>, DbError> {
        self.written(|reply| WriteOp::Looks { table: table.to_string(), looks, wait, reply }).await
    }

    /// Has the writer do `op` and waits for its answer.
    async fn written<T>(&self, op: impl FnOnce(oneshot::Sender<Result<T, DbError>>) -> WriteOp) -> Result<T, DbError> {
        let (reply, rx) = oneshot::channel();
        if !self.send(op(reply)) {
            return Err(writer_gone());
        }
        rx.await.map_err(|_| writer_gone())?
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        self.writer.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        remove_with_log(&self.path);
    }
}

/// Deletes a scratch file and its write-ahead log files. SQLite removes those with the last
/// connection, but a session still closing would keep them, and an old log must not be replayed
/// into a new file of the same name.
fn remove_with_log(path: &Path) {
    let _ = std::fs::remove_file(path);
    remove_logs(path);
}

/// Deletes the write-ahead log files of the scratch file at `path`.
fn remove_logs(path: &Path) {
    for ext in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
}

fn writer_gone() -> DbError {
    DbError::new(Stage::Driver, "the Local writer has stopped")
}

/// Whether `e` says that another session writes into the file, which ends.
fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
}

fn sql_error(e: rusqlite::Error) -> DbError {
    DbError::new(Stage::Query, format!("Local: {e}"))
}

/// Column names for the pinned table: empty names numbered, duplicates (SQLite compares names
/// without case) suffixed.
fn unique_names(cols: &[Column]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(cols.len());
    for (i, c) in cols.iter().enumerate() {
        let base = if c.name.trim().is_empty() { format!("column{}", i + 1) } else { c.name.clone() };
        let mut n = base.clone();
        let mut k = 2;
        while seen.contains(&n.to_lowercase()) {
            n = format!("{base}_{k}");
            k += 1;
        }
        seen.push(n.to_lowercase());
        out.push(n);
    }
    out
}

struct Current {
    insert: String,
    /// The table's column names and definitions, for [`Current::make_exact`].
    names: Vec<String>,
    defs: Vec<String>,
    /// The result's columns, with what the schema said of them, for [`Current::reorder`].
    columns: Vec<Column>,
    kinds: Vec<ColumnKind>,
    /// Per column: it may need exact text ([`local_may_need_exact`]), and it is exact text.
    may_exact: Vec<bool>,
    exact: Vec<bool>,
    trim: bool,
    rows: u64,
    error: Option<DbError>,
}

struct Writer {
    conn: rusqlite::Connection,
    /// The pins being written, by their temporary table: several can run at once, each from
    /// its own source session, and their chunks arrive interleaved.
    current: HashMap<String, Current>,
}

/// The value `v` holds, to bind as a parameter: SQLite copies text and blobs as they are bound.
fn to_sql<'a>(v: &'a LocalValue<'_>) -> ValueRef<'a> {
    match v {
        LocalValue::Null => ValueRef::Null,
        LocalValue::Integer(i) => ValueRef::Integer(*i),
        LocalValue::Real(f) => ValueRef::Real(*f),
        LocalValue::Text(s) => ValueRef::Text(s.as_bytes()),
        LocalValue::Blob(b) => ValueRef::Blob(b),
    }
}

impl Writer {
    fn serve(mut self, rx: std_mpsc::Receiver<WriteOp>) {
        while let Ok(op) = rx.recv() {
            match op {
                WriteOp::Begin { table, mut columns, trim, schema } => {
                    // The driver waits meanwhile, at the first rows, which queue behind this.
                    if let Some(found) = schema.and_then(|rx| rx.recv_timeout(SCHEMA_WAIT).ok()).filter(|f| f.len() == columns.len()) {
                        for (c, f) in columns.iter_mut().zip(found) {
                            if f.order.is_some() {
                                c.order = f.order;
                            }
                            if let Some(text) = f.text {
                                c.text = text;
                            }
                        }
                    }
                    self.begin(table, &columns, trim)
                }
                WriteOp::Rows { table, chunk, gate } => {
                    let ok = self.insert(&table, &chunk);
                    if ok { gate.resume() } else { gate.stop() }
                }
                WriteOp::Finish { table, name, cancelled, late, reply } => {
                    let _ = reply.send(self.finish(&table, &name, cancelled, late.as_deref()));
                }
                WriteOp::Drop { names, reply } => {
                    let sql: String = names.iter().map(|n| format!("DROP TABLE IF EXISTS {};", Engine::Sqlite.quote_ident(n))).collect();
                    let _ = reply.send(self.conn.execute_batch(&sql).map_err(sql_error));
                }
                WriteOp::Watch { database, taken, reply } => {
                    let _ = reply.send(self.begin_watch(&database, &taken).map_err(sql_error));
                }
                WriteOp::Looks { table, looks, wait, reply } => {
                    let left = match self.keep_watched(&table, &looks, wait) {
                        Ok(()) => Ok(Vec::new()),
                        Err(e) if is_busy(&e) => Ok(looks),
                        Err(e) => Err(sql_error(e)),
                    };
                    let _ = reply.send(left);
                }
            }
        }
    }

    fn begin(&mut self, table: String, columns: &[Column], trim: bool) {
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let names = unique_names(columns);
        let defs: Vec<String> = names.iter().zip(columns).map(|(n, c)| format!("{} {}", q(n), local_column_type_of(c)).trim_end().to_string()).collect();
        let marks = vec!["?"; columns.len()].join(", ");
        let mut cur = Current {
            insert: format!("INSERT INTO {} VALUES ({marks})", q(&table)),
            kinds: columns.iter().map(|c| c.kind).collect(),
            may_exact: columns.iter().map(local_may_need_exact).collect(),
            exact: vec![false; columns.len()],
            trim,
            rows: 0,
            error: None,
            names: Vec::new(),
            defs: Vec::new(),
            columns: columns.to_vec(),
        };
        if columns.is_empty() {
            cur.error = Some(DbError::new(Stage::Query, "the result has no columns to pin"));
        } else {
            let sql = format!("DROP TABLE IF EXISTS {0}; CREATE TABLE {0} ({1});", q(&table), defs.join(", "));
            if let Err(e) = self.conn.execute_batch(&sql) {
                cur.error = Some(sql_error(e));
            }
        }
        cur.names = names;
        cur.defs = defs;
        self.current.insert(table, cur);
    }

    fn insert(&mut self, table: &str, chunk: &Chunk) -> bool {
        let Some(cur) = self.current.get_mut(table) else { return false };
        if cur.error.is_some() {
            return false;
        }
        let r = (|| -> rusqlite::Result<()> {
            self.conn.execute_batch("BEGIN")?;
            let mut st = self.conn.prepare(&cur.insert)?;
            let mut row = Vec::with_capacity(cur.kinds.len());
            for r in 0..chunk.rows() {
                row.extend(cur.kinds.iter().enumerate().map(|(c, kind)| local_value(*kind, chunk.cell(r, c), cur.trim)));
                // A value no number holds turns its column into exact text before it is
                // written, so that a number column never holds text.
                let switch: Vec<usize> = (0..row.len()).filter(|&c| cur.may_exact[c] && !cur.exact[c] && matches!(row[c], LocalValue::Text(_))).collect();
                if !switch.is_empty() {
                    drop(st);
                    self.conn.execute_batch(&cur.make_exact(table, &switch))?;
                    st = self.conn.prepare(&cur.insert)?;
                }
                for (c, v) in row.drain(..).enumerate() {
                    let v = if cur.exact[c] { local_exact_value(v) } else { v };
                    st.raw_bind_parameter(c + 1, to_sql(&v))?;
                }
                st.raw_execute()?;
            }
            drop(st);
            self.conn.execute_batch("COMMIT")
        })();
        match r {
            Ok(()) => {
                cur.rows += chunk.rows() as u64;
                true
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                cur.error = Some(sql_error(e));
                false
            }
        }
    }

    /// [`Local::begin_watch`]. The statements stand in a table of their own, each once: a sample
    /// a second of a long one would fill the file with its text. A failure leaves no transaction
    /// open behind it, which the writer's next one would be part of.
    fn begin_watch(&mut self, database: &str, taken: &[String]) -> rusqlite::Result<String> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut n = 0;
        let table = loop {
            n += 1;
            let name = watch::table_name(database, n);
            let texts = watch::texts_table(&name);
            let there: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name COLLATE NOCASE IN (?1, ?2, ?3))",
                [&name, &texts, &watch_index(&name)],
                |r| r.get(0),
            )?;
            if !there && !taken.iter().any(|t| t.eq_ignore_ascii_case(&name) || t.eq_ignore_ascii_case(&texts)) {
                break name;
            }
        };
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let (samples, texts, index) = (q(&table), q(&watch::texts_table(&table)), q(&watch_index(&table)));
        tx.execute_batch(&format!(
            "CREATE TABLE {samples} (time_utc TEXT, seconds REAL, login TEXT, original_login TEXT, computer TEXT, program TEXT, address TEXT, \
             context TEXT, session INTEGER, query_id INTEGER, statement INTEGER, request_ms INTEGER, wait TEXT, blocked_by TEXT); \
             CREATE INDEX {index} ON {samples} (statement); CREATE TABLE {texts} (statement INTEGER PRIMARY KEY, query_id INTEGER, text TEXT);"
        ))?;
        tx.commit()?;
        Ok(table)
    }

    /// [`Local::keep_watched`]: it waits for another writer as long as `wait`, and the writer's
    /// own wait is as before afterwards.
    fn keep_watched(&mut self, table: &str, looks: &[Look], wait: Duration) -> rusqlite::Result<()> {
        let usual: u32 = self.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
        self.conn.busy_timeout(wait)?;
        let r = self.add_looks(table, looks);
        self.conn.busy_timeout(Duration::from_millis(usual.into()))?;
        r
    }

    fn add_looks(&mut self, table: &str, looks: &[Look]) -> rusqlite::Result<()> {
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let (samples, texts) = (q(table), q(&watch::texts_table(table)));
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for look in looks {
            let mut add = tx.prepare(&format!("INSERT INTO {texts} (statement, text) VALUES (?1, ?2)"))?;
            for (statement, text) in &look.statements {
                add.execute(rusqlite::params![statement, text])?;
            }
            let mut add = tx.prepare(&format!("INSERT INTO {samples} VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"))?;
            for (s, statement, query) in &look.seen {
                add.execute(rusqlite::params![
                    look.time_utc, look.seconds, s.login, s.original_login, s.computer, s.program, s.address, s.context, s.session, query, statement,
                    s.request_ms, s.wait, s.blocked_by
                ])?;
            }
            for (statement, query) in &look.queries {
                tx.execute(&format!("UPDATE {texts} SET query_id = ?2 WHERE statement = ?1"), [statement, query])?;
                tx.execute(&format!("UPDATE {samples} SET query_id = ?2 WHERE statement = ?1 AND query_id IS NULL"), [statement, query])?;
            }
        }
        tx.commit()
    }

    fn finish(&mut self, table: &str, name: &str, cancelled: bool, late: Option<&[FromSchema]>) -> Result<Pinned, DbError> {
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let cur = match self.current.remove(table) {
            None => Err(DbError::new(Stage::Query, "the statement returned no result to pin")),
            Some(c) => match c.error {
                Some(e) => Err(e),
                None if cancelled => Err(DbError::new(Stage::Query, "the pin was cancelled; the old table is kept")),
                None => Ok(c),
            },
        };
        let mut cur = match cur {
            Ok(c) => c,
            Err(e) => {
                let _ = self.conn.execute_batch(&format!("DROP TABLE IF EXISTS {}", q(table)));
                return Err(e);
            }
        };
        let reorder = late.and_then(|late| cur.reorder(table, late)).unwrap_or_default();
        let sql = format!("BEGIN; {reorder} DROP TABLE IF EXISTS {1}; ALTER TABLE {0} RENAME TO {1}; COMMIT;", q(table), q(name));
        if let Err(e) = self.conn.execute_batch(&sql) {
            // The old table stays (a view of that name, which DROP TABLE refuses, for one), and
            // the staging table goes with the rows it holds: nothing else would remove it.
            let _ = self.conn.execute_batch("ROLLBACK");
            let _ = self.conn.execute_batch(&format!("DROP TABLE IF EXISTS {}", q(table)));
            return Err(sql_error(e));
        }
        let exact_columns = cur.names.iter().zip(&cur.exact).filter(|(_, e)| **e).map(|(n, _)| n.clone()).collect();
        let columns = cur.names.iter().zip(&cur.columns).map(|(n, c)| PinColumn { name: n.clone(), type_name: c.type_name.clone() }).collect();
        Ok(Pinned { rows: cur.rows, exact_columns, columns })
    }
}

impl Current {
    /// The SQL that turns the `switch` columns of staging table `table` into exact text, the
    /// rows written so far included, and keeps the table's name. It runs in the writer's
    /// transaction.
    fn make_exact(&mut self, table: &str, switch: &[usize]) -> String {
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let mut values = Vec::with_capacity(self.names.len());
        for (i, name) in self.names.iter().enumerate() {
            if switch.contains(&i) {
                self.exact[i] = true;
                self.defs[i] = format!("{} {LOCAL_EXACT_TYPE}", q(name));
                values.push(format!("{LOCAL_EXACT_FUNCTION}({})", q(name)));
            } else {
                values.push(q(name));
            }
        }
        let exact = q(&format!("{table}_exact"));
        format!(
            "CREATE TABLE {exact} ({0}); INSERT INTO {exact} SELECT {2} FROM {1} ORDER BY rowid; DROP TABLE {1}; \
             ALTER TABLE {exact} RENAME TO {1};",
            self.defs.join(", "),
            q(table),
            values.join(", ")
        )
    }
}

impl Current {
    /// The SQL that gives the columns of staging table `table` that `late` has an order for, and
    /// that had none when the table was made, the collation of that order, the rows written so
    /// far kept; None when there is no such column. It runs in the writer's transaction.
    fn reorder(&mut self, table: &str, late: &[FromSchema]) -> Option<String> {
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let mut changed = false;
        for (i, found) in late.iter().enumerate().take(self.columns.len()) {
            if let Some(order) = &found.order
                && self.columns[i].order.is_none()
                && !self.exact[i]
            {
                self.columns[i].order = Some(order.clone());
                self.defs[i] = format!("{} {}", q(&self.names[i]), local_column_type_of(&self.columns[i])).trim_end().to_string();
                changed = true;
            }
        }
        if !changed {
            return None;
        }
        let names: Vec<String> = self.names.iter().map(|n| q(n)).collect();
        let ordered = q(&format!("{table}_ordered"));
        Some(format!(
            "CREATE TABLE {ordered} ({0}); INSERT INTO {ordered} SELECT {2} FROM {1} ORDER BY rowid; DROP TABLE {1}; \
             ALTER TABLE {ordered} RENAME TO {1};",
            self.defs.join(", "),
            q(table),
            names.join(", ")
        ))
    }
}

/// Streams a result into a Local table. See [`Local::pin_sink`]; call [`PinSink::finish`] after
/// the run to put the table in place.
pub struct PinSink {
    tx: std_mpsc::Sender<WriteOp>,
    name: String,
    table: String,
    trim: bool,
    set: PinnedSet,
    /// Rows handed to the writer so far.
    sent: u64,
    progress: Option<Box<dyn FnMut(u64)>>,
    /// Asks the schema what the result does not say of its columns ([`PinSink::ask_schema`]).
    ask_schema: Option<AskSchema>,
    /// What the schema said of the columns once the rows were in ([`PinSink::late_schema`]).
    late: Option<Vec<FromSchema>>,
}

/// Which result set of the run a [`PinSink`] is at: only the first is pinned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PinnedSet {
    /// None began yet.
    NotYet,
    /// The first, whose rows go into the table.
    First,
    /// A later one, whose rows go nowhere.
    Later,
}

impl Sink for PinSink {
    fn columns(&mut self, cols: &[Column]) {
        if self.set != PinnedSet::NotYet {
            self.set = PinnedSet::Later;
            return;
        }
        self.set = PinnedSet::First;
        let columns = cols.to_vec();
        let schema = self.ask_schema.take().and_then(|ask| ask(&columns));
        let _ = self.tx.send(WriteOp::Begin { table: self.table.clone(), columns, trim: self.trim, schema });
    }

    fn rows(&mut self, chunk: Chunk) -> Flow {
        if self.set != PinnedSet::First {
            return Flow::Continue;
        }
        // The driver waits until the writer has the rows: backpressure from the disk.
        let (gate, resume) = pause();
        let rows = chunk.rows() as u64;
        if self.tx.send(WriteOp::Rows { table: self.table.clone(), chunk, gate }).is_err() {
            return Flow::Stop;
        }
        self.sent += rows;
        if let Some(p) = self.progress.as_mut() {
            p(self.sent);
        }
        Flow::Pause(resume)
    }

    fn message(&mut self, _: Message) {}
}

impl PinSink {
    /// Has `ask` asked, once the result's columns are known, what the schema says of those it
    /// defines more of than the result does ([`Column::schema_source`]); it hands back where
    /// the answer comes, or None when it asked nothing. The table is made once the answer is
    /// there, and its columns are compared by the orders and text rules in it.
    pub fn ask_schema(&mut self, ask: impl FnOnce(&[Column]) -> Option<SchemaComing> + 'static) {
        self.ask_schema = Some(Box::new(ask));
    }

    /// What the schema says of the result's columns that it could not say when they came, one
    /// per column: the orders of types the source session's own transaction made, read from that
    /// session once the rows were in. Columns that had no order get theirs as the table is put in
    /// place.
    pub fn late_schema(&mut self, found: Vec<FromSchema>) {
        self.late = Some(found);
    }

    /// Calls `f` with the rows so far whenever more have gone to the writer.
    pub fn on_progress(&mut self, f: impl FnMut(u64) + 'static) {
        self.progress = Some(Box::new(f));
    }

    /// Puts the table in place, replacing the old one, and says what it holds, for a run that
    /// ended as `summary` says. After an error or a cancel the old table stays, also when the
    /// query ran to its end: a cancel came too late to stop it. So it does when the server sent
    /// only a part of the result ([`Summary::incomplete`]), which is an error here: the old table
    /// may be complete, and a new pin would not say that it is not.
    pub async fn finish(self, summary: Summary) -> Result<Pinned, DbError> {
        let (reply, rx) = oneshot::channel();
        let cancelled = summary.cancelled || summary.error.is_some() || summary.incomplete.is_some();
        let late = self.late;
        self.tx.send(WriteOp::Finish { table: self.table.clone(), name: self.name.clone(), cancelled, late, reply }).map_err(|_| writer_gone())?;
        let r = rx.await.map_err(|_| writer_gone())?;
        match (summary.error, summary.incomplete) {
            (Some(e), _) => Err(e),
            (None, Some(why)) if !summary.cancelled => {
                Err(DbError::new(Stage::Query, format!("The result is incomplete, so it was not pinned and the table stays as it was. {why}")))
            }
            _ => r,
        }
    }
}

#[cfg(test)]
mod tests;
