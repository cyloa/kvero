//! Query history (PLAN section 10): `history.db` in the state directory, a SQLite file private to
//! the user, with time, connection id, SQL, duration, rows and error of every run, and who ran it
//! ([`Source`]: the user, or the client with or without a card, PLAN-MCP section 6), and for a
//! query of Azure Monitor Logs its time range, as chosen and as sent (PLAN-APPINSIGHTS section
//! 3). It is capped by age and by size, oldest entries first.
//!
//! The core thread records runs through its own handle (`Recorder`); the UI opens another
//! [`History`] on the same file for searching (Ctrl+R). WAL mode lets the two work side by side.
//! Every record masks the secrets of its SQL and its error before they are written
//! ([`History::record`]), whoever records.
//!
//! Beside each entry the file keeps the hashes of the texts its run keeps (`history_text`: the
//! whole statement, its pieces and parts, [`kvero_core::sql::kept_hashes`]), so that closing an
//! untitled tab can ask whether the history holds its text without reading the entries
//! ([`History::holding`]). The hashes are of the text as the file holds it: a statement whose
//! password was masked is hashed masked, so nothing in the file tells what was typed.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kvero_core::driver::{AbsoluteRange, Engine, RunRange, Summary, TimeRange};
use kvero_core::query::{kept_hashes, redact};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};

/// How much history is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryLimits {
    /// Entries older than this are removed.
    pub max_age: Duration,
    /// The SQL and error texts together stay below this many bytes.
    pub max_bytes: u64,
}

impl Default for HistoryLimits {
    fn default() -> HistoryLimits {
        HistoryLimits { max_age: Duration::from_secs(180 * 24 * 3600), max_bytes: 64 * 1024 * 1024 }
    }
}

/// Who a run is from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// The user's own run.
    #[default]
    User,
    /// The client's SQL, run from its request card.
    McpApproved,
    /// The client's SQL as the user edited it before running.
    McpEdited,
    /// The client's SQL, run under a grant without a card.
    McpGranted,
    /// The client's SQL, which the user rejected: recorded so the user can see what was asked.
    McpRejected,
}

impl Source {
    pub fn key(self) -> &'static str {
        match self {
            Source::User => "user",
            Source::McpApproved => "mcp-approved",
            Source::McpEdited => "mcp-edited",
            Source::McpGranted => "mcp-granted",
            Source::McpRejected => "mcp-rejected",
        }
    }

    pub fn parse(s: &str) -> Source {
        [Source::McpApproved, Source::McpEdited, Source::McpGranted, Source::McpRejected].into_iter().find(|k| k.key() == s).unwrap_or(Source::User)
    }
}

/// A run to record, its SQL and error as they were: [`History::record`] masks their secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewHistoryEntry {
    pub time: SystemTime,
    pub connection: String,
    /// The dialect the run was cut in, which cuts `sql` into the texts it keeps.
    pub dialect: Engine,
    pub sql: String,
    pub duration: Duration,
    pub rows: u64,
    /// The error text, if the run failed.
    pub error: Option<String>,
    pub source: Source,
    /// The time range it ran with: as chosen ("last 24 hours") and the fixed one sent. `None`
    /// for an engine without one.
    pub range: Option<RunRange>,
}

/// A recorded run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: i64,
    pub time: SystemTime,
    pub connection: String,
    pub sql: String,
    pub duration: Duration,
    pub rows: u64,
    pub error: Option<String>,
    pub source: Source,
    /// See [`NewHistoryEntry::range`]: opening the entry sets the tab's range to the chosen one.
    pub range: Option<RunRange>,
}

/// A recorded run without its statement and error, for a list that shows each statement in a
/// line ([`History::recent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRun {
    pub id: i64,
    pub time: SystemTime,
    pub connection: String,
    pub duration: Duration,
    pub rows: u64,
    /// Whether the run failed: it has an error text.
    pub failed: bool,
    pub source: Source,
    /// See [`NewHistoryEntry::range`].
    pub range: Option<RunRange>,
}

/// An open history file.
pub struct History {
    conn: Connection,
    limits: HistoryLimits,
    since_prune: u32,
    /// The last entry recorded before the file kept the hashes of the texts, 0 for none: the
    /// entries up to it have none ([`History::unhashed`]).
    unhashed_until: i64,
}

fn millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn err(e: rusqlite::Error) -> String {
    format!("history: {e}")
}

/// How long a handle waits for another one that holds the file.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// Switches the file to WAL, which lets the engine's handle and the UI's work side by side.
/// SQLite does not wait the busy timeout for this: when two handles switch a new file at the
/// same time, one of them fails at once with "database is locked". It tries again until the
/// other one has switched, which makes the switch a no-op.
fn set_wal(conn: &Connection) -> rusqlite::Result<()> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    loop {
        match conn.execute_batch("PRAGMA journal_mode = WAL;") {
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            r => return r,
        }
    }
}

impl History {
    /// `$XDG_STATE_HOME/kvero/history.db`.
    pub fn default_path() -> PathBuf {
        kvero_platform::paths::state_dir().join("history.db")
    }

