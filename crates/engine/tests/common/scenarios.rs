//! Scenarios every engine goes through in the same way: paging, the memory budget and the paused
//! timeout, cancel and reconnect, the staged test with its TLS modes, the cancel of a paused
//! result, a cancel or an error while rows stream, and a big paused result through SSH. Each
//! scenario takes a [`Target`], which knows how its engine writes the SQL the scenario needs and
//! how to ask its server what a query is doing, so the drivers are held to one standard and their
//! tests cannot drift apart. What only one engine has stays in that engine's own test file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{CertificateProblem, Engine as Kind, MessageLevel, Obstacle, Stage};
use kvero_core::result::ResultState;
use kvero_core::schema::SchemaRequest;
use kvero_engine::{Answer, Command, Delivery, EngineOptions, Event, HostKeyDecision, PromptKind, RunEvent, Split, TabEvent, TabId, TabState, TxState};

use super::{
    Harness, MSSQL_PASSWORD, MY_PASSWORD, Other, PG_PASSWORD, Rig, done_summary, engine, engine_in, paused, paused_result_holds_nothing_up, reconnect_warning,
    rows_for, run_done, seen_rows, stored, tab_state, test_steps, tx_state,
};

const T: Duration = Duration::from_secs(30);

/// The engine a [`Target`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// PostgreSQL server `pg` of the rig.
    Postgres(usize),
    Mssql,
    /// A MySQL or MariaDB server of the rig.
    Mysql(Other),
    /// A SQLite file, without a server or SSH.
    Sqlite,
}

/// An engine under test: where its server is and how the scenarios talk to it.
pub struct Target<'a> {
    pub flavor: Flavor,
    /// The rig the server runs in; `None` for SQLite.
    pub rig: Option<&'a Rig>,
    /// The folder the scenarios' engines keep their files in.
    dir: PathBuf,
    /// The SQLite file of a SQLite target.
    file: Option<PathBuf>,
}

impl<'a> Target<'a> {
    pub fn postgres(rig: &'a Rig, pg: usize) -> Target<'a> {
        Target { flavor: Flavor::Postgres(pg), rig: Some(rig), dir: rig.dir.path().to_path_buf(), file: None }
    }

    pub fn mssql(rig: &'a Rig) -> Target<'a> {
        Target { flavor: Flavor::Mssql, rig: Some(rig), dir: rig.dir.path().to_path_buf(), file: None }
    }

    /// A MySQL or MariaDB server of the rig, with the table [`Target::big`] reads.
    pub fn mysql(rig: &'a Rig, o: Other) -> Target<'a> {
        assert!(o != Other::Mssql, "a MySQL or MariaDB server");
        make_nums(rig, o);
        Target { flavor: Flavor::Mysql(o), rig: Some(rig), dir: rig.dir.path().to_path_buf(), file: None }
    }

    /// A SQLite file in `dir`; empty, which SQLite takes for a database without tables.
    pub fn sqlite(dir: &Path) -> Target<'static> {
        let file = dir.join("target.sqlite");
        std::fs::write(&file, b"").unwrap();
        Target { flavor: Flavor::Sqlite, rig: None, dir: dir.to_path_buf(), file: Some(file) }
    }

    /// The engine's name, for the messages of failed assertions.
    pub fn name(&self) -> &'static str {
        match self.flavor {
            Flavor::Postgres(_) => "PostgreSQL",
            Flavor::Mssql => "SQL Server",
            Flavor::Mysql(o) if o.is_mariadb() => "MariaDB",
            Flavor::Mysql(_) => "MySQL",
            Flavor::Sqlite => "SQLite",
        }
    }

    /// The database password of the rig's test account.
    pub fn password(&self) -> &'static str {
        match self.flavor {
            Flavor::Postgres(_) => PG_PASSWORD,
            Flavor::Mssql => MSSQL_PASSWORD,
            Flavor::Mysql(_) => MY_PASSWORD,
            Flavor::Sqlite => "unused",
        }
    }

    /// A connection through the rig's sshd, as `localhost:<port>` seen from there; `None` without
    /// a rig.
    pub fn ssh(&self, id: &str) -> Option<Connection> {
        let rig = self.rig?;
        Some(match self.flavor {
            Flavor::Postgres(pg) => rig.connection(id, pg),
            Flavor::Mssql => rig.other_connection(id, Other::Mssql),
            Flavor::Mysql(o) => rig.other_connection(id, o),
            Flavor::Sqlite => unreachable!("SQLite has no rig"),
        })
    }

    /// A connection without SSH: through the port the rig published, or to the SQLite file.
    pub fn direct(&self, id: &str) -> Connection {
        match (self.flavor, self.rig) {
            (Flavor::Postgres(pg), Some(rig)) => rig.direct(id, pg),
            (Flavor::Mssql, Some(rig)) => rig.other_direct(id, Other::Mssql),
            (Flavor::Mysql(o), Some(rig)) => rig.other_direct(id, o),
            _ => {
                let mut c = Connection::new(Kind::Sqlite);
                c.id = id.into();
                c.name = format!("file {id}");
                c.database = Some(self.file.as_ref().expect("a SQLite file").display().to_string());
                c
            }
        }
    }

