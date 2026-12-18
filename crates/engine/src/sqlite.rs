//! The SQLite driver: `rusqlite` with the bundled SQLite, one plain thread per session (a SQLite
//! connection stays on its thread), fed by a channel.
//!
//! Rows go to the core thread in chunks; after each chunk the session thread waits for the
//! sink's answer, so a paused result stops stepping the statement. Cancel uses SQLite's
//! interrupt.
//!
//! A user's file opens by an [`OpenMode`]. A database the engine keeps itself (Local) brings
//! [`Options`] of its own: how the file is opened and set up, and what each statement becomes
//! before SQLite prepares it. This driver knows nothing else about it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;

use kvero_core::assist::shape::PlanStep;
use kvero_core::driver::{Column, DbError, Engine, Message, SqlPosition, Stage};
use kvero_core::result::{Chunk, ChunkBuilder};
use kvero_core::sql::{Dialect, Quoted, Script};
use rusqlite::types::{FromSql, FromSqlResult, ValueRef};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use tokio::sync::{mpsc, oneshot};

use crate::cancel::Flag;
use crate::driver::{Driver, Shell, Tally};
use crate::session::{SessionInfo, TxState};

mod schema;
mod statement;

use self::statement::Prepared;

/// How a user's database file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// A user's database: it must exist, so a typo does not create an empty file.
    Existing,
    /// A user's database for MCP runs (PLAN-MCP section 7): opened read-only, and
    /// `query_only` on top, so nothing it runs can write.
    ReadOnly,
}

impl OpenMode {
    fn options(self) -> Options {
        match self {
            OpenMode::Existing => Options::new(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI, "PRAGMA busy_timeout = 5000;"),
            // A URI's `mode=` cannot ask for more than these flags allow.
            OpenMode::ReadOnly => {
                Options::new(OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI, "PRAGMA busy_timeout = 5000; PRAGMA query_only = ON;")
            }
        }
    }
}

/// How a session's connection opens its file, and what each statement becomes before SQLite
/// prepares it. A user's file has the options of its [`OpenMode`]; a database the engine keeps
/// itself brings its own.
#[derive(Clone, Copy)]
pub(crate) struct Options {
    /// The flags SQLite opens the file with, besides `SQLITE_OPEN_NO_MUTEX`, which every
    /// connection has because it stays on one thread.
    pub flags: OpenFlags,
    /// Settings run on the connection once the file is open.
    pub pragmas: &'static str,
    /// What else the connection needs before its first statement, such as the collations its
    /// tables compare by.
    pub setup: fn(&Connection) -> rusqlite::Result<()>,
    /// The text SQLite prepares for a statement, with the way back from an offset in that text
    /// to the statement as written. `None` prepares the statement as written.
    pub rewrite: Rewrite,
    /// What the user is told about a statement that has been prepared, before its rows: the
    /// text SQLite prepared goes in, messages for the run come out. None for a user's file.
    pub notices: Notices,
    /// The starts of the names of the tables the database keeps for itself, which its catalog
    /// leaves out. None for a user's file: every table of it is the user's, whatever its name.
    pub hidden: &'static [&'static str],
}

/// See [`Options::rewrite`].
pub(crate) type Rewrite = fn(&str) -> Option<Quoted>;

/// See [`Options::notices`].
pub(crate) type Notices = fn(&Connection, &str, &AtomicBool) -> Vec<Message>;

impl Options {
    /// A file opened with `flags` and set up by `pragmas` alone, its statements prepared as
    /// written.
    pub const fn new(flags: OpenFlags, pragmas: &'static str) -> Options {
        Options { flags, pragmas, setup: |_| Ok(()), rewrite: |_| None, notices: |_, _, _| Vec::new(), hidden: &[] }
    }
}

enum Req {
    Run {
        sql: String,
        out: mpsc::UnboundedSender<Out>,
        ack: std_mpsc::Receiver<Ack>,
    },
    /// A read of the catalog, which sends its own answer.
    Catalog(Box<dyn FnOnce(&Connection) + Send>),
    Check {
        sql: String,
        reply: oneshot::Sender<Result<Vec<Column>, DbError>>,
    },
}