    /// Opens or creates the file (private to the user) and prunes it to `limits`.
    pub fn open(path: &Path, limits: HistoryLimits) -> Result<History, String> {
        if let Some(dir) = path.parent() {
            kvero_platform::paths::create_private_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        if !path.exists() {
            kvero_platform::paths::open_private_file(path, false).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        // SQLite gives the -wal and -shm files the database file's permissions.
        kvero_platform::paths::make_private(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut conn = Connection::open(path).map_err(err)?;
        // The busy timeout comes first: other handles may be setting the same file up at this
        // moment (the engine's and the sidebar's at start, Ctrl+R, a second instance), and
        // everything below waits for them rather than failing.
        conn.busy_timeout(BUSY_TIMEOUT).map_err(err)?;
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;").map_err(err)?;
        set_wal(&conn).map_err(err)?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;").map_err(err)?;
        // The table is made, and a file from before the source was kept gets the column, in
        // one write transaction: handles opened at the same time take turns, and each one
        // looks at the schema as the one before it left it. Looked at outside a transaction,
        // two handles could both find the column missing, and the second to add it failed.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(err)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY,
                 time INTEGER NOT NULL,
                 connection TEXT NOT NULL,
                 sql TEXT NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 rows INTEGER NOT NULL,
                 error TEXT,
                 source TEXT NOT NULL DEFAULT 'user',
                 range_chosen TEXT,
                 range_sent TEXT
             );
             CREATE INDEX IF NOT EXISTS history_connection ON history (connection, id);",
        )
        .map_err(err)?;
        // `CREATE TABLE IF NOT EXISTS` leaves a file from before the source was kept as it is.
        let has_source = tx.prepare("SELECT 1 FROM pragma_table_info('history') WHERE name = 'source'").and_then(|mut st| st.exists([])).map_err(err)?;
        if !has_source {
            tx.execute_batch("ALTER TABLE history ADD COLUMN source TEXT NOT NULL DEFAULT 'user'").map_err(err)?;
        }
        // The time range of a query of Azure Monitor Logs: as chosen (`TimeRange::key`) and as
        // sent (`AbsoluteRange::iso`). Runs from before have none.
        let has_range = tx.prepare("SELECT 1 FROM pragma_table_info('history') WHERE name = 'range_chosen'").and_then(|mut st| st.exists([])).map_err(err)?;
        if !has_range {
            tx.execute_batch("ALTER TABLE history ADD COLUMN range_chosen TEXT; ALTER TABLE history ADD COLUMN range_sent TEXT;").map_err(err)?;
        }
        // The hashes of the texts each entry's run keeps, with the entry's time: a row whose
        // entry is gone, or whose id an older version of the app gave to another run, has no
        // entry of that time. The file that gets the table notes which entries came before it,
        // which have no hashes; a new file has none of those.
        let has_texts =
            tx.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'history_text'").and_then(|mut st| st.exists([])).map_err(err)?;
        if !has_texts {
            tx.execute_batch(
                "CREATE TABLE history_text (
                     hash INTEGER NOT NULL,
                     entry INTEGER NOT NULL,
                     time INTEGER NOT NULL,
                     PRIMARY KEY (hash, entry)
                 ) WITHOUT ROWID;
                 CREATE INDEX history_text_entry ON history_text (entry);
                 CREATE TABLE IF NOT EXISTS history_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
                 INSERT OR REPLACE INTO history_meta (key, value) SELECT 'unhashed_until', coalesce(max(id), 0) FROM history;",
            )
            .map_err(err)?;
        }
        let unhashed_until: i64 =
            tx.query_row("SELECT value FROM history_meta WHERE key = 'unhashed_until'", [], |r| r.get(0)).optional().map_err(err)?.unwrap_or(0);
        tx.commit().map_err(err)?;
        let mut h = History { conn, limits, since_prune: 0, unhashed_until };
        h.prune()?;
        Ok(h)
    }

    /// Records a run, and the hashes of the texts it keeps, in one transaction. Ok only when the
    /// entry is in the file once the call is over: the app counts a recorded run's text as
    /// kept.
    ///
    /// Secrets never reach the file: passwords in `ALTER USER … PASSWORD '…'` and the like, and
    /// KQL's hidden strings, are masked in the SQL ([`redact`]), and in an error that quotes the
    /// statement (MySQL's "near '…'", KQL's failing token). The size and the hashes are of the
    /// text as the file holds it, masked.
    ///
    /// A run whose SQL and error are more than the size limit by themselves is not recorded. The
    /// limit drops the oldest entries until the rest fit, and nothing fits beside such a run:
    /// the next prune would remove it, and every older entry with it, so writing it would cost
    /// the whole history and keep nothing.
    pub fn record(&mut self, e: &NewHistoryEntry) -> Result<i64, String> {
        let kept = redact(e.dialect, &e.sql);
        let error = e.error.as_ref().map(|m| kept.mask_error(m));
        let sql = kept.text;
        let size = sql.len() + error.as_ref().map_or(0, String::len);
        if size as u64 > self.limits.max_bytes {
            return Err(format!("history: the run is {size} bytes, more than the history keeps in all ({})", self.limits.max_bytes));
        }
        let hashes = kept_hashes(e.dialect, &sql);
        let time = millis(e.time);
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO history (time, connection, sql, duration_ms, rows, error, source, range_chosen, range_sent) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                time,
                e.connection,
                sql,
                e.duration.as_millis() as i64,
                e.rows as i64,
                error,
                e.source.key(),
                e.range.map(|r| r.chosen.key()),
                e.range.and_then(|r| r.sent).map(|r| r.iso()),
            ],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        // Rows an older version of the app left for an entry of this id, which it pruned.
        tx.execute("DELETE FROM history_text WHERE entry = ?", [id]).map_err(err)?;
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO history_text (hash, entry, time) VALUES (?, ?, ?)").map_err(err)?;
            for h in hashes {
                st.execute(params![h as i64, id, time]).map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        self.since_prune += 1;
        // The prune keeps the newest entries that fit, so this one stays but past the age
        // limit (a run whose start the clock puts that far back); then it is not kept.
        if self.since_prune >= 200 && self.prune()? > 0 && self.statement(id)?.is_none() {
            return Err("history: the run is older than the history keeps".into());
        }
        Ok(id)
    }