    /// The connection a scenario uses when it needs only one: through SSH where there is a rig.
    pub fn main(&self, id: &str) -> Connection {
        self.ssh(id).unwrap_or_else(|| self.direct(id))
    }

    /// An engine with `conns`, their password stored, and the SSH profile of the rig.
    pub fn harness(&self, conns: Vec<Connection>, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
        let pw = self.password();
        let ids: Vec<(String, &str)> = conns.iter().map(|c| (c.id.clone(), pw)).collect();
        let secrets = stored(&ids.iter().map(|(id, pw)| (id.as_str(), *pw)).collect::<Vec<_>>());
        let tweak = |o: &mut EngineOptions| {
            o.secrets = secrets;
            tweak(o);
        };
        match self.rig {
            Some(rig) => engine(rig, conns, pw, tweak),
            None => engine_in(&self.dir, conns, Vec::new(), pw, tweak),
        }
    }

    /// A query of `n` rows of about 100 bytes each, numbered from 1 in the first column, in order.
    pub fn big(&self, n: u64) -> String {
        match self.flavor {
            Flavor::Postgres(_) => format!("SELECT g, repeat('x', 100) AS pad FROM generate_series(1, {n}) g"),
            Flavor::Mssql => format!(
                "SELECT TOP ({n}) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g, REPLICATE('x', 100) AS pad \
                 FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c"
            ),
            Flavor::Mysql(_) => format!("SELECT a.n * 2000 + b.n + 1 AS g, REPEAT('x', 100) AS pad FROM nums a CROSS JOIN nums b ORDER BY a.n, b.n LIMIT {n}"),
            Flavor::Sqlite => format!(
                "WITH RECURSIVE c(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM c WHERE g < {n}) \
                 SELECT g, substr(hex(zeroblob(50)), 1, 100) AS pad FROM c"
            ),
        }
    }

    /// A query of one column that sends the rows 1 to `n`, in order, and then fails on the next
    /// one with an error of its own (no cancel): a division by zero, or an integer overflow in
    /// SQLite, MySQL and MariaDB (which answer a division by zero with NULL).
    pub fn fails_after(&self, n: u64) -> String {
        match self.flavor {
            Flavor::Postgres(_) => {
                format!("SELECT CASE WHEN g <= {n} THEN g ELSE 1 / (g - g) END AS g FROM generate_series(1, {n} + 1) g")
            }
            Flavor::Mssql => format!(
                "SELECT CASE WHEN g <= {n} THEN g ELSE 1 / (g - g) END AS g FROM (SELECT TOP ({n} + 1) \
                 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g FROM sys.all_columns a CROSS JOIN sys.all_columns b) x"
            ),
            Flavor::Mysql(_) => format!(
                "WITH RECURSIVE c(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM c WHERE g <= {n}) \
                 SELECT CASE WHEN g <= {n} THEN g ELSE ~0 + g END AS g FROM c"
            ),
            Flavor::Sqlite => format!(
                "WITH RECURSIVE c(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM c WHERE g <= {n}) \
                 SELECT CASE WHEN g <= {n} THEN g ELSE abs(-9223372036854775807 - 1) END AS g FROM c"
            ),
        }
    }

    /// The text by which the server's view of its queries finds [`Target::big`]`(n)`.
    pub fn needle(&self, n: u64) -> String {
        match self.flavor {
            Flavor::Postgres(_) => format!("generate_series(1, {n})"),
            Flavor::Mssql => format!("TOP ({n})"),
            Flavor::Mysql(_) => format!("LIMIT {n}"),
            Flavor::Sqlite => format!("g < {n}"),
        }
    }

    /// A statement that waits `secs` seconds on the server.
    pub fn sleep(&self, secs: u32) -> String {
        match self.flavor {
            Flavor::Postgres(_) => format!("SELECT pg_sleep({secs})"),
            Flavor::Mssql => format!("WAITFOR DELAY '00:00:{secs:02}'"),
            Flavor::Mysql(_) => format!("SELECT SLEEP({secs})"),
            Flavor::Sqlite => unreachable!("SQLite cannot sleep"),
        }
    }

    /// A statement that keeps the server working, not waiting, until it is cancelled.
    pub fn busy(&self) -> String {
        match self.flavor {
            Flavor::Postgres(_) => "SELECT count(*) FROM generate_series(1, 100000) a, generate_series(1, 100000) b WHERE a + b < 0".into(),
            Flavor::Mssql => "SELECT count_big(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c \
                              WHERE a.column_id + b.column_id + c.column_id < 0"
                .into(),
            Flavor::Mysql(_) => "SELECT count(*) FROM nums a, nums b, nums c WHERE a.n + b.n + c.n = -1".into(),
            Flavor::Sqlite => "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c".into(),
        }
    }