enum Out {
    Columns(Vec<Column>),
    Chunk(Chunk),
    Message(Message),
    Done { error: Option<DbError>, cancelled: bool, autocommit: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ack {
    Continue,
    Stop,
}

/// An open SQLite session; its connection lives on its own thread.
pub struct SqliteSession {
    tx: std_mpsc::Sender<Req>,
    interrupt: Arc<rusqlite::InterruptHandle>,
    /// Set by the cancel, which also interrupts SQLite; the session thread looks at it where
    /// the interrupt does not reach ([`Watch`]).
    cancel: Arc<Flag>,
    /// The cancel handle, and whether the session was given up.
    shell: Shell,
    /// Cleared when the session thread ends.
    alive: Arc<AtomicBool>,
    tx_state: TxState,
    path: PathBuf,
    /// [`Options::hidden`].
    hidden: &'static [&'static str],
    /// For tests: the statements around a statement of the client's that a server session
    /// sends ([`SqliteSession::with_read_only_tx`]). A SQLite session sends none.
    #[cfg(any(test, feature = "testing"))]
    read_only_tx: Option<(&'static str, &'static str)>,
}

/// Opens a connection to `path` with the flags, settings and setup of `options`.
pub(crate) fn open_connection(path: &Path, options: &Options) -> Result<Connection, DbError> {
    let conn = Connection::open_with_flags(path, options.flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| DbError::new(Stage::File, format!("cannot open {}: {e}", path.display())))?;
    conn.execute_batch(options.pragmas).and_then(|()| (options.setup)(&conn)).map_err(|e| DbError::new(Stage::File, format!("{}: {e}", path.display())))?;
    Ok(conn)
}

/// Opens the file of the user's profile `conn`, reporting [`Stage::File`] once it is open: read-only
/// where the profile says so (a profile set up by hand, or a session for the MCP client), else
/// as it is.
pub(crate) async fn connect(conn: &kvero_core::config::Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<SqliteSession, DbError> {
    let path = conn.database.as_deref().map(kvero_platform::paths::expand_tilde).ok_or_else(|| DbError::new(Stage::File, "no database file given"))?;
    let mode = if conn.read_only { OpenMode::ReadOnly } else { OpenMode::Existing };
    let s = SqliteSession::open(path, mode).await?;
    progress(Stage::File);
    Ok(s)
}

impl SqliteSession {
    /// Opens a user's file at `path` on a new thread.
    pub async fn open(path: PathBuf, mode: OpenMode) -> Result<SqliteSession, DbError> {
        SqliteSession::open_with(path, mode.options()).await
    }

    /// Opens `path` with `options` on a new thread.
    pub(crate) async fn open_with(path: PathBuf, options: Options) -> Result<SqliteSession, DbError> {
        let (tx, rx) = std_mpsc::channel::<Req>();
        let (open_tx, open_rx) = oneshot::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let still = alive.clone();
        let cancel = Arc::new(Flag::default());
        let flag = cancel.clone();
        let thread_path = path.clone();
        let hidden = options.hidden;
        std::thread::Builder::new()
            .name("kvero-sqlite".into())
            .spawn(move || {
                // However the thread ends, also by a panic, the session shows as gone, so the
                // next run opens a new one instead of waiting on this one.
                let _ended = Ended(still);
                match open_connection(&thread_path, &options) {
                    Ok(conn) => {
                        let _ = open_tx.send(Ok(conn.get_interrupt_handle()));
                        serve(&conn, rx, flag.as_atomic(), &options);
                    }
                    Err(e) => {
                        let _ = open_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| DbError::new(Stage::Driver, format!("cannot start a SQLite thread: {e}")))?;
        let interrupt = Arc::new(open_rx.await.map_err(|_| DbError::new(Stage::Driver, "the SQLite thread ended"))??);
        let h = interrupt.clone();
        let shell = Shell::local(cancel.handle(move || h.interrupt()));
        Ok(SqliteSession {
            tx,
            interrupt,
            cancel,
            shell,
            alive,
            tx_state: TxState::Idle,
            path,
            hidden,
            #[cfg(any(test, feature = "testing"))]
            read_only_tx: None,
        })
    }

    /// For tests: the session opens and ends a transaction around each statement of the
    /// client's with `begin` and `end`, and prepares the statement to prove it single, as a
    /// server's session does (see [`Driver::read_only_tx`] and [`Driver::prove_single`]). So the
    /// way a server's statement takes through
    /// [`DriverSession::read_only`](crate::session::DriverSession::read_only) can be tested on a
    /// file, with no server and no timing.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_read_only_tx(mut self, begin: &'static str, end: &'static str) -> SqliteSession {
        self.read_only_tx = Some((begin, end));
        self
    }

    fn gone() -> DbError {
        DbError::new(Stage::Disconnected, "the SQLite session thread ended")
    }

    /// Reads the catalog on the session's thread with `read`.
    async fn on_thread<T: Send + 'static>(&self, read: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, DbError> {
        let (reply, rx) = oneshot::channel();
        let job = move |conn: &Connection| {
            let _ = reply.send(read(conn).map_err(|e| DbError::new(Stage::Schema, e.to_string())));
        };
        self.tx.send(Req::Catalog(Box::new(job))).map_err(|_| Self::gone())?;
        rx.await.map_err(|_| Self::gone())?
    }
}

impl Drop for SqliteSession {
    fn drop(&mut self) {
        // Stops a running statement; the thread ends when it sees the channel closed.
        self.interrupt.interrupt();
    }
}

/// Clears a session's `alive` flag when the session thread ends.
struct Ended(Arc<AtomicBool>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// The rows come from the session thread in chunks, counted on this side as they reach the sink.
impl Driver for SqliteSession {
    const ENGINE: Engine = Engine::Sqlite;

    /// A local shell: SQLite's cancel is an interrupt in this process, which is always answered.
    fn shell(&self) -> &Shell {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.cancel.reset();
        let (otx, mut orx) = mpsc::unbounded_channel();
        let (atx, arx) = std_mpsc::channel();
        let mut result = Err(Self::gone());
        if self.tx.send(Req::Run { sql: sql.to_string(), out: otx, ack: arx }).is_ok() {
            while let Some(o) = orx.recv().await {
                match o {
                    Out::Columns(c) => out.columns(&c),
                    Out::Chunk(c) => {
                        let a = if crate::delivery::deliver(c, out).await { Ack::Continue } else { Ack::Stop };
                        if a == Ack::Stop {
                            out.cancelled();
                        }
                        let _ = atx.send(a);
                    }
                    Out::Message(m) => out.message(m),
                    Out::Done { error, cancelled, autocommit } => {
                        if cancelled {
                            out.cancelled();
                        }
                        self.tx_state = if autocommit { TxState::Idle } else { TxState::Open };
                        result = match error {
                            Some(e) => Err(e),
                            None => Ok(()),
                        };
                        break;
                    }
                }
            }
        }
        result
    }

    /// Prepares `sql` and never steps it: its result columns, for `check_sql`. A text that holds
    /// more than one statement is an error. A PRAGMA is refused before it is prepared, also
    /// behind EXPLAIN: SQLite carries some out while preparing them, which would change this
    /// session's settings (its `busy_timeout`, for one).
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        if kvero_core::assist::check::sqlite_pragma(sql) {
            return Err(DbError::new(Stage::Query, kvero_core::assist::refusal::PRAGMA));
        }
        let (reply, rx) = oneshot::channel();
        self.tx.send(Req::Check { sql: sql.to_string(), reply }).map_err(|_| Self::gone())?;
        rx.await.map_err(|_| Self::gone())?
    }

    /// False once the session thread ended, or the session was given up: the next run opens the
    /// file again.
    fn is_alive(&self) -> bool {
        !self.shell.gone() && self.alive.load(Ordering::SeqCst)
    }

    fn transaction(&self) -> TxState {
        self.tx_state
    }

    fn info(&self) -> SessionInfo {
        SessionInfo {
            server_version: Some(rusqlite::version().to_string()),
            database: Some(self.path.display().to_string()),
            ..SessionInfo::new(Engine::Sqlite)
        }
    }

    /// The plan as SQLite's `EXPLAIN QUERY PLAN` rows.
    async fn explain(&mut self, stmt: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.run(&format!("EXPLAIN QUERY PLAN {stmt}"), out).await
    }

    fn read_plan(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
        crate::plan::sqlite(rows)
    }

    #[cfg(any(test, feature = "testing"))]
    fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        self.read_only_tx
    }

    /// For tests, on a session given [`SqliteSession::with_read_only_tx`]: prepares `sql`, as
    /// PostgreSQL's session proves a statement single, so that a test sees whether the prepare
    /// was sent. Otherwise nothing, as on every SQLite session.
    #[cfg(any(test, feature = "testing"))]
    async fn prove_single(&mut self, sql: &str) -> Result<(), DbError> {
        match self.read_only_tx {
            Some(_) => self.check(sql).await.map(drop),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The session thread

/// Serves a session's requests, with the [`Options::rewrite`] and [`Options::notices`] of the
/// session's `options` for each statement.
fn serve(conn: &Connection, rx: std_mpsc::Receiver<Req>, cancel: &AtomicBool, options: &Options) {
    while let Ok(req) = rx.recv() {
        match req {
            Req::Run { sql, out, ack } => run(conn, &sql, &out, &ack, cancel, options),
            Req::Catalog(read) => read(conn),
            Req::Check { sql, reply } => {
                let prepared = Rewritten::new(options.rewrite, &sql);
                let r = Prepared::new(conn, prepared.text(&sql))
                    .map_err(|e| prepared.position(sqlite_error(&e, 0), 0).at_prepare())
                    .map(|stmt| stmt.map(|s| s.columns()).unwrap_or_default());
                let _ = reply.send(r);
            }
        }
    }
}

/// A statement as the session's [`Options::rewrite`] gives it to SQLite, kept so that an error
/// can point at the statement as the user wrote it.
struct Rewritten(Option<Quoted>);

impl Rewritten {
    fn new(rewrite: Rewrite, statement: &str) -> Rewritten {
        Rewritten(rewrite(statement))
    }

    fn text<'a>(&'a self, statement: &'a str) -> &'a str {
        self.0.as_ref().map_or(statement, |q| q.text.as_str())
    }

    /// The error's position in the statement as written, for one at `base` in the run's text.
    fn position(&self, e: DbError, base: usize) -> DbError {
        match (&self.0, e.position) {
            (Some(q), Some(SqlPosition::Offset(at))) if at >= base => e.with_position(SqlPosition::Offset(base + q.original(at - base))),
            _ => e,
        }
    }
}

/// Text that SQLite returns, read lossily: names in the catalog may hold any bytes, and
/// rusqlite's `String` refuses those that are not UTF-8.
struct Lossy(String);

impl FromSql for Lossy {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(t) => Ok(Lossy(String::from_utf8_lossy(t).into_owned())),
            other => String::column_result(other).map(Lossy),
        }
    }
}

/// A text column of a catalog query, lossily (see [`Lossy`]).
fn text(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<String> {
    r.get::<_, Lossy>(i).map(|t| t.0)
}

fn opt_text(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<String>> {
    r.get::<_, Option<Lossy>>(i).map(|t| t.map(|t| t.0))
}

fn interrupted(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::OperationInterrupted)
}

/// A driver error from a SQLite one; `base` is where the statement starts in the run's text.
pub(crate) fn sqlite_error(e: &rusqlite::Error, base: usize) -> DbError {
    match e {
        rusqlite::Error::SqlInputError { error, msg, offset, .. } => DbError::new(Stage::Query, msg.clone())
            .with_number(i64::from(error.extended_code.get()))
            .with_position(SqlPosition::Offset(base + (*offset).max(0) as usize)),
        rusqlite::Error::SqliteFailure(f, msg) => {
            DbError::new(Stage::Query, msg.clone().unwrap_or_else(|| f.to_string())).with_number(i64::from(f.extended_code.get()))
        }
        other => DbError::new(Stage::Query, other.to_string()),
    }
}

/// Hands a chunk to the core thread and waits for the sink's answer.
fn send_chunk(chunk: Option<Chunk>, out: &mpsc::UnboundedSender<Out>, ack: &std_mpsc::Receiver<Ack>) -> bool {
    match chunk {
        None => true,
        Some(c) => out.send(Out::Chunk(c)).is_ok() && matches!(ack.recv(), Ok(Ack::Continue)),
    }
}

/// While it lives, SQLite stops whatever runs on its connection once `cancel` is set, as its
/// interrupt does. The interrupt alone can be lost: SQLite forgets it when a statement starts
/// while no other runs, so a cancel that lands between two statements of the connection (the
/// notices' queries and the user's statement, or just before a statement's first step) would
/// let the next one run to its end. SQLite asks the handler every thousand instructions of its
/// programs: a load of the flag, which no statement is slower for.
struct Watch<'c> {
    conn: &'c Connection,
}

impl<'c> Watch<'c> {
    fn new(conn: &'c Connection, cancel: &'c AtomicBool) -> Watch<'c> {
        /// Nonzero, which makes SQLite stop the statement as interrupted, once `cancel` is set.
        extern "C" fn stop(cancel: *mut std::ffi::c_void) -> std::ffi::c_int {
            // SAFETY: the pointer is the `AtomicBool` given to `Watch::new`, which outlives the
            // watch, and the handler is removed when the watch is dropped.
            std::ffi::c_int::from(unsafe { &*cancel.cast::<AtomicBool>() }.load(Ordering::Relaxed))
        }
        // SAFETY: the handle is `conn`'s, on this thread; the pointer stays valid while the
        // handler is set (see `stop`).
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 1000, Some(stop), std::ptr::from_ref(cancel).cast_mut().cast()) };
        Watch { conn }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        // SAFETY: the handle is the connection's, on this thread; this removes the handler.
        unsafe { rusqlite::ffi::sqlite3_progress_handler(self.conn.handle(), 0, None, std::ptr::null_mut()) };
    }
}