    /// Removes entries past the age limit, then the oldest until the size limit holds. Returns how
    /// many were removed. A text's size is its bytes, which `octet_length` takes from the row's
    /// header: casting the texts to blobs read all of them, 64 MB at the limit, at every open.
    /// The hashes of the texts of the entries removed go with them, in the same transaction.
    pub fn prune(&mut self) -> Result<usize, String> {
        self.since_prune = 0;
        let cutoff = millis(SystemTime::now()) - self.limits.max_age.as_millis() as i64;
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute("DELETE FROM history_text WHERE entry IN (SELECT id FROM history WHERE time < ?)", [cutoff]).map_err(err)?;
        let mut removed = tx.execute("DELETE FROM history WHERE time < ?", [cutoff]).map_err(err)?;
        let boundary: Option<i64> = tx
            .query_row(
                "SELECT id FROM (SELECT id, sum(octet_length(sql) + coalesce(octet_length(error), 0)) \
                 OVER (ORDER BY id DESC) AS acc FROM history) WHERE acc > ? ORDER BY id DESC LIMIT 1",
                [self.limits.max_bytes as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(b) = boundary {
            tx.execute("DELETE FROM history_text WHERE entry <= ?", [b]).map_err(err)?;
            removed += tx.execute("DELETE FROM history WHERE id <= ?", [b]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        if removed > 0 {
            self.conn.execute_batch("PRAGMA incremental_vacuum;").map_err(err)?;
        }
        Ok(removed)
    }

    /// The most recent distinct statements whose SQL contains every word of `query` (ignoring
    /// case), newest first, for one connection or all. The UI ranks them fuzzily.
    pub fn search(&self, query: &str, connection: Option<&str>, limit: usize) -> Result<Vec<HistoryEntry>, String> {
        let mut filter = String::new();
        let mut args: Vec<String> = Vec::new();
        for word in query.split_whitespace() {
            filter.push_str(" AND sql LIKE ? ESCAPE '\\'");
            let escaped = word.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            args.push(format!("%{escaped}%"));
        }
        self.newest_distinct(connection, &filter, args, limit, |run, sql, error| HistoryEntry {
            id: run.id,
            time: run.time,
            connection: run.connection,
            sql: sql.to_string(),
            duration: run.duration,
            rows: run.rows,
            error: error.map(str::to_string),
            source: run.source,
            range: run.range,
        })
    }

    /// The most recent distinct statements, newest first, for one connection or all, as
    /// [`History::search`] lists them, but without their texts: `keep` is given each statement
    /// whole and makes what is kept of it (the palette's line, cut to what a row shows). The
    /// whole text is read again by its id when it is wanted ([`History::statement`]), so a list
    /// of 2,000 statements of 32 KB holds kilobytes, not 64 MB.
    pub fn recent<T>(&self, connection: Option<&str>, limit: usize, mut keep: impl FnMut(&str) -> T) -> Result<Vec<(HistoryRun, T)>, String> {
        self.newest_distinct(connection, "", Vec::new(), limit, |run, sql, _| (run, keep(sql)))
    }

    /// Which of `hashes` ([`kvero_core::sql::text_hash`]) the history holds a text by, on any
    /// connection: a text whose hash is here ran, as it is, in an entry the file still has.
    /// Each is looked up in the index, so the question costs no more for a full history. The
    /// entries recorded before the file kept the hashes are not asked ([`History::unhashed`]).
    pub fn holding(&self, hashes: &[u64]) -> Result<HashSet<u64>, String> {
        let mut st =
            self.conn.prepare("SELECT 1 FROM history_text t JOIN history h ON h.id = t.entry AND h.time = t.time WHERE t.hash = ? LIMIT 1").map_err(err)?;
        let mut out = HashSet::new();
        for &h in hashes {
            if st.exists([h as i64]).map_err(err)? {
                out.insert(h);
            }
        }
        Ok(out)
    }

    /// The newest distinct statements of `connection`, at most `limit`, among the entries
    /// recorded before the file kept the hashes of the texts, which [`History::holding`] does
    /// not know: none once those are pruned.
    pub fn unhashed(&self, connection: &str, limit: usize) -> Result<Vec<String>, String> {
        let oldest: Option<i64> = self.conn.query_row("SELECT min(id) FROM history", [], |r| r.get(0)).map_err(err)?;
        if oldest.is_none_or(|o| o > self.unhashed_until) {
            return Ok(Vec::new());
        }
        self.newest_distinct(Some(connection), " AND id <= ?", vec![self.unhashed_until.to_string()], limit, |_, sql, _| sql.to_string())
    }

    /// The whole statement of entry `id`, `None` once it is pruned.
    pub fn statement(&self, id: i64) -> Result<Option<String>, String> {
        self.conn.query_row("SELECT sql FROM history WHERE id = ?", [id], |r| r.get(0)).optional().map_err(err)
    }

    /// Gives `visit` the whole statement of each entry of `ids` in turn, with its place in
    /// `ids`, as the file holds it: nothing is copied, so the statements can be looked through
    /// without being held. Entries pruned since are passed over. Stops when `visit` says false.
    pub fn statements(&self, ids: &[i64], mut visit: impl FnMut(usize, &str) -> bool) -> Result<(), String> {
        let mut st = self.conn.prepare("SELECT sql FROM history WHERE id = ?").map_err(err)?;
        for (k, id) in ids.iter().enumerate() {
            let mut rows = st.query([id]).map_err(err)?;
            let Some(r) = rows.next().map_err(err)? else { continue };
            let sql = r.get_ref(0).map_err(err)?.as_str().map_err(|e| err(e.into()))?;
            if !visit(k, sql) {
                break;
            }
        }
        Ok(())
    }

    /// The newest entry of each distinct statement of `connection` (or of all) that `filter`
    /// (conditions after `WHERE …`, with their `args`) keeps, newest first, at most `limit`;
    /// `make` is given each with its statement and error as the file holds them.
    ///
    /// The entries are read newest first and a statement seen before is passed over, so the
    /// reading stops at the `limit`-th distinct one. `GROUP BY connection, sql` did the same but
    /// sorted the whole texts to group them: 150 ms of the 220 it took to list a history at its
    /// 64 MB limit. A statement is told from those seen before by a 64-bit hash of its
    /// connection and text, keyed afresh for each list: two different statements alike in it,
    /// less likely than one in 10^9 among 100,000 of them, would show as one.
    fn newest_distinct<T>(
        &self,
        connection: Option<&str>,
        filter: &str,
        mut args: Vec<String>,
        limit: usize,
        mut make: impl FnMut(HistoryRun, &str, Option<&str>) -> T,
    ) -> Result<Vec<T>, String> {
        let mut sql = String::from("SELECT id, time, connection, sql, duration_ms, rows, error, source, range_chosen, range_sent FROM history WHERE 1 = 1");
        if let Some(c) = connection {
            sql.push_str(" AND connection = ?");
            args.insert(0, c.to_string());
        }
        sql.push_str(filter);
        sql.push_str(" ORDER BY id DESC");
        let mut st = self.conn.prepare(&sql).map_err(err)?;
        let mut rows = st.query(rusqlite::params_from_iter(args.iter())).map_err(err)?;
        let hasher = RandomState::new();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(r) = rows.next().map_err(err)?
        {
            let text = |i: usize| r.get_ref(i).and_then(|v| v.as_str().map_err(Into::into)).map_err(err);
            let (conn, statement) = (text(2)?, text(3)?);
            if !seen.insert(hasher.hash_one((conn, statement))) {
                continue;
            }
            let error = r.get_ref(6).and_then(|v| v.as_str_or_null().map_err(Into::into)).map_err(err)?;
            let run = HistoryRun {
                id: r.get(0).map_err(err)?,
                time: UNIX_EPOCH + Duration::from_millis(r.get::<_, i64>(1).map_err(err)?.max(0) as u64),
                connection: conn.to_string(),
                duration: Duration::from_millis(r.get::<_, i64>(4).map_err(err)?.max(0) as u64),
                rows: r.get::<_, i64>(5).map_err(err)?.max(0) as u64,
                failed: error.is_some(),
                source: Source::parse(text(7)?),
                range: range_of(r.get_ref(8).map_err(err)?.as_str_or_null().ok().flatten(), r.get_ref(9).map_err(err)?.as_str_or_null().ok().flatten()),
            };
            out.push(make(run, statement, error));
        }
        Ok(out)
    }

    /// The number of entries, for tests and the settings page.
    pub fn len(&self) -> Result<u64, String> {
        self.conn.query_row("SELECT count(*) FROM history", [], |r| r.get::<_, i64>(0)).map(|n| n as u64).map_err(err)
    }

    pub fn is_empty(&self) -> Result<bool, String> {
        self.len().map(|n| n == 0)
    }
}

/// The time range an entry keeps, from its two columns: none without the range as chosen, and
/// none sent for one that cannot be read.
fn range_of(chosen: Option<&str>, sent: Option<&str>) -> Option<RunRange> {
    let chosen = TimeRange::parse(chosen?)?;
    Some(RunRange { chosen, sent: sent.and_then(AbsoluteRange::parse) })
}

/// A run that ended, for [`Recorder::record`].
pub(crate) struct Ran<'a> {
    pub connection: String,
    pub dialect: Engine,
    pub sql: &'a str,
    /// When it started.
    pub time: SystemTime,
    pub summary: &'a Summary,
    pub source: Source,
    /// Its time range (Azure Monitor Logs).
    pub range: Option<RunRange>,
}

/// The core thread's handle on the history file. A file that could not be opened is opened again
/// at the next record, so that one held too long by another handle, or whose folder was missing,
/// keeps the runs from the moment it opens.
pub(crate) struct Recorder {
    /// The file and its limits; `None` records nothing.
    path: Option<PathBuf>,
    limits: HistoryLimits,
    /// The open file, `None` while it could not be opened.
    open: Option<History>,
}

impl Recorder {
    /// Opens the file at `path`; also says why it could not be opened, which is told once.
    pub(crate) fn open(path: Option<PathBuf>, limits: HistoryLimits) -> (Recorder, Option<String>) {
        let (open, error) = match &path {
            Some(p) => match History::open(p, limits) {
                Ok(h) => (Some(h), None),
                Err(e) => (None, Some(e)),
            },
            None => (None, None),
        };
        (Recorder { path, limits, open }, error)
    }

    /// The file to record in, opened again if it could not be before. Another failure says
    /// nothing: it was told at start.
    fn history(&mut self) -> Option<&mut History> {
        if self.open.is_none()
            && let Some(p) = &self.path
        {
            self.open = History::open(p, self.limits).ok();
        }
        self.open.as_mut()
    }

    /// Records a run, and says whether it is there now: the app asks before it closes a tab with
    /// text that is not. The file masks its secrets ([`History::record`]).
    pub(crate) fn record(&mut self, run: Ran<'_>) -> bool {
        let Some(h) = self.history() else { return false };
        h.record(&NewHistoryEntry {
            time: run.time,
            connection: run.connection,
            dialect: run.dialect,
            sql: run.sql.to_string(),
            duration: run.summary.elapsed,
            rows: run.summary.rows.max(run.summary.rows_affected.unwrap_or(0)),
            error: run.summary.error.as_ref().map(ToString::to_string),
            source: run.source,
            range: run.range,
        })
        .is_ok()
    }

    /// Records SQL of the client's the user rejected, so the history shows what was asked.
    pub(crate) fn rejected(&mut self, connection: String, dialect: Engine, sql: &str) {
        if let Some(h) = self.history() {
            let _ = h.record(&NewHistoryEntry {
                time: SystemTime::now(),
                connection,
                dialect,
                sql: sql.to_string(),
                duration: Duration::ZERO,
                rows: 0,
                error: None,
                source: Source::McpRejected,
                range: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(conn: &str, sql: &str, age: Duration) -> NewHistoryEntry {
        NewHistoryEntry {
            time: SystemTime::now() - age,
            connection: conn.to_string(),
            dialect: Engine::Sqlite,
            sql: sql.to_string(),
            duration: Duration::from_millis(12),
            rows: 3,
            error: None,
            source: Source::User,
            range: None,
        }
    }

    /// A query of Azure Monitor Logs keeps its time range as chosen and as sent; a SQL run has
    /// none, and a file from before the range was kept gets its columns, its runs without one.
    #[test]
    fn kql_runs_keep_their_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(&format!(
            "{OLD_TABLE} INSERT INTO history (time, connection, sql, duration_ms, rows) VALUES (strftime('%s','now') * 1000, 'a', 'SELECT 1', 1, 1);"
        ))
        .unwrap();
        drop(c);
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        let chosen = TimeRange::parse("P1D").unwrap();
        let sent = AbsoluteRange::parse("2026-12-02T10:00:00Z/2026-12-03T10:00:00Z");
        let ran = RunRange { chosen, sent };
        let kql = |sql: &str, range| NewHistoryEntry { dialect: Engine::AzureLogs, range, ..entry("ai", sql, Duration::ZERO) };
        h.record(&kql("AppRequests | take 5", Some(ran))).unwrap();
        h.record(&kql("print 1", Some(RunRange { chosen: TimeRange::Query, sent: None }))).unwrap();
        let all = h.search("", None, 10).unwrap();
        let ranges: Vec<(&str, Option<RunRange>)> = all.iter().map(|e| (e.sql.as_str(), e.range)).collect();
        assert_eq!(ranges, [("print 1", Some(RunRange { chosen: TimeRange::Query, sent: None })), ("AppRequests | take 5", Some(ran)), ("SELECT 1", None)]);
        let recent = h.recent(Some("ai"), 10, str::to_string).unwrap();
        assert_eq!(recent.iter().map(|(r, _)| r.range).collect::<Vec<_>>(), [Some(RunRange { chosen: TimeRange::Query, sent: None }), Some(ran)]);
    }

    /// A file from before the source was kept gets the column, its rows counted as the user's;
    /// MCP runs keep theirs.
    #[test]
    fn old_files_get_the_source_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE history (id INTEGER PRIMARY KEY, time INTEGER NOT NULL, connection TEXT NOT NULL, sql TEXT NOT NULL, \
             duration_ms INTEGER NOT NULL, rows INTEGER NOT NULL, error TEXT);
             INSERT INTO history (time, connection, sql, duration_ms, rows) VALUES (strftime('%s','now') * 1000, 'a', 'SELECT 1', 1, 1);",
        )
        .unwrap();
        drop(old);
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        assert_eq!(h.search("", None, 10).unwrap()[0].source, Source::User);
        h.record(&NewHistoryEntry { source: Source::McpRejected, ..entry("a", "SELECT 2", Duration::ZERO) }).unwrap();
        drop(h);
        let h = History::open(&path, HistoryLimits::default()).unwrap();
        let all = h.search("", None, 10).unwrap();
        assert_eq!(all.iter().map(|e| e.source).collect::<Vec<_>>(), [Source::McpRejected, Source::User]);
        for s in [Source::User, Source::McpApproved, Source::McpEdited, Source::McpGranted, Source::McpRejected] {
            assert_eq!(Source::parse(s.key()), s);
        }
    }

    /// The table as it was before the source was kept.
    const OLD_TABLE: &str = "CREATE TABLE history (id INTEGER PRIMARY KEY, time INTEGER NOT NULL, connection TEXT NOT NULL, \
                             sql TEXT NOT NULL, duration_ms INTEGER NOT NULL, rows INTEGER NOT NULL, error TEXT);
                             CREATE INDEX history_connection ON history (connection, id);";

    /// Opens `path` from `n` threads at once and returns what each open gave. `held` is a
    /// connection in a write transaction, committed 100 ms after the threads have started, so
    /// that they all reach the file while it is held.
    fn open_together(path: &Path, n: usize, held: Option<Connection>) -> Vec<Result<(), String>> {
        let start = std::sync::Arc::new(std::sync::Barrier::new(n + 1));
        let threads: Vec<_> = (0..n)
            .map(|_| {
                let (path, start) = (path.to_path_buf(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    History::open(&path, HistoryLimits::default()).map(drop)
                })
            })
            .collect();
        start.wait();
        if let Some(c) = held {
            std::thread::sleep(Duration::from_millis(100));
            c.execute_batch("COMMIT").unwrap();
        }
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    }

    /// How many columns named `source` the file's history table has.
    fn source_columns(path: &Path) -> i64 {
        let c = Connection::open(path).unwrap();
        c.query_row("SELECT count(*) FROM pragma_table_info('history') WHERE name = 'source'", [], |r| r.get(0)).unwrap()
    }

    /// Handles opened at the same time (the engine's and the sidebar's at start, or a second
    /// instance) take turns setting the file up: none fails on a column another one has just
    /// added, whether the file is new or from before the source was kept.
    #[test]
    fn concurrent_opens_set_up_the_file_once() {
        let dir = tempfile::tempdir().unwrap();
        for trial in 0..10 {
            // A file from before the source was kept, held by a writer while the handles open:
            // they all reach it before any of them can change it.
            let path = dir.path().join(format!("old-{trial}.db"));
            let old = Connection::open(&path).unwrap();
            old.execute_batch(&format!(
                "PRAGMA journal_mode = WAL; {OLD_TABLE}
                 INSERT INTO history (time, connection, sql, duration_ms, rows) VALUES (strftime('%s','now') * 1000, 'a', 'SELECT 1', 1, 1);
                 BEGIN IMMEDIATE;"
            ))
            .unwrap();
            for r in open_together(&path, 2, Some(old)) {
                assert_eq!(r, Ok(()), "old file, trial {trial}");
            }
            assert_eq!(source_columns(&path), 1);
            let h = History::open(&path, HistoryLimits::default()).unwrap();
            assert_eq!(h.search("", None, 10).unwrap().iter().map(|e| (e.sql.as_str(), e.source)).collect::<Vec<_>>(), [("SELECT 1", Source::User)]);

            // A new file.
            let path = dir.path().join(format!("new-{trial}.db"));
            for r in open_together(&path, 4, None) {
                assert_eq!(r, Ok(()), "new file, trial {trial}");
            }
            assert_eq!(source_columns(&path), 1);
            let mut h = History::open(&path, HistoryLimits::default()).unwrap();
            h.record(&entry("a", "SELECT 2", Duration::ZERO)).unwrap();
            assert_eq!(h.len().unwrap(), 1);
        }
    }

    #[test]
    fn records_searches_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("history.db");
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        if let Some(m) = kvero_platform::paths::mode(&path) {
            assert_eq!(m, 0o600);
        }
        h.record(&entry("a", "SELECT * FROM orders", Duration::ZERO)).unwrap();
        h.record(&entry("b", "select id from Orders where x = '50%'", Duration::ZERO)).unwrap();
        h.record(&entry("a", "SELECT * FROM customers", Duration::ZERO)).unwrap();
        h.record(&entry("a", "SELECT * FROM orders", Duration::ZERO)).unwrap();

        let all = h.search("orders", None, 10).unwrap();
        assert_eq!(all.len(), 2, "the repeated statement shows once: {all:?}");
        assert_eq!(all[0].sql, "SELECT * FROM orders");
        assert_eq!(all[0].rows, 3);
        assert_eq!(h.search("orders", Some("b"), 10).unwrap().len(), 1);
        assert_eq!(h.search("from orders", Some("a"), 10).unwrap().len(), 1);
        assert_eq!(h.search("50%", None, 10).unwrap().len(), 1);
        assert_eq!(h.search("5_%", None, 10).unwrap().len(), 0, "LIKE wildcards in the query are literal");
        assert_eq!(h.search("", None, 2).unwrap().len(), 2);

        // Age: an old entry goes on open.
        h.record(&entry("a", "SELECT 'old'", Duration::from_secs(400 * 24 * 3600))).unwrap();
        drop(h);
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        assert_eq!(h.search("old", None, 10).unwrap().len(), 0);

        // Size: only the newest entries that fit stay.
        h.limits.max_bytes = 50;
        for i in 0..10 {
            h.record(&entry("a", &format!("SELECT {i:020}"), Duration::ZERO)).unwrap();
        }
        h.prune().unwrap();
        let kept = h.search("", None, 100).unwrap();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].sql, format!("SELECT {:020}", 9));

        // The sizes are bytes, the error's too: two statements of 20 characters fit in 50
        // bytes, but not in 20 characters of two bytes each, nor with an error of 15 bytes.
        h.record(&entry("a", &"ä".repeat(20), Duration::ZERO)).unwrap();
        h.record(&entry("a", &"ö".repeat(20), Duration::ZERO)).unwrap();
        h.prune().unwrap();
        assert_eq!(h.search("", None, 100).unwrap().iter().map(|e| e.sql.chars().next().unwrap()).collect::<Vec<_>>(), ['ö']);
        h.record(&entry("a", &"x".repeat(20), Duration::ZERO)).unwrap();
        h.record(&NewHistoryEntry { error: Some("e".repeat(15)), ..entry("a", &"y".repeat(20), Duration::ZERO) }).unwrap();
        h.prune().unwrap();
        assert_eq!(h.len().unwrap(), 1);
    }

    /// The recent list is the search's, newest first and each statement once, without the
    /// texts: the caller keeps what it makes of each one, and reads it whole by its id.
    #[test]
    fn recent_lists_without_the_texts_and_reads_them_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = History::open(&dir.path().join("history.db"), HistoryLimits::default()).unwrap();
        let long = format!("SELECT '{}' AS x", "a".repeat(100_000));
        h.record(&entry("a", "SELECT 1", Duration::ZERO)).unwrap();
        h.record(&entry("b", "SELECT 1", Duration::ZERO)).unwrap();
        h.record(&entry("a", &long, Duration::ZERO)).unwrap();
        h.record(&NewHistoryEntry { error: Some("no such table".into()), source: Source::McpEdited, ..entry("a", "SELECT nope", Duration::ZERO) }).unwrap();
        h.record(&entry("a", "SELECT 1", Duration::ZERO)).unwrap();

        for conn in [Some("a"), None] {
            let searched = h.search("", conn, 100).unwrap();
            let recent = h.recent(conn, 100, |sql| sql.len()).unwrap();
            assert_eq!(recent.len(), searched.len(), "{conn:?}");
            for ((run, len), e) in recent.iter().zip(&searched) {
                assert_eq!(
                    (run.id, run.time, &run.connection, run.duration, run.rows, run.failed, run.source),
                    (e.id, e.time, &e.connection, e.duration, e.rows, e.error.is_some(), e.source)
                );
                assert_eq!(*len, e.sql.len());
            }
        }
        let recent = h.recent(Some("a"), 100, str::to_string).unwrap();
        assert_eq!(recent.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(), ["SELECT 1", "SELECT nope", long.as_str()], "newest first, each once");
        assert!(recent[1].0.failed && recent[1].0.source == Source::McpEdited);
        assert_eq!(h.recent(None, 2, |_| ()).unwrap().len(), 2, "the limit");
        assert_eq!(h.recent(None, 100, |_| ()).unwrap().len(), 4, "SELECT 1 on b is another statement");

        let ids: Vec<i64> = recent.iter().map(|(r, _)| r.id).collect();
        assert_eq!(h.statement(ids[2]).unwrap().as_deref(), Some(long.as_str()));
        assert_eq!(h.statement(12345).unwrap(), None);
        let mut seen = Vec::new();
        h.statements(&[ids[2], 12345, ids[0], ids[1]], |k, sql| {
            seen.push((k, sql.len()));
            seen.len() < 2
        })
        .unwrap();
        assert_eq!(seen, [(0, long.len()), (2, 8)], "a missing entry is passed over, and false stops");
    }