    /// A query of about a second that answers the one row `0, <tag>`. A cancel meant for an
    /// earlier query that hits this one shows: as an error, a cancelled run, or (MySQL's `SLEEP`)
    /// a 1 for the interrupted sleep.
    pub fn slow_then(&self, tag: &str) -> String {
        match self.flavor {
            Flavor::Postgres(_) => format!("SELECT 0 AS slept, '{tag}' AS tag FROM pg_sleep(1)"),
            Flavor::Mssql => format!("WAITFOR DELAY '00:00:01'; SELECT 0 AS slept, '{tag}' AS tag"),
            Flavor::Mysql(_) => format!("SELECT SLEEP(1) AS slept, '{tag}' AS tag"),
            Flavor::Sqlite => format!(
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000) \
                 SELECT count(*) - 1000000 AS slept, '{tag}' AS tag FROM c"
            ),
        }
    }

    /// The statement that opens a transaction.
    pub fn begin(&self) -> &'static str {
        match self.flavor {
            Flavor::Postgres(_) | Flavor::Sqlite => "BEGIN",
            Flavor::Mssql => "BEGIN TRANSACTION",
            Flavor::Mysql(_) => "START TRANSACTION",
        }
    }

    /// A temporary table's name as SQL writes it.
    pub fn temp(&self, name: &str) -> String {
        if self.flavor == Flavor::Mssql { format!("#{name}") } else { name.to_string() }
    }

    /// Creates the temporary table `name` with a column `x` holding one row, 7.
    pub fn create_temp(&self, name: &str) -> String {
        let t = self.temp(name);
        match self.flavor {
            Flavor::Postgres(_) | Flavor::Sqlite => format!("CREATE TEMP TABLE {t} (x int); INSERT INTO {t} VALUES (7)"),
            Flavor::Mssql => format!("CREATE TABLE {t} (x int); INSERT INTO {t} VALUES (7)"),
            Flavor::Mysql(_) => format!("CREATE TEMPORARY TABLE {t} (x int); INSERT INTO {t} VALUES (7)"),
        }
    }

    /// The error code for a table that does not exist.
    pub fn missing_table_code(&self) -> &'static str {
        match self.flavor {
            Flavor::Postgres(_) => "42P01",
            Flavor::Mssql => "208",
            Flavor::Mysql(_) => "42S02",
            Flavor::Sqlite => unreachable!("SQLite errors have no code"),
        }
    }

    /// The query that tells the session's id on the server.
    pub fn session_id(&self) -> &'static str {
        match self.flavor {
            Flavor::Postgres(_) => "SELECT pg_backend_pid()",
            Flavor::Mssql => "SELECT @@SPID",
            Flavor::Mysql(_) => "SELECT CONNECTION_ID()",
            Flavor::Sqlite => unreachable!("SQLite has no server session"),
        }
    }

    /// Ends the session `id` from the server's side, as an administrator would.
    pub fn kill(&self, id: &str) {
        let rig = self.rig.expect("a server");
        match self.flavor {
            Flavor::Postgres(pg) => {
                rig.psql(pg, &format!("SELECT pg_terminate_backend({id})"));
            }
            Flavor::Mssql => {
                rig.sqlcmd(&format!("KILL {id}"));
            }
            Flavor::Mysql(o) => {
                rig.mysql(o, &format!("KILL {id}"));
            }
            Flavor::Sqlite => unreachable!("SQLite has no server session"),
        }
    }

    /// Three statements, the second of which waits 3 seconds: a session dropped while it waits
    /// shows whether the third still runs.
    pub fn batch_with_sleep(&self) -> String {
        match self.flavor {
            Flavor::Mssql => "SELECT 1\nGO\nWAITFOR DELAY '00:00:03'\nGO\nSELECT 3".into(),
            _ => format!("SELECT 1; {}; SELECT 3", self.sleep(3)),
        }
    }

    /// What the server says the query holding `needle` waits for, and whether that is the client
    /// reading; `None` where there is no server to ask.
    pub fn server_wait(&self, needle: &str) -> Option<(String, bool)> {
        let rig = self.rig?;
        Some(match self.flavor {
            Flavor::Postgres(pg) => {
                let s = rig.psql(
                    pg,
                    &format!(
                        "SELECT coalesce(wait_event, state) FROM pg_stat_activity \
                         WHERE query LIKE '%{needle}%' AND pid <> pg_backend_pid()"
                    ),
                );
                let client = s == "ClientWrite";
                (s, client)
            }
            Flavor::Mssql => {
                let s = rig.sqlcmd(&format!(
                    "SELECT r.wait_type FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t \
                     WHERE t.text LIKE '%{needle}%' AND r.session_id <> @@SPID"
                ));
                let client = s.trim() == "ASYNC_NETWORK_IO";
                (s, client)
            }
            Flavor::Mysql(o) => {
                let s = rig.mysql(o, &format!("SELECT STATE FROM information_schema.PROCESSLIST WHERE INFO LIKE '%{needle}%' AND ID <> CONNECTION_ID()"));
                let client = s.contains("writing to net") || s.contains("Sending to client") || s.contains("Writing to net");
                (s, client)
            }
            Flavor::Sqlite => unreachable!("SQLite has no rig"),
        })
    }

    /// How many of the server's sessions other than the asking one run (or last ran) a query
    /// holding `needle`; `None` where there is no server to ask.
    pub fn running(&self, needle: &str) -> Option<u64> {
        let rig = self.rig?;
        let n = match self.flavor {
            Flavor::Postgres(pg) => rig.psql(pg, &format!("SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%{needle}%' AND pid <> pg_backend_pid()")),
            Flavor::Mssql => rig.sqlcmd(&format!(
                "SELECT count(*) FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t \
                 WHERE t.text LIKE '%{needle}%' AND r.session_id <> @@SPID"
            )),
            Flavor::Mysql(o) => {
                rig.mysql(o, &format!("SELECT count(*) FROM information_schema.PROCESSLIST WHERE INFO LIKE '%{needle}%' AND ID <> CONNECTION_ID()"))
            }
            Flavor::Sqlite => unreachable!("SQLite has no rig"),
        };
        Some(n.trim().parse().unwrap_or_else(|_| panic!("a count: {n:?}")))
    }
}