/// What a statement says that stopped because a table it reads changed between its prepare and
/// its first step, and with it the statement's columns.
const CHANGED: &str = "A table this statement reads was replaced while it was being prepared (a pin was refreshed), and its columns changed. Run it again.";

/// Runs every statement of `sql` in turn. `cancel` is checked between statements and chunks,
/// where SQLite's interrupt would not reach, and by SQLite itself while it runs ([`Watch`]).
fn run(conn: &Connection, sql: &str, out: &mpsc::UnboundedSender<Out>, ack: &std_mpsc::Receiver<Ack>, cancel: &AtomicBool, options: &Options) {
    let _watch = Watch::new(conn, cancel);
    let mut cancelled = false;
    let mut error = None;
    let script = Script::new(Dialect::Sqlite, sql);
    'statements: for statement in script.statements() {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let range = statement.range();
        let written = &sql[range.clone()];
        let prepared = Rewritten::new(options.rewrite, written);
        let text = prepared.text(written);
        let mut stmt = match Prepared::new(conn, text) {
            Ok(Some(s)) => s,
            // Only comments: nothing to run.
            Ok(None) => continue,
            // A cancel can land while SQLite still parses the statement: it is a cancel there
            // too, not an error.
            Err(e) if interrupted(&e) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                error = Some(prepared.position(sqlite_error(&e, range.start), range.start).at_prepare());
                break;
            }
        };
        let writes = !stmt.readonly() && statement.head().first_is(&["INSERT", "UPDATE", "DELETE", "REPLACE", "WITH"]);
        for m in (options.notices)(conn, text, cancel) {
            let _ = out.send(Out::Message(m));
        }
        // A cancel that landed while the notices were read: SQLite's interrupt went to their
        // queries, and it forgets it when this statement starts.
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        // The columns go out before the first step, so a slow statement shows them while it
        // works. When a table it reads changed since the prepare (a pin refreshed while the
        // notices were read), SQLite prepares the statement again at that step, for the new
        // table; if its columns are then others, its rows would come under the old ones. A query
        // stops there with an error instead; a change of rows has been made by that step, so its
        // rows (`RETURNING`) come as a result of their own, under their columns.
        let mut n = stmt.column_count();
        let columns = stmt.columns();
        if n > 0 {
            let _ = out.send(Out::Columns(columns.clone()));
        }
        let mut stepped = stmt.step();
        if stmt.prepared_again() && stmt.columns() != columns {
            if stmt.readonly() {
                error = Some(DbError::new(Stage::Query, CHANGED));
                break;
            }
            n = stmt.column_count();
            let _ = out.send(Out::Columns(stmt.columns()));
        }
        let mut b = ChunkBuilder::new(n);
        loop {
            match stepped {
                Ok(true) => {
                    for i in 0..n {
                        match stmt.value(i) {
                            ValueRef::Integer(v) => b.push_i64(v),
                            ValueRef::Real(v) => b.push_f64(v),
                            ValueRef::Text(t) => b.push_text(&String::from_utf8_lossy(t)),
                            ValueRef::Blob(v) => b.push_bytes(v),
                            ValueRef::Null => b.push_null(),
                        }
                    }
                    b.end_row();
                    if b.is_full() && (!send_chunk(b.take(), out, ack) || cancel.load(Ordering::SeqCst)) {
                        cancelled = true;
                        break 'statements;
                    }
                }
                Ok(false) => break,
                Err(e) => {
                    if interrupted(&e) {
                        cancelled = true;
                        let _ = send_chunk(b.take(), out, ack);
                    } else {
                        error = Some(sqlite_error(&e, range.start));
                    }
                    break 'statements;
                }
            }
            stepped = stmt.step();
        }
        drop(stmt);
        if !send_chunk(b.take(), out, ack) {
            cancelled = true;
            break;
        }
        if n == 0 && writes {
            let _ = out.send(Out::Message(Message::rows_affected(conn.changes())));
        }
    }
    let _ = out.send(Out::Done { error, cancelled, autocommit: conn.is_autocommit() });
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::{Flow, Sink};
    use kvero_core::schema::{SchemaPart, SchemaPath, SchemaRequest, TriggerInfo};
    use rusqlite::ffi;
    use std::sync::atomic::AtomicUsize;

    use crate::catalog::answer;

    /// A run as the engine makes it, with its end counted (see [`crate::driver::counted`]): its
    /// error, if it had one.
    async fn run(s: &mut SqliteSession, sql: &str, out: &mut dyn Sink) -> Result<(), DbError> {
        crate::driver::counted(s, crate::driver::Work::Run(sql), out).await.error.map_or(Ok(()), Err)
    }

    /// The tree's level under a table: its indexes, and its triggers with when they fire.
    #[tokio::test(flavor = "current_thread")]
    async fn table_objects_list_indexes_and_triggers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE orders (id INTEGER PRIMARY KEY, created_at TEXT, total REAL);
                 CREATE INDEX ix_orders_created_at ON orders (created_at);
                 CREATE TABLE log (msg TEXT);
                 CREATE TRIGGER orders_audit AFTER UPDATE ON orders BEGIN INSERT INTO log VALUES ('u'); END;",
            )
            .unwrap();
        let mut s = SqliteSession::open(path, OpenMode::Existing).await.unwrap();
        let req = SchemaRequest::TableObjects { path: SchemaPath::default(), table: "orders".into() };
        let Ok(SchemaPart::TableObjects(objects)) = answer(&mut s, &req).await else { panic!("no table objects") };
        let names: Vec<&str> = objects.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["ix_orders_created_at"]);
        assert_eq!(objects.triggers, [TriggerInfo { name: "orders_audit".into(), fires: "after update".into() }]);
        let Ok(SchemaPart::Routines(routines)) = answer(&mut s, &SchemaRequest::Routines { path: SchemaPath::default() }).await else {
            panic!("no routines answer")
        };
        assert!(routines.is_empty());
    }

    /// The statements SQLite ran on the connections that [`traced`] set up, in order.
    static TRACED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// Notes each statement SQLite starts to run on the connection, through its trace hook.
    fn traced(conn: &Connection) -> rusqlite::Result<()> {
        unsafe extern "C" fn note(_: std::ffi::c_uint, _: *mut std::ffi::c_void, stmt: *mut std::ffi::c_void, _: *mut std::ffi::c_void) -> std::ffi::c_int {
            // SAFETY: for SQLITE_TRACE_STMT the third argument is the statement that starts, and
            // the text SQLite hands back for it lives until the statement is finalized.
            let sql = unsafe { ffi::sqlite3_sql(stmt.cast()) };
            if !sql.is_null() {
                let text = unsafe { std::ffi::CStr::from_ptr(sql) }.to_string_lossy().into_owned();
                TRACED.lock().unwrap_or_else(|e| e.into_inner()).push(text);
            }
            0
        }
        // SAFETY: the handle is `conn`'s, open on this thread; the hook is a plain function and
        // needs no context.
        unsafe { ffi::sqlite3_trace_v2(conn.handle(), ffi::SQLITE_TRACE_STMT, Some(note), std::ptr::null_mut()) };
        Ok(())
    }

    /// Opening a table in the tree loads its columns, indexes and triggers, and nothing it does
    /// not show: no foreign-key query whose answer is thrown away (B30).
    #[tokio::test(flavor = "current_thread")]
    async fn opening_a_table_runs_no_foreign_key_query() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fk.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (id INTEGER PRIMARY KEY);
                 CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers (id));
                 CREATE INDEX orders_customer ON orders (customer_id);",
            )
            .unwrap();
        let options = Options { setup: traced, ..OpenMode::Existing.options() };
        let mut s = SqliteSession::open_with(path, options).await.unwrap();
        TRACED.lock().unwrap().clear();
        let req = SchemaRequest::TableObjects { path: SchemaPath::default(), table: "orders".into() };
        answer(&mut s, &req).await.unwrap();
        let ran = TRACED.lock().unwrap().clone();
        assert!(ran.iter().any(|q| q.contains("index_list")), "{ran:?}");
        assert!(!ran.iter().any(|q| q.contains("foreign_key_list")), "{ran:?}");
    }

    /// A user's file shows every table, also one named as Local's staging tables are; Local's
    /// options leave out those of its own, and nothing else.
    #[tokio::test(flavor = "current_thread")]
    async fn only_local_hides_tables_by_their_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("names.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE _kvero_pin_tmp_1 (x); CREATE TABLE _kvero_upload_tmp_2 (x); CREATE TABLE xkvero_upload_tmp_3 (x);
                 CREATE TABLE \"it's\" (x);",
            )
            .unwrap();
        let req = SchemaRequest::Tables { path: SchemaPath::default() };
        let names = |part: SchemaPart| {
            let SchemaPart::Tables(t) = part else { panic!("{part:?}") };
            t.into_iter().map(|t| t.name).collect::<Vec<_>>()
        };
        let mut s = SqliteSession::open(path.clone(), OpenMode::Existing).await.unwrap();
        assert_eq!(names(answer(&mut s, &req).await.unwrap()), ["_kvero_pin_tmp_1", "_kvero_upload_tmp_2", "it's", "xkvero_upload_tmp_3"]);
        let mut local = SqliteSession::open_with(path, crate::local::OPTIONS).await.unwrap();
        assert_eq!(names(answer(&mut local, &req).await.unwrap()), ["it's", "xkvero_upload_tmp_3"]);
    }

    /// How often SQLite asked the connections that [`counted_prepares`] set up whether a SELECT
    /// may run: once each time a SELECT is prepared, never when it is stepped.
    static SELECTS_PREPARED: AtomicUsize = AtomicUsize::new(0);

    /// Counts each prepare of a SELECT on the connection, through its authorizer, which SQLite
    /// calls while it compiles a statement.
    fn counted_prepares(conn: &Connection) -> rusqlite::Result<()> {
        unsafe extern "C" fn note(
            _: *mut std::ffi::c_void,
            action: std::ffi::c_int,
            _: *const std::ffi::c_char,
            _: *const std::ffi::c_char,
            _: *const std::ffi::c_char,
            _: *const std::ffi::c_char,
        ) -> std::ffi::c_int {
            if action == ffi::SQLITE_SELECT {
                SELECTS_PREPARED.fetch_add(1, Ordering::SeqCst);
            }
            ffi::SQLITE_OK
        }
        // SAFETY: the handle is `conn`'s, open on this thread; the hook is a plain function and
        // needs no context.
        unsafe { ffi::sqlite3_set_authorizer(conn.handle(), Some(note), std::ptr::null_mut()) };
        Ok(())
    }

    /// A statement that returns rows is prepared once: its columns are described from the
    /// statement that is then stepped (M11), and a check prepares it once too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_statement_is_prepared_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("once.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (a TEXT COLLATE NOCASE); INSERT INTO t VALUES ('x'), ('y');").unwrap();
        let options = Options { setup: counted_prepares, ..OpenMode::Existing.options() };
        let mut s = SqliteSession::open_with(path, options).await.unwrap();
        SELECTS_PREPARED.store(0, Ordering::SeqCst);
        let mut v = Values(Vec::new());
        run(&mut s, "SELECT a FROM t ORDER BY a", &mut v).await.unwrap();
        assert_eq!(v.0, ["x", "y"]);
        assert_eq!(SELECTS_PREPARED.swap(0, Ordering::SeqCst), 1);
        let cols = s.check("SELECT a FROM t").await.unwrap();
        assert_eq!((cols[0].name.as_str(), cols[0].type_name.as_str(), cols[0].text.case), ("a", "TEXT", true));
        assert_eq!(SELECTS_PREPARED.load(Ordering::SeqCst), 1);
    }

    /// The first column of each row, as text.
    struct Values(Vec<String>);

    impl Sink for Values {
        fn columns(&mut self, _: &[Column]) {}
        fn rows(&mut self, chunk: Chunk) -> Flow {
            for r in 0..chunk.rows() {
                let mut s = String::new();
                kvero_core::value::write_plain(chunk.cell(r, 0), &mut s);
                self.0.push(s);
            }
            Flow::Continue
        }
        fn message(&mut self, _: Message) {}
    }

    /// A check prepares and runs nothing, so it leaves the session as it was: a PRAGMA, which
    /// SQLite may carry out while preparing it (also behind EXPLAIN), is refused unprepared.
    #[tokio::test(flavor = "current_thread")]
    async fn checks_leave_the_session_settings_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (a)").unwrap();
        let mut s = SqliteSession::open(path, OpenMode::Existing).await.unwrap();
        async fn setting(s: &mut SqliteSession, name: &str) -> Vec<String> {
            let mut v = Values(Vec::new());
            run(s, &format!("PRAGMA {name}"), &mut v).await.unwrap();
            v.0
        }
        for sql in ["EXPLAIN PRAGMA query_only = ON", "EXPLAIN QUERY PLAN PRAGMA busy_timeout = 0", "PRAGMA busy_timeout = 0"] {
            let e = s.check(sql).await.unwrap_err();
            assert_eq!(e.message, kvero_core::assist::refusal::PRAGMA, "{sql}");
        }
        assert_eq!(setting(&mut s, "query_only").await, ["0"]);
        assert_eq!(setting(&mut s, "busy_timeout").await, ["5000"]);
        let cols = s.check("EXPLAIN QUERY PLAN SELECT a FROM t").await.unwrap();
        assert!(!cols.is_empty());
    }

    /// Notices that take until the run is cancelled, and a little longer, so that SQLite's
    /// interrupt has come too, and reads the catalog meanwhile as Local's do.
    fn notices_until_cancelled(conn: &Connection, _: &str, cancel: &AtomicBool) -> Vec<Message> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !cancel.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            let _ = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0));
        Vec::new()
    }

    /// A cancel that lands while a statement's notices are read stops the statement: SQLite
    /// forgets its interrupt when the statement starts, and this one returns no row for seconds,
    /// so nothing else would stop it (B86).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_while_the_notices_are_read_stops_the_statement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (a)").unwrap();
        let options = Options { notices: notices_until_cancelled, ..OpenMode::Existing.options() };
        let mut s = SqliteSession::open_with(path, options).await.unwrap();
        let cancel = s.cancel_handle();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            cancel.cancel();
        });
        let started = std::time::Instant::now();
        let mut v = Values(Vec::new());
        let summary = crate::driver::counted(
            &mut s,
            crate::driver::Work::Run("WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM r WHERE x < 30000000) SELECT count(*) FROM r"),
            &mut v,
        )
        .await;
        canceller.join().unwrap();
        assert!(summary.cancelled, "the statement ran to its end after {:?}: {:?}", started.elapsed(), v.0);
        assert!(v.0.is_empty(), "{:?}", v.0);
        assert!(s.is_alive());
    }

    /// Notices during which another connection puts a new table `p` in place, as a pin's refresh
    /// does: the session's statement was prepared for the old one.
    fn notices_while_p_is_replaced(conn: &Connection, _: &str, _: &AtomicBool) -> Vec<Message> {
        let other = Connection::open(conn.path().expect("a file")).unwrap();
        other
            .execute_batch(
                "CREATE TABLE p_new (secret TEXT, id INTEGER, code TEXT); INSERT INTO p_new VALUES ('s0', 100, 'x'), ('s1', 101, 'y');
                 BEGIN; DROP TABLE p; ALTER TABLE p_new RENAME TO p; COMMIT;",
            )
            .unwrap();
        Vec::new()
    }

    /// The names of the result's columns and its rows, each as its values joined by `|`.
    #[derive(Default)]
    struct Table {
        columns: Vec<String>,
        rows: Vec<String>,
    }

    impl Sink for Table {
        fn columns(&mut self, columns: &[Column]) {
            self.columns = columns.iter().map(|c| c.name.clone()).collect();
        }
        fn rows(&mut self, chunk: Chunk) -> Flow {
            for r in 0..chunk.rows() {
                let mut row = String::new();
                for c in 0..chunk.columns() {
                    if c > 0 {
                        row.push('|');
                    }
                    kvero_core::value::write_plain(chunk.cell(r, c), &mut row);
                }
                self.rows.push(row);
            }
            Flow::Continue
        }
        fn message(&mut self, _: Message) {}
    }

    /// A table replaced between the prepare of a statement and its first step: SQLite prepares
    /// the statement again there, for the new table. Its rows do not come under the old table's
    /// columns: a query whose columns changed stops with an error, and one whose columns stayed
    /// shows the new rows (B93).
    #[tokio::test(flavor = "current_thread")]
    async fn a_table_replaced_before_the_first_step_shows_no_rows_under_its_old_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE p (id INTEGER, code TEXT); INSERT INTO p VALUES (100, 'x');").unwrap();
        let options = Options { notices: notices_while_p_is_replaced, ..OpenMode::Existing.options() };
        let mut s = SqliteSession::open_with(path, options).await.unwrap();
        let mut t = Table::default();
        let e = run(&mut s, "SELECT * FROM p ORDER BY id", &mut t).await.unwrap_err();
        assert_eq!(e.message, CHANGED);
        assert_eq!(t.columns, ["id", "code"]);
        assert!(t.rows.is_empty(), "{:?}", t.rows);
        // The next run is prepared for the new table, which the notices replace by one with the
        // same columns: its rows come.
        let mut t = Table::default();
        run(&mut s, "SELECT * FROM p ORDER BY id", &mut t).await.unwrap();
        assert_eq!(t.columns, ["secret", "id", "code"]);
        assert_eq!(t.rows, ["s0|100|x", "s1|101|y"]);
    }

    /// A session given up (its state is not known, as after a transaction that could not be
    /// ended) shows as gone, so the next run opens the file again, as for every other engine.
    #[tokio::test(flavor = "current_thread")]
    async fn a_session_given_up_shows_as_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (a)").unwrap();
        let mut s = SqliteSession::open(path, OpenMode::Existing).await.unwrap();
        assert!(s.is_alive());
        s.give_up();
        assert!(!s.is_alive());
    }

    #[test]
    fn a_session_thread_that_panics_shows_as_gone() {
        let alive = Arc::new(AtomicBool::new(true));
        let flag = alive.clone();
        let thread = std::thread::spawn(move || {
            let _ended = Ended(flag);
            panic!("a bug in the session thread");
        });
        assert!(thread.join().is_err());
        assert!(!alive.load(Ordering::SeqCst));
    }
}