    /// Every hash the file at `path` keeps, whatever its entry.
    fn hashes_in(path: &Path) -> HashSet<u64> {
        let c = Connection::open(path).unwrap();
        let mut st = c.prepare("SELECT hash FROM history_text").unwrap();
        st.query_map([], |r| r.get::<_, i64>(0)).unwrap().map(|h| h.unwrap() as u64).collect()
    }

    /// B72: the file is asked by hash whether it holds a text, on any connection and however many
    /// runs came after it: the whole of a run, each of its statements and comments. The hashes
    /// go with their entries when these are pruned.
    #[test]
    fn holding_finds_the_texts_of_every_entry_by_their_hashes() {
        use kvero_core::sql::text_hash;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        h.record(&entry("b", "-- totals\nSELECT 1;\nSELECT 2;", Duration::ZERO)).unwrap();
        for i in 0..3000 {
            h.record(&entry("a", &format!("SELECT {i} AS n"), Duration::ZERO)).unwrap();
        }
        let asked: Vec<u64> = ["-- totals\nSELECT 1;\nSELECT 2;", "SELECT 1", "SELECT 2", "-- totals", "SELECT 0 AS n", "SELECT 2999 AS n", "SELECT 3000 AS n"]
            .iter()
            .map(|t| text_hash(t))
            .collect();
        let found = h.holding(&asked).unwrap();
        assert_eq!(asked.iter().map(|a| found.contains(a)).collect::<Vec<_>>(), [true, true, true, true, true, true, false]);
        assert!(h.unhashed("a", 10).unwrap().is_empty(), "a new file has no entries without hashes");

        // Pruned by size: the oldest entries go, and their hashes with them.
        h.limits.max_bytes = 20;
        h.prune().unwrap();
        assert_eq!(h.len().unwrap(), 1);
        assert_eq!(h.holding(&asked).unwrap(), HashSet::from([asked[5]]));
        assert_eq!(hashes_in(&path), HashSet::from([asked[5]]));
        // Pruned by age.
        h.record(&entry("a", "SELECT 'old'", Duration::from_secs(400 * 24 * 3600))).unwrap();
        assert!(h.holding(&[text_hash("SELECT 'old'")]).unwrap().contains(&text_hash("SELECT 'old'")));
        h.prune().unwrap();
        assert_eq!(hashes_in(&path), HashSet::from([asked[5]]));
    }