/// A table `nums` with 0..2000, which [`Target::big`] cross joins for big MySQL results.
pub fn make_nums(rig: &Rig, o: Other) {
    let depth = if o.is_mariadb() { "max_recursive_iterations" } else { "cte_max_recursion_depth" };
    rig.mysql(
        o,
        &format!(
            "SET SESSION {depth} = 5000; CREATE TABLE IF NOT EXISTS nums (n int PRIMARY KEY);
             INSERT IGNORE INTO nums WITH RECURSIVE s (n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM s WHERE n < 1999) SELECT n FROM s;"
        ),
    );
}

/// Runs `sql` in `tab`, waits until it runs, cancels it and checks the cancel is quick and clean.
fn cancel_running(t: &Target, h: &mut Harness, tab: TabId, sql: &str) {
    h.seen.clear();
    let t0 = Instant::now();
    h.send_run(tab, sql.to_string());
    h.wait_for(T, |e| tab_state(e, tab, TabState::Running));
    std::thread::sleep(Duration::from_millis(700));
    h.send(Command::Cancel { tab });
    let o = h.collect(tab, false, T);
    assert!(o.summary.cancelled && o.summary.error.is_none(), "{}: {sql}: {:?}", t.name(), o.summary);
    assert!(t0.elapsed() < Duration::from_secs(10), "{}: {sql} cancelled in {:?}", t.name(), t0.elapsed());
}