    /// A file from before the hashes were kept gets their table. Its entries have none, and are
    /// read whole for the close instead ([`History::unhashed`]) until they are pruned; entries
    /// recorded since have them. A hash whose entry is gone, or whose id now belongs to another
    /// run (an older version of the app pruned and recorded), counts for nothing.
    #[test]
    fn old_files_get_the_hashes_from_then_on() {
        use kvero_core::sql::text_hash;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(&format!(
            "{OLD_TABLE}
             ALTER TABLE history ADD COLUMN source TEXT NOT NULL DEFAULT 'user';
             INSERT INTO history (time, connection, sql, duration_ms, rows) VALUES (strftime('%s','now') * 1000, 'a', 'SELECT ''before''', 1, 1);
             INSERT INTO history (time, connection, sql, duration_ms, rows) VALUES (strftime('%s','now') * 1000, 'b', 'SELECT ''on b''', 1, 1);"
        ))
        .unwrap();
        drop(old);
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        h.record(&entry("a", "SELECT 'after'", Duration::ZERO)).unwrap();
        let asked = [text_hash("SELECT 'before'"), text_hash("SELECT 'after'")];
        assert_eq!(h.holding(&asked).unwrap(), HashSet::from([asked[1]]));
        assert_eq!(h.unhashed("a", 10).unwrap(), ["SELECT 'before'"]);
        assert_eq!(h.unhashed("b", 10).unwrap(), ["SELECT 'on b'"]);
        drop(h);
        // Opened again: the note of which entries came before stays.
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        assert_eq!(h.unhashed("a", 10).unwrap(), ["SELECT 'before'"]);
        h.limits.max_bytes = 16;
        h.prune().unwrap();
        assert!(h.unhashed("a", 10).unwrap().is_empty() && h.unhashed("b", 10).unwrap().is_empty(), "pruned");
        assert_eq!(h.holding(&asked).unwrap(), HashSet::from([asked[1]]));

        // An older version of the app prunes the entry and records another run under its id.
        let c = Connection::open(&path).unwrap();
        c.execute_batch(
            "DELETE FROM history; INSERT INTO history (id, time, connection, sql, duration_ms, rows) VALUES (3, 5, 'a', 'SELECT ''other''', 1, 1);",
        )
        .unwrap();
        assert!(h.holding(&asked).unwrap().is_empty(), "the hash's entry is gone");
    }

    /// Whoever records, the file never holds a password: `History::record` masks it in the SQL
    /// and in an error that quotes it, as the core thread's records always did, and hashes the
    /// masked text. Before, it wrote what it was given. The secret here is made up.
    #[test]
    fn every_record_masks_its_secrets() {
        use kvero_core::sql::text_hash;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        let secret = "not-a-real-secret";
        let typed = format!("ALTER LOGIN bob WITH PASSWORD = '{secret}'");
        let error = format!("Incorrect syntax near '{secret}'.");
        let id = h.record(&NewHistoryEntry { dialect: Engine::Mssql, error: Some(error), ..entry("a", &typed, Duration::ZERO) }).unwrap();
        let kept = h.search("", None, 1).unwrap().remove(0);
        assert_eq!(kept.id, id);
        let leaked = |t: &str| t.contains(secret);
        assert!(!leaked(&kept.sql) && !kept.error.as_deref().is_some_and(leaked), "the secret was written");
        assert_eq!(kept.sql, "ALTER LOGIN bob WITH PASSWORD = '***'");
        assert!(!h.holding(&[text_hash(&typed)]).unwrap().contains(&text_hash(&typed)), "the typed text's hash was written");
    }

    /// A password the history masked is hashed masked, as the file holds it: no hash in the file
    /// is of a text with the password, and the statement as it was typed is not held.
    #[test]
    fn masked_statements_are_hashed_as_masked() {
        use kvero_core::sql::text_hash;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let (mut rec, error) = Recorder::open(Some(path.clone()), HistoryLimits::default());
        assert_eq!(error, None);
        let typed = "SELECT 1;\nALTER USER bob PASSWORD 'hunter2';";
        let ran = Ran {
            connection: "a".into(),
            dialect: Engine::Postgres,
            sql: typed,
            time: SystemTime::now(),
            summary: &Summary::default(),
            source: Source::User,
            range: None,
        };
        assert!(rec.record(ran));
        let h = History::open(&path, HistoryLimits::default()).unwrap();
        let kept = h.search("", None, 1).unwrap().remove(0).sql;
        assert!(!kept.contains("hunter2"), "{kept}");
        assert_eq!(hashes_in(&path), kept_hashes(Engine::Postgres, &kept).into_iter().collect());
        let found = h.holding(&kept_hashes(Engine::Postgres, typed)).unwrap();
        assert!(found.contains(&text_hash("SELECT 1")), "the statement without a secret is held");
        assert!(!found.contains(&text_hash(typed)) && !found.contains(&text_hash("ALTER USER bob PASSWORD 'hunter2'")));
    }