/// Paging, through SSH and directly: the first page is about 1,000 rows, nothing more arrives
/// while the result is paused, and the server waits for the client to read (plain backpressure,
/// through the SSH channel too; see `crate::delivery`). A fetch brings one more page; cancelling
/// the paused result is quick and leaves the tab working. A paused result does not hold up
/// another tab on the same connection (behind the same SSH host) nor the schema session, and
/// pages on to its end.
pub fn paging(t: &Target) {
    let n = t.name();
    let mut conns = vec![t.direct("direct")];
    let mut routes = Vec::new();
    if let Some(c) = t.ssh("ssh") {
        conns.push(c);
        routes.push((1, "ssh", 3_000_000));
    }
    routes.push((2, "direct", 3_000_001));
    let mut h = t.harness(conns, |_| {});

    for (tab, conn, rows) in routes {
        h.open(tab, conn);
        h.seen.clear();
        h.send_run(tab, t.big(rows));
        h.wait_for(T, |e| paused(e, tab));
        let first = seen_rows(&h, tab);
        assert!((1000..=1536).contains(&first), "{n} {conn}: the first page is about 1,000 rows, got {first}");
        assert_eq!(rows_for(&mut h, Duration::from_millis(1500)), 0, "{n} {conn}: no rows while paused");
        if t.rig.is_some() {
            let needle = t.needle(rows);
            let mut state = (String::new(), false);
            for _ in 0..100 {
                state = t.server_wait(&needle).expect("a server");
                if state.1 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            assert!(state.1, "{n} {conn}: the server waits for the client to read: {:?}", state.0);
        }

        h.seen.clear();
        h.send(Command::FetchMore { tab });
        h.wait_for(T, |e| paused(e, tab));
        let more = seen_rows(&h, tab);
        assert!((1000..=1536).contains(&more), "{n} {conn}: one more page, got {more}");
        let t0 = Instant::now();
        h.send(Command::Cancel { tab });
        let done = h.wait_for(T, |e| run_done(e, tab));
        let summary = done_summary(done);
        assert!(summary.cancelled && summary.error.is_none(), "{n} {conn}: {summary:?}");
        assert!(t0.elapsed() < Duration::from_secs(10), "{n} {conn}: cancelling a paused result took {:?}", t0.elapsed());
        assert_eq!(h.run(tab, "SELECT 'after'", false).text(0, 0, 0), "after", "{n} {conn}");
    }

    // A paused result does not hold up the other sessions on the same connection, behind the
    // same SSH host, and pages on to the end.
    let (tab, conn) = if t.rig.is_some() { (1, "ssh") } else { (2, "direct") };
    h.open(3, conn);
    h.seen.clear();
    h.send_run(tab, t.big(200_000));
    h.wait_for(T, |e| paused(e, tab));
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    assert_eq!(h.run(3, "SELECT 'other tab'", false).text(0, 0, 0), "other tab", "{n}");
    assert!(t0.elapsed() < Duration::from_secs(3), "{n}: the other tab waited {:?}", t0.elapsed());
    h.send(Command::LoadSchema { connection: conn.into(), request: SchemaRequest::Databases });
    let e = h.wait_for(T, |e| matches!(e, Event::Schema { .. }));
    assert!(matches!(e, Event::Schema { result: Ok(_), .. }), "{n}: {e:?}");
    // The first pause was taken by the wait above; fetch on from there.
    h.send(Command::FetchMore { tab });
    let o = h.collect(tab, true, T);
    assert!(o.summary.error.is_none() && !o.summary.cancelled, "{n}: {:?}", o.summary);
    assert_eq!(o.sets[0].rows(), 200_000, "{n}");
    assert_eq!(o.sets[0].state(), ResultState::Complete, "{n}");
    assert_eq!(o.text(0, 199_999, 0), "200000", "{n}");
}

/// The memory budget stops a result that grows past it, and a result left paused is cancelled
/// after the paused timeout, with a warning; the tab works afterwards.
pub fn memory_budget_and_paused_timeout(t: &Target) {
    let n = t.name();
    let mut h = t.harness(vec![t.main("main")], |o| {
        o.settings.memory_budget_mb = 2;
        o.paused_timeout = Some(Duration::from_secs(2));
    });
    h.open(1, "main");
    let o = h.run(1, &t.big(1_000_000), true);
    assert!(o.summary.cancelled, "{n}: {:?}", o.summary);
    assert_eq!(o.sets[0].state(), ResultState::Truncated, "{n}");
    assert!(o.notes.iter().any(|m| m.contains("memory budget of 2 MB")), "{n}: {:?}", o.notes);
    assert!(o.sets[0].rows() < 1_000_000 && o.sets[0].bytes() < 3 * 1024 * 1024, "{n}: {} rows", o.sets[0].rows());

    let t0 = Instant::now();
    let o = h.run(1, &t.big(1_000_000), false);
    assert!(o.summary.cancelled, "{n}: {:?}", o.summary);
    assert!(t0.elapsed() >= Duration::from_secs(2) && t0.elapsed() < Duration::from_secs(15), "{n}: {:?}", t0.elapsed());
    assert!(o.messages.iter().any(|m| m.level == MessageLevel::Warning && m.text.contains("paused result was cancelled")), "{n}: {:?}", o.messages);
    assert_eq!(h.run(1, "SELECT 'still here'", false).text(0, 0, 0), "still here", "{n}");
}

/// Cancel and reconnect, through SSH and directly. A long statement, waiting or working, is
/// cancelled quickly and the session stays, with its temporary table; the schema session does
/// not queue behind it. When the server drops an idle session that has a temporary table and a
/// transaction, the next run reconnects and says once what was lost, also after a longer idle
/// time. A session dropped in the middle of a batch stops the batch there, without a retry, and
/// the next run connects again.
pub fn cancel_and_reconnect(t: &Target) {
    let n = t.name();
    let mut h = t.harness(vec![t.ssh("ssh").expect("a server behind the rig's sshd"), t.direct("direct")], |_| {});
    h.open(1, "ssh");
    h.open(2, "direct");
    let keep = t.temp("keep");
    assert_eq!(h.run(1, &t.create_temp("keep"), false).summary.error, None, "{n}");

    for sql in [t.sleep(30), t.busy()] {
        cancel_running(t, &mut h, 1, &sql);
        assert_eq!(h.run(1, &format!("SELECT x FROM {keep}"), false).text(0, 0, 0), "7", "{n}: the temp table outlives the cancel");
    }

    // The schema session does not queue behind a long query in a tab.
    h.seen.clear();
    h.send_run(1, t.sleep(8));
    h.wait_for(T, |e| tab_state(e, 1, TabState::Running));
    let t0 = Instant::now();
    h.send(Command::LoadSchema { connection: "ssh".into(), request: SchemaRequest::Databases });
    let e = h.wait_for(T, |e| matches!(e, Event::Schema { .. }));
    assert!(matches!(e, Event::Schema { result: Ok(_), .. }), "{n}: {e:?}");
    assert!(t0.elapsed() < Duration::from_secs(4), "{n}: the schema took {:?}", t0.elapsed());
    h.send(Command::Cancel { tab: 1 });
    h.collect(1, false, T);

    // The server drops the session while the tab is idle, with a temp table and a transaction
    // open: the next run notices before sending, reconnects, and says what was lost.
    for (tab, conn) in [(1, "ssh"), (2, "direct")] {
        let o = h.run(tab, &t.create_temp("gone"), false);
        assert!(o.summary.error.is_none() && reconnect_warning(&o).is_none(), "{n} {conn}: {:?} {:?}", o.summary.error, o.messages);
        h.seen.clear();
        let o = h.run(tab, t.begin(), false);
        assert!(o.summary.error.is_none() && reconnect_warning(&o).is_none(), "{n} {conn}: {:?} {:?}", o.summary.error, o.messages);
        h.wait_for(T, |e| tx_state(e, tab, TxState::Open));
        let id = h.run(tab, t.session_id(), false).text(0, 0, 0);
        t.kill(&id);
        std::thread::sleep(Duration::from_millis(500));
        h.seen.clear();
        let o = h.run(tab, "SELECT 2", false);
        assert!(o.summary.error.is_none(), "{n} {conn}: the first run after the drop reconnects: {:?}", o.summary.error);
        assert_eq!(o.text(0, 0, 0), "2", "{n} {conn}");
        let w = reconnect_warning(&o).unwrap_or_else(|| panic!("{n} {conn}: no warning about the lost session: {:?}", o.messages));
        assert!(w.text.contains("temporary tables") && w.text.contains("transaction"), "{n} {conn}: {}", w.text);
        h.wait_for(T, |e| tab_state(e, tab, TabState::Disconnected));
        h.wait_for(T, |e| matches!(e, Event::Tab { tab: t, event: TabEvent::Connected(_), .. } if *t == tab));
        h.wait_for(T, |e| tx_state(e, tab, TxState::Idle));
        let o = h.run(tab, &format!("SELECT x FROM {}", t.temp("gone")), false);
        assert_eq!(o.summary.error.and_then(|e| e.server_code()).as_deref(), Some(t.missing_table_code()), "{n} {conn}: the temp table went with the session");
        let o = h.run(tab, "SELECT 3", false);
        assert!(reconnect_warning(&o).is_none(), "{n} {conn}: said once: {:?}", o.messages);
    }

    // The same once more after a longer idle time.
    let id = h.run(1, t.session_id(), false).text(0, 0, 0);
    t.kill(&id);
    std::thread::sleep(Duration::from_secs(3));
    let o = h.run(1, "SELECT 5", false);
    assert!(o.summary.error.is_none(), "{n}: {:?}", o.summary.error);
    assert!(reconnect_warning(&o).is_some(), "{n}: {:?}", o.messages);

    // Dropped in the middle of a batch: it stops there and is not retried; the next run connects
    // again.
    let id = h.run(1, t.session_id(), false).text(0, 0, 0);
    h.seen.clear();
    h.send_run(1, t.batch_with_sleep());
    std::thread::sleep(Duration::from_millis(1500));
    t.kill(&id);
    let o = h.collect(1, false, T);
    let e = o.summary.error.clone().unwrap_or_else(|| panic!("{n}: the connection was lost: {:?}", o.summary));
    assert_eq!(e.stage, Stage::Disconnected, "{n}: {e:?}");
    assert_eq!(o.statements.len(), 2, "{n}: the third statement is not run");
    h.wait_for(T, |e| tab_state(e, 1, TabState::Disconnected));
    let o = h.run(1, "SELECT 4", false);
    assert_eq!(o.text(0, 0, 0), "4", "{n}");
    assert!(reconnect_warning(&o).is_some(), "{n}: {:?}", o.messages);
}

/// The staged connection test with each TLS mode, through SSH and directly, against `t` (a
/// server with the rig's certificate for `localhost`) and `plain` (the same engine without TLS,
/// where the engine can be run so). Then the failures each stage names: a port nothing listens
/// on, a wrong password; and a cancel over a verified TLS session.
pub fn staged_tls(t: &Target, plain: Option<&Target>) {
    use Stage::*;
    let n = t.name();
    let rig = t.rig.expect("a server behind the rig's sshd");
    let ca = rig.ca.display().to_string();
    let with = |id: &str, tls: TlsMode, ca: Option<&str>| {
        let mut c = t.ssh(id).unwrap();
        c.tls = Some(tls);
        c.tls_ca = ca.map(str::to_string);
        c
    };
    let mut h = t.harness(Vec::new(), |_| {});

    let (steps, r) = test_steps(&mut h, 1, with("a", TlsMode::Prefer, None), rig);
    assert_eq!(steps, [SshAuth, Channel, Tls, Login], "{n}: prefer: {r:?}");
    assert!(r.unwrap().tls, "{n}: prefer uses the server's TLS");
    // On SQL Server, `off` encrypts the login only.
    let (steps, r) = test_steps(&mut h, 2, with("a", TlsMode::Off, None), rig);
    assert_eq!(steps, [SshAuth, Channel, Login], "{n}: off: {r:?}");
    assert!(!r.unwrap().tls, "{n}: off");
    let (_, r) = test_steps(&mut h, 3, with("a", TlsMode::Require, None), rig);
    assert!(r.unwrap().tls, "{n}: require");
    // Verified against the CA and the name the profile gives ("localhost", as seen from the SSH
    // host), not the tunnel's end.
    let (steps, r) = test_steps(&mut h, 4, with("a", TlsMode::Verify, Some(&ca)), rig);
    assert_eq!(steps, [SshAuth, Channel, Tls, Login], "{n}: verify: {r:?}");
    assert!(r.unwrap().tls, "{n}: verify");
    let (steps, r) = test_steps(&mut h, 5, with("a", TlsMode::Verify, None), rig);
    assert_eq!(steps, [SshAuth, Channel], "{n}: verify without the CA: {r:?}");
    let e = r.unwrap_err();
    assert_eq!((e.stage, e.obstacle), (Tls, Some(Obstacle::Certificate(CertificateProblem::Untrusted))), "{n}: {e:?}");

    // Directly, the name is checked too: the certificate is for localhost, not 127.0.0.1.
    let mut direct = t.direct("d");
    direct.tls = Some(TlsMode::Verify);
    direct.tls_ca = Some(ca.clone());
    let (steps, r) = test_steps(&mut h, 6, direct.clone(), rig);
    assert_eq!(steps, [Tcp], "{n}: verify directly: {r:?}");
    let e = r.unwrap_err();
    assert!(e.stage == Tls && e.message.to_lowercase().contains("name"), "{n}: the certificate is for localhost, not 127.0.0.1: {e:?}");
    assert_eq!(e.obstacle, Some(Obstacle::Certificate(CertificateProblem::OtherName)), "{n}: {e:?}");
    direct.tls = Some(TlsMode::Prefer);
    direct.tls_ca = None;
    let (steps, r) = test_steps(&mut h, 7, direct, rig);
    assert_eq!(steps, [Tcp, Tls, Login], "{n}: prefer directly: {r:?}");
    assert!(r.unwrap().tls, "{n}: prefer directly");

    // The server without TLS.
    if let Some(p) = plain {
        let with_plain = |tls: TlsMode| {
            let mut c = p.ssh("p").unwrap();
            c.tls = Some(tls);
            c
        };
        let (_, r) = test_steps(&mut h, 8, with_plain(TlsMode::Require), rig);
        let e = r.unwrap_err();
        assert!(e.stage == Tls && e.message.contains("does not support TLS"), "{n}: require without TLS: {e:?}");
        let (steps, r) = test_steps(&mut h, 9, with_plain(TlsMode::Prefer), rig);
        assert_eq!(steps, [SshAuth, Channel, Login], "{n}: prefer without TLS: {r:?}");
        assert!(!r.unwrap().tls, "{n}: prefer without TLS");
    }

    // Nothing listens on that port behind the SSH host, nor on that one here.
    let mut wrong = t.ssh("w").unwrap();
    wrong.port = Some(5999);
    let (steps, r) = test_steps(&mut h, 10, wrong, rig);
    assert_eq!(steps, [SshAuth], "{n}: {r:?}");
    let e = r.unwrap_err();
    assert!(e.stage == Channel && e.message.contains("5999"), "{n}: {e:?}");
    assert_eq!(e.obstacle, Some(Obstacle::Refused), "{n}: {e:?}");
    let mut wrong = t.direct("w");
    wrong.port = Some(1);
    let (_, r) = test_steps(&mut h, 11, wrong, rig);
    let e = r.unwrap_err();
    assert_eq!((e.stage, e.obstacle), (Tcp, Some(Obstacle::Refused)), "{n}: {e:?}");

    // A wrong stored password is a login failure, and the password is asked again.
    let mut bad = t.ssh("bad").unwrap();
    bad.name = "wrong password".into();
    let mut h2 = engine(rig, vec![bad.clone()], t.password(), |o| o.secrets = stored(&[("bad", "wrong")]));
    h2.answer = Box::new(|k| match k {
        PromptKind::HostKey(_) => Answer::HostKey(HostKeyDecision::AcceptOnce),
        _ => Answer::Cancel,
    });
    let (_, r) = test_steps(&mut h2, 12, bad.clone(), rig);
    let e = r.unwrap_err();
    assert_eq!(e.stage, Login, "{n}: {e:?}");
    assert_eq!(e.advice(&bad), Some("Check the user and the password."), "{n}: {e:?}");
    assert_eq!(h2.asked.last().map(String::as_str), Some("database password bad retry=true"), "{n}");

    // A database the server does not have is told from a refused login by its code.
    let mut gone = t.ssh("gone").unwrap();
    gone.database = Some("no_such_database".into());
    let (_, r) = test_steps(&mut h, 13, gone.clone(), rig);
    let e = r.unwrap_err();
    assert_eq!(e.stage, Login, "{n}: {e:?}");
    assert!(e.advice(&gone).is_some_and(|a| a.starts_with("Check the database")), "{n}: {e:?}");

    // Cancel works over a verified TLS session too.
    h.send(Command::SetConfig {
        connections: vec![with("v", TlsMode::Verify, Some(&ca))],
        ssh: vec![rig.ssh_profile()],
        scripts: Vec::new(),
        settings: h.default_settings(),
        script_scopes: Vec::new(),
    });
    h.open(1, "v");
    assert_eq!(h.run(1, "SELECT 1", false).text(0, 0, 0), "1", "{n}");
    cancel_running(t, &mut h, 1, &t.sleep(30));
}

/// The cancel that gives up a paused result is for that query alone. A small result is already
/// all on its way when it pauses, so its query ends at once when given up, long before the
/// cancel has a channel (and TLS, and a login) of its own; the cancel must not hit the next
/// query, nor abort the transaction both run in. Cancel on a paused result cancels once, not
/// twice.
pub fn paused_cancel_is_isolated(t: &Target) {
    let n = t.name();
    let mut h = t.harness(vec![t.main("main")], |_| {});
    h.open(1, "main");
    assert_eq!(h.run(1, t.begin(), false).summary.error, None, "{n}");
    for i in 0..10 {
        h.seen.clear();
        h.send_run(1, t.big(1500));
        h.wait_for(T, |e| paused(e, 1));
        h.send_run(1, t.slow_then("next"));
        let paused = h.collect(1, false, T);
        assert!(paused.summary.cancelled, "{n} {i}: {:?}", paused.summary);
        let next = h.collect(1, false, T);
        assert!(next.summary.error.is_none() && !next.summary.cancelled, "{n} {i}: the cancel hit the next query: {:?}", next.summary);
        assert_eq!(next.rows(0), [["0", "next"]], "{n} {i}: the cancel hit the next query");
    }
    assert_eq!(h.run(1, "COMMIT", false).summary.error, None, "{n}: the transaction was not aborted");

    for i in 0..5 {
        h.seen.clear();
        h.send_run(1, t.big(3_000_000));
        h.wait_for(T, |e| paused(e, 1));
        h.send(Command::Cancel { tab: 1 });
        let paused = h.collect(1, false, T);
        assert!(paused.summary.cancelled && paused.summary.error.is_none(), "{n} {i}: {:?}", paused.summary);
        let next = h.run(1, &t.slow_then("after"), false);
        assert!(next.summary.error.is_none() && !next.summary.cancelled, "{n} {i}: a second cancel hit the next query: {:?}", next.summary);
        assert_eq!(next.rows(0), [["0", "after"]], "{n} {i}: a second cancel hit the next query");
    }
}

/// B8: `Summary::rows` is the rows delivered to the sink, also for a cancel while the rows stream
/// (no page to pause at). The rows a driver read since its last full chunk are dropped or
/// delivered with the cancel, never counted without being delivered.
pub fn cancel_while_rows_stream_counts_the_rows_delivered(t: &Target) {
    let n = t.name();
    let mut h = t.harness(vec![t.direct("direct")], |o| o.settings.row_page = u32::MAX);
    h.open(1, "direct");
    let run = h.run_id();
    h.send(Command::Run { tab: 1, run, sql: t.big(5_000_000), delivery: Delivery::Stream, split: Split::Batches, range: None, history: true });
    let first = h.wait_for(T, |e| matches!(e.run(), Some((1, _, RunEvent::Rows { .. }))));
    h.seen.push(first);
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled && o.summary.error.is_none(), "{n}: {:?}", o.summary);
    let delivered: u64 = o.sets.iter().map(|s| s.rows()).sum();
    assert!(delivered < 5_000_000, "{n}: the cancel came too late: {delivered} rows");
    assert_eq!(o.summary.rows, delivered, "{n}: rows counted against rows delivered");
}