    /// B95: a run larger than the size limit is not recorded: no prune could keep it, and one
    /// that did after writing it removed every other entry with it. It was written and counted
    /// as recorded, and the prune after every 200th record removed it and the whole history in
    /// the same call. The entries before it stay, and a run that fits is recorded as before.
    #[test]
    fn a_run_larger_than_the_history_keeps_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let limits = HistoryLimits { max_bytes: 1000, ..HistoryLimits::default() };
        let mut h = History::open(&dir.path().join("history.db"), limits).unwrap();
        let big = format!("SELECT '{}'", "x".repeat(2000));
        assert!(h.record(&entry("a", &big, Duration::ZERO)).is_err(), "the first record");
        assert_eq!(h.len().unwrap(), 0);
        for i in 0..199 {
            h.record(&entry("a", &format!("SELECT {i}"), Duration::ZERO)).unwrap();
        }
        assert!(h.record(&entry("a", &big, Duration::ZERO)).is_err(), "the 200th record, which prunes");
        assert_eq!(h.len().unwrap(), 199, "the history is as it was");
        let error = NewHistoryEntry { error: Some("e".repeat(995)), ..entry("a", "SELECT 1", Duration::ZERO) };
        assert!(h.record(&error).is_err(), "the error counts too");
        let id = h.record(&entry("a", &"y".repeat(1000), Duration::ZERO)).unwrap();
        assert_eq!(h.statement(id).unwrap().as_deref(), Some("y".repeat(1000).as_str()), "a run of the limit fits");
    }
}