/// A query that fails on its own after some of its rows ([`Target::fails_after`]), so that the
/// error ends the result between two full chunks: the run ends with the error, and it counts
/// only the rows that reached the grid. A driver that counted the rows it read would count the
/// ones read since the last full chunk too, which go with the error on some servers (B8 on its
/// error path, which [`cancel_while_rows_stream_counts_the_rows_delivered`] has for a cancel).
pub fn error_while_rows_stream_counts_the_rows_delivered(t: &Target) {
    let n = t.name();
    let mut h = t.harness(vec![t.direct("direct")], |o| o.settings.row_page = u32::MAX);
    h.open(1, "direct");
    let o = h.run(1, &t.fails_after(700), false);
    let e = o.summary.error.clone().unwrap_or_else(|| panic!("{n}: the query fails: {:?}", o.summary));
    assert_eq!(e.stage, Stage::Query, "{n}: {e:?}");
    let delivered: u64 = o.sets.iter().map(|s| s.rows()).sum();
    assert!(delivered > 0, "{n}: rows came before the error");
    assert_eq!(o.summary.rows, delivered, "{n}: rows counted against rows delivered");
}

/// A paused result of several hundred MB through SSH (see [`paused_result_holds_nothing_up`]),
/// whose query is gone from the server once cancelled. The test must take [`super::alone`] before
/// it starts the rig.
pub fn paused_big_result(t: &Target, rows: u64) {
    let mut h = t.harness(vec![t.ssh("big").expect("a server behind the rig's sshd")], |_| {});
    paused_result_holds_nothing_up(&mut h, "big", &t.big(rows), "SELECT 'b'", "b", Duration::from_secs(10));
    // By now both tabs have run other queries since the cancel.
    let left = t.running(&t.needle(rows)).expect("a server");
    assert_eq!(left, 0, "{}: the cancelled query is gone from the server", t.name());
}
