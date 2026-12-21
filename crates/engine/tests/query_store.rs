//! SQL Server's Query Store (PLAN-QUERY-STORE.md) on real servers in Docker: the ready queries,
//! the questions about one query, the scripts and the state of the store, as core writes them,
//! run by logins that have just the rights the plan says each takes, from a session in another
//! database; that who runs a query is told right, for the cases that were wrong once; and the
//! watch, with all that ends it ([`a_watch`]).
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test query_store -- --ignored --test-threads=2
//! ```
//!
//! One server a test, on the oldest version there is an image of (2017), on 2022, which brought
//! variants of a query and new rights, and on 2025. Each takes about 2 GB of memory and a minute
//! and a half, most of it the wait for Query Store's next interval: one minute is its shortest.
//! The servers are `kvero-test-store-…` on a loopback port Docker picks, and are removed when a
//! test ends, also when it fails.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Harness, MSSQL_PASSWORD, Outcome, schema};
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{DbError, Engine, ErrorCode};
use kvero_core::query::is_plain_read;
use kvero_core::query_store::page::{self, Measure, PageAsk, Window};
use kvero_core::query_store::watch::{Seen, in_total_text, sample_text, texts_table};
use kvero_core::query_store::{Mode, OFFERED, OneQuery, Preset, Replica, Script, Server, Span, Status, Unit, explain_refusal, hash_text};
use kvero_core::result::chart::{self, Choice, Render};
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_engine::{Command, EngineOptions, Event, JobEnd, LOCAL_CONNECTION_ID, TabId, WatchEnd, WatchEvent, WatchRequest};
use kvero_testkit::{Container, docker_ok, docker_output, unique_id};

/// The password of the logins the tests make.
const PW: &str = "Kvero-test-2";
/// Two applications; one who may read Query Store, one who may see every session as well; one
/// without any right.
const LOGINS: [&str; 5] = ["web_app", "batch_job", "db_viewer", "srv_viewer", "no_rights"];
/// The name of the second database has what a name must be quoted for.
const DATABASES: [&str; 3] = ["shop", "my ]shop.v2", "other"];

/// A statement that takes a few seconds, the same text in two procedures and in a batch.
const SAME: &str = "SELECT COUNT_BIG(*) AS same_text FROM dbo.orders a JOIN dbo.orders b ON a.amount < b.amount + a.id % 3 WHERE a.id <= 150 OPTION (MAXDOP 1)";
const POINT: &str = "SELECT amount AS point_read, note, customer FROM dbo.orders WITH (INDEX(1)) WHERE id = 5 AND note <> 'q' ORDER BY amount";

struct Rig {
    h: Harness,
    server: Server,
    tabs: HashMap<String, TabId>,
    conns: Vec<Connection>,
    container: Container,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// SQL Server `image`, with the logins and databases and a table of 200,000 orders in `shop`.
    fn start(image: &str) -> Rig {
        Rig::start_with(image, |_| ())
    }

    /// [`Rig::start`] with the engine's options changed by `tweak`.
    fn start_with(image: &str, tweak: impl FnOnce(&mut EngineOptions)) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let password = format!("MSSQL_SA_PASSWORD={MSSQL_PASSWORD}");
        let options = ["-p", "127.0.0.1::1433", "-e", "ACCEPT_EULA=Y", "-e", &password, "-e", "MSSQL_MEMORY_LIMIT_MB=2048"];
        let container = Container::run(format!("kvero-test-store-{}", unique_id()), &options, image, &[]);
        let port = container.published(1433);
        let deadline = Instant::now() + Duration::from_secs(240);
        while !String::from_utf8_lossy(&docker_output(&["logs", container.name()]).stdout).contains("Recovery is complete") {
            assert!(Instant::now() < deadline, "{}", container.logs());
            std::thread::sleep(Duration::from_millis(500));
        }
        let (mut conns, mut passwords) = (Vec::new(), Vec::new());
        for login in ["sa"].into_iter().chain(LOGINS) {
            for database in ["master"].into_iter().chain(DATABASES) {
                let mut c = Connection::new(Engine::Mssql);
                c.id = format!("{login}@{database}");
                c.name = c.id.clone();
                c.host = Some("127.0.0.1".into());
                c.port = Some(port);
                c.user = Some(login.into());
                c.database = Some(database.into());
                c.tls = Some(TlsMode::Prefer);
                passwords.push((c.id.clone(), if login == "sa" { MSSQL_PASSWORD } else { PW }));
                conns.push(c);
            }
        }
        let passwords: Vec<(&str, &str)> = passwords.iter().map(|(a, b)| (a.as_str(), *b)).collect();
        let h = common::engine_in(dir.path(), conns.clone(), vec![], MSSQL_PASSWORD, |o| {
            o.secrets = common::stored(&passwords);
            tweak(o);
        });
        let mut r = Rig { h, server: Server::unknown(), tabs: HashMap::new(), conns, container, _dir: dir };
        for d in DATABASES {
            let q = Engine::Mssql.quote(d);
            r.ok("sa@master", &format!("CREATE DATABASE {q}"));
            let store = "OPERATION_MODE = READ_WRITE, INTERVAL_LENGTH_MINUTES = 1, QUERY_CAPTURE_MODE = ALL, DATA_FLUSH_INTERVAL_SECONDS = 60";
            r.ok("sa@master", &format!("ALTER DATABASE {q} SET QUERY_STORE = ON ({store})"));
        }
        for l in LOGINS {
            r.ok("sa@master", &format!("CREATE LOGIN {l} WITH PASSWORD = '{PW}', CHECK_POLICY = OFF"));
            for d in DATABASES {
                r.ok(&format!("sa@{d}"), &format!("CREATE USER {l} FOR LOGIN {l}"));
            }
        }
        for l in ["web_app", "batch_job"] {
            r.ok("sa@shop", &format!("ALTER ROLE db_datareader ADD MEMBER {l}; GRANT EXECUTE TO {l}"));
        }
        for sql in [
            "CREATE TABLE dbo.orders (id int IDENTITY PRIMARY KEY, customer int NOT NULL, amount int NOT NULL, note char(100) NOT NULL DEFAULT 'x')",
            "INSERT INTO dbo.orders (customer, amount) SELECT TOP (200000) CASE WHEN a.number % 100 = 0 THEN 1 ELSE a.number END, \
             CAST((CAST(a.number AS bigint) * 7919 + CAST(b.number AS bigint) * 104729) % 100000 AS int) \
             FROM master.dbo.spt_values a CROSS JOIN master.dbo.spt_values b",
            "CREATE INDEX ix_customer ON dbo.orders (customer)",
            "CREATE PROCEDURE dbo.by_customer @c int AS SELECT SUM(amount) AS total, MAX(note) AS n FROM dbo.orders WHERE customer = @c",
            &format!("CREATE PROCEDURE dbo.proc_a AS {SAME}"),
            &format!("CREATE PROCEDURE dbo.proc_b AS {SAME}"),
        ] {
            r.ok("sa@shop", sql);
        }
        let Mode::Recording = r.status("sa@other", Some("shop")).mode else { panic!("not recording") };
        r.server = r.status("sa@other", Some("shop")).server;
        // The rights, as each version names them. Who may see every session may read the event
        // session too.
        let (read, see) = if r.server.major >= 16 {
            ("VIEW DATABASE PERFORMANCE STATE", "VIEW SERVER PERFORMANCE STATE")
        } else {
            ("VIEW DATABASE STATE", "VIEW SERVER STATE")
        };
        for d in ["shop", "my ]shop.v2"] {
            r.ok(&format!("sa@{d}"), &format!("GRANT {read} TO db_viewer"));
        }
        r.ok("sa@master", &format!("GRANT {see} TO srv_viewer"));
        r
    }

    /// The tab of connection `conn`, opened when it is first used.
    fn tab(&mut self, conn: &str) -> TabId {
        if let Some(t) = self.tabs.get(conn) {
            return *t;
        }
        let t = self.tabs.len() as TabId + 1;
        self.h.open(t, conn);
        self.tabs.insert(conn.to_string(), t);
        t
    }

    fn run(&mut self, conn: &str, sql: &str) -> Outcome {
        self.send(conn, sql);
        self.end(conn)
    }

    /// Sends `sql` without waiting for its end ([`Rig::end`]).
    fn send(&mut self, conn: &str, sql: &str) {
        let t = self.tab(conn);
        self.h.send_run(t, sql);
    }

    fn end(&mut self, conn: &str) -> Outcome {
        let t = self.tab(conn);
        self.h.collect(t, true, Duration::from_secs(300))
    }

    /// Runs `sql`, which must not fail.
    fn ok(&mut self, conn: &str, sql: &str) -> Outcome {
        let o = self.run(conn, sql);
        // A statement with a password is not shown.
        assert!(o.summary.error.is_none(), "{conn}: {:?}\n{}", o.summary.error, if sql.contains(PW) { "(a login)" } else { sql });
        o
    }

    /// The rows of `sql`'s one result.
    fn rows(&mut self, conn: &str, sql: &str) -> Vec<Vec<String>> {
        self.ok(conn, sql).rows(0)
    }

    /// The first cell of `sql`'s result, a number.
    fn number(&mut self, conn: &str, sql: &str) -> i64 {
        let rows = self.rows(conn, sql);
        rows.first().and_then(|r| r[0].parse().ok()).unwrap_or_else(|| panic!("no number from {sql}: {rows:?}"))
    }

    /// The error `sql` must give.
    fn refused(&mut self, conn: &str, sql: &str) -> DbError {
        self.run(conn, sql).summary.error.unwrap_or_else(|| panic!("{conn} may run {sql}"))
    }

    /// Asks again until `done` says yes to the rows of `sql`.
    fn until(&mut self, conn: &str, sql: &str, what: &str, done: impl Fn(&[Vec<String>]) -> bool) -> Vec<Vec<String>> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let rows = self.rows(conn, sql);
            if done(&rows) {
                return rows;
            }
            assert!(Instant::now() < deadline, "never {what}: {rows:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The state of the store of `database`, as the tree asks for it.
    fn status(&mut self, conn: &str, database: Option<&str>) -> Status {
        let part = schema(&mut self.h, conn, SchemaRequest::QueryStore { database: database.map(str::to_string) });
        let SchemaPart::QueryStore(s) = part else { panic!("{part:?}") };
        *s
    }

    /// The query of procedure `name`.
    fn query_of(&mut self, name: &str) -> i64 {
        self.number("sa@shop", &format!("SELECT MIN(query_id) FROM sys.query_store_query WHERE object_id = OBJECT_ID('dbo.{name}')"))
    }

    /// The rows of `sql` by their columns' names.
    fn named(&mut self, conn: &str, sql: &str) -> Vec<HashMap<String, String>> {
        let o = self.ok(conn, sql);
        let columns: Vec<String> = o.sets[0].columns().iter().map(|c| c.name.to_string()).collect();
        o.rows(0).into_iter().map(|r| columns.iter().cloned().zip(r).collect()).collect()
    }

    /// The requests a sample of a watch sees now.
    fn sample(&mut self, hash: Option<i64>) -> Vec<Seen> {
        let o = self.ok("srv_viewer@other", &sample_text("shop", hash, self.server));
        o.rows(0).into_iter().filter_map(|r| Seen::read(&r.into_iter().map(|c| (c != "NULL").then_some(c)).collect::<Vec<_>>())).collect()
    }
}

/// Every ready query runs for who may read the store and no more; its answers are the planted
/// ones; and the store's state says the rights of each login.
fn the_store_answers(image: &str, major: u32) {
    let mut r = Rig::start(image);
    assert_eq!((r.server.major, r.server.azure, r.server.current), (major, false, false));

    // Before the cut: queries with a past. After it: one waits longer than its client, one is
    // slower for a customer with many orders, one is new, and one old text has new values.
    r.ok("web_app@shop", "EXEC dbo.proc_a");
    for _ in 0..5 {
        r.ok("web_app@shop", POINT);
        r.ok("batch_job@shop", "EXEC dbo.by_customer 77");
    }
    let values = |amount: u32| format!("SELECT customer, COUNT(*) AS lits, MAX(id) AS m FROM dbo.orders WHERE amount = {amount} GROUP BY customer");
    r.ok("web_app@shop", &values(70001));
    let cut = r.rows("sa@master", "SELECT CONVERT(varchar(40), DATEADD(minute, DATEDIFF(minute, 0, GETUTCDATE()) + 1, 0), 126) + '+00:00'")[0][0].clone();
    r.ok("sa@master", "DECLARE @at char(8) = CONVERT(char(8), DATEADD(minute, DATEDIFF(minute, 0, GETDATE()) + 1, 0), 108); WAITFOR TIME @at");
    r.ok("sa@shop", "EXEC sp_recompile 'dbo.by_customer'");
    for i in 0..6 {
        r.ok("batch_job@shop", "EXEC dbo.by_customer 1");
        r.ok("web_app@shop", &values(80000 + i));
    }
    r.ok("web_app@shop", "SELECT COUNT(*) AS really_new FROM dbo.orders WHERE amount BETWEEN 5 AND 5000");
    r.refused("web_app@shop", "SELECT SUM(1 / (amount - amount)) AS failing FROM dbo.orders");

    // A read blocked by another login's transaction, then given up.
    let who = Preset::WhoNow.text("shop", r.server);
    r.ok("sa@shop", "BEGIN TRAN; UPDATE dbo.orders SET amount = amount + 1 WHERE id = 5");
    r.send("web_app@shop", POINT);
    let blocked = |rows: &[Vec<String>]| rows.iter().any(|r| r.iter().any(|c| c == "sa"));
    r.until("srv_viewer@other", &who, "blocked", blocked);
    let seen = &r.named("srv_viewer@other", &who)[0];
    assert_eq!((seen["login_name"].as_str(), seen["blocked_by"].as_str()), ("web_app", "sa"), "{seen:?}");
    let point = r.number("sa@shop", "SELECT q.query_id FROM sys.query_store_query q JOIN sys.query_store_query_text t ON t.query_text_id = q.query_text_id WHERE t.query_sql_text LIKE '%AS point[_]read%' AND t.query_sql_text NOT LIKE '%query[_]store%'");
    assert_eq!(seen["query_id"], point.to_string());
    let sampled = r.sample(None);
    assert_eq!((sampled.len(), sampled[0].blocked_by.as_deref()), (1, Some("sa")), "{sampled:?}");
    let tab = r.tab("web_app@shop");
    std::thread::sleep(Duration::from_millis(1000));
    r.h.send(Command::Cancel { tab });
    r.end("web_app@shop");
    r.ok("sa@shop", "ROLLBACK");

    // Every ready query, as who may read the store and nothing else, from another database.
    let recent = format!("CAST('{cut}' AS datetimeoffset)");
    let mut answers: HashMap<&str, Vec<HashMap<String, String>>> = HashMap::new();
    for p in Preset::ALL {
        let text = p.text("shop", r.server);
        assert!(is_plain_read(Engine::Mssql, &text), "{text}");
        // The load by replica is for an availability group, which query_store_replicas.rs has.
        if p == Preset::WhoNow || (p == Preset::LoadByReplica && !r.server.replicas_apart()) {
            continue;
        }
        // "Lately" starts at the cut, which is a minute ago and not two hours or a day.
        let text = match p {
            Preset::Slower => text.replace("DATEADD(hour, -2, SYSDATETIMEOFFSET())", &recent),
            Preset::FirstSeen => text.replace("DATEADD(hour, -24, SYSDATETIMEOFFSET())", &recent),
            _ => text,
        };
        let mut o = r.ok("db_viewer@other", &text);
        assert_eq!(Render::from_sql(Engine::Mssql, &text).is_some(), p.has_chart(), "{p:?}");
        if p.has_chart() {
            let set = o.sets.last_mut().unwrap();
            assert!(set.rows() > 0, "{p:?} has nothing to draw");
            set.set_render(Render::from_sql(Engine::Mssql, &text).map(Arc::new));
            let chart = chart::build(set, None, Choice::default()).unwrap_or_else(|e| panic!("{p:?} does not draw: {e}"));
            assert!(!chart.series.is_empty() && chart.title.is_some(), "{p:?}");
        }
        answers.insert(p.title(), r.named("db_viewer@other", &text));
    }
    let of = |p: Preset| &answers[p.title()];
    let texts = |p: Preset| of(p).iter().map(|row| row["query_sql_text"].clone()).collect::<Vec<_>>();
    let slowest = &of(Preset::Slowest)[0];
    assert!(slowest["query_sql_text"].contains("same_text"), "{slowest:?}");
    assert!(!texts(Preset::Slowest).iter().any(|t| t.contains("query_store")), "the presets do not list themselves");
    let slower = of(Preset::Slower);
    assert_eq!(slower.len(), 2, "{slower:?}");
    assert!(slower.iter().any(|row| row["query_id"] == point.to_string() && row["given_up"] == "1"), "a run given up counts: {slower:?}");
    assert!(slower.iter().any(|row| row["query_sql_text"].contains("AS total")), "{slower:?}");
    assert!(texts(Preset::MoreThanOnePlan).iter().any(|t| t.contains("AS total")), "{:?}", texts(Preset::MoreThanOnePlan));
    let first = texts(Preset::FirstSeen);
    assert!(first.iter().any(|t| t.contains("really_new")) && !first.iter().any(|t| t.contains("AS lits")), "old texts with new values are not new: {first:?}");
    assert_eq!(of(Preset::ManyTexts)[0]["texts"], "7", "{:?}", of(Preset::ManyTexts));
    assert!(texts(Preset::Failed).iter().any(|t| t.contains("failing")) && texts(Preset::Failed).iter().any(|t| t.contains("point_read")));
    assert_eq!(of(Preset::Recording)[0]["state"], "READ_WRITE");

    // A row's questions.
    let customer = r.query_of("by_customer");
    let history = OneQuery::History.text("shop", customer, r.server);
    assert!(is_plain_read(Engine::Mssql, &history) && Render::from_sql(Engine::Mssql, &history).is_some());
    assert!(r.rows("db_viewer@other", &history).len() >= 2);
    let plans = r.named("db_viewer@other", &OneQuery::Plans.text("shop", customer, r.server));
    assert_eq!(plans.len(), 2, "{plans:?}");

    the_page_answers(&mut r, &cut, customer, point);
    the_rights_are_told(&mut r);
    who_runs_it(&mut r);
    if r.server.has_variants() {
        a_variant_is_its_query(&mut r);
    }
    what_was_caught(&mut r, customer);
    the_scripts_do_what_they_say(&mut r, customer, &plans);
}

/// The page's parts (PLAN-QUERY-STORE.md section 15) for every range and measure the server has,
/// as who may read the store and nothing else, from another database: its charts draw, its list
/// is ordered by the measure, hours picked after the cut and before it ask for what ran then, and
/// a query's plans are counted in the same hours.
fn the_page_answers(r: &mut Rig, cut: &str, customer: i64, point: i64) {
    let draws = |r: &mut Rig, text: &str, what: &str| {
        let mut o = r.ok("db_viewer@other", text);
        let set = o.sets.last_mut().unwrap();
        assert!(set.rows() > 0, "{what} has nothing to draw");
        set.set_render(Render::from_sql(Engine::Mssql, text).map(Arc::new));
        let chart = chart::build(set, None, Choice::default()).unwrap_or_else(|e| panic!("{what} does not draw: {e}"));
        assert!(!chart.series.is_empty() && chart.title.is_some(), "{what}");
    };
    let server = r.server;
    for span in OFFERED {
        for measure in Measure::ALL.into_iter().filter(|m| m.refused(server).is_none()) {
            let ask = PageAsk { span, measure, window: None };
            draws(r, &page::load_text("shop", r.server, ask), &format!("load {ask:?}"));
            draws(r, &page::history_text("shop", customer, r.server, ask), &format!("history {ask:?}"));
            let list = r.named("db_viewer@other", &page::list_text("shop", r.server, ask));
            let values: Vec<f64> = list.iter().map(|row| row[measure.list_column()].parse().unwrap()).collect();
            assert!(!values.is_empty() && values.windows(2).all(|w| w[0] >= w[1]), "list {ask:?}: {values:?}");
        }
    }
    let secs =
        r.number("sa@master", &format!("SELECT DATEDIFF_BIG(second, CAST('1970-01-01T00:00:00+00:00' AS datetimeoffset), CAST('{cut}' AS datetimeoffset))"));
    let picked = |window: Window| PageAsk { span: DAY, measure: Measure::Duration, window: Some(window) };
    let texts = |rows: &[HashMap<String, String>]| rows.iter().map(|row| row["query_sql_text"].clone()).collect::<Vec<_>>();
    let after = r.named("db_viewer@other", &page::list_text("shop", r.server, picked(Window::new(secs, secs + 3600))));
    let before = r.named("db_viewer@other", &page::list_text("shop", r.server, picked(Window::new(secs - 3600, secs))));
    let has = |rows: &[HashMap<String, String>], piece: &str| texts(rows).iter().any(|t| t.contains(piece));
    assert!(has(&after, "really_new") && !has(&after, "same_text"), "{:?}", texts(&after));
    assert!(has(&before, "same_text") && !has(&before, "really_new"), "{:?}", texts(&before));
    // The read given up on is marked; its plans are counted.
    let given_up = after.iter().find(|row| row["query_id"] == point.to_string()).unwrap_or_else(|| panic!("{after:?}"));
    assert_eq!((given_up["timeouts"].as_str(), given_up["plans"].as_str()), ("1", "1"), "{given_up:?}");
    // What it waited for, in the hours it waited.
    if r.server.has_waits() {
        let waits = r.named("db_viewer@other", &page::waits_text("shop", point, r.server, picked(Window::new(secs, secs + 3600))));
        assert!(waits.iter().any(|row| row["wait"] == "Lock"), "{waits:?}");
        assert!(waits.iter().all(|row| page::wait_guide(&row["wait"]).is_some()), "{waits:?}");
        draws(r, &page::waits_text("shop", point, r.server, picked(Window::new(secs, secs + 3600))), "waits");
    }
    the_plans_answer(r, secs, customer);
    a_plan_s_hours_are_not_its_past(r, secs, point);
}

/// The range the plans are asked for with hours picked in it.
const DAY: Span = Span { n: 24, unit: Unit::Hour };

/// The number in column `column`; `None` where the server says NULL.
fn num(row: &HashMap<String, String>, column: &str) -> Option<f64> {
    let cell = row.get(column).unwrap_or_else(|| panic!("no {column} in {row:?}"));
    (cell != "NULL").then(|| cell.parse().unwrap_or_else(|_| panic!("{column} is no number: {row:?}")))
}

/// The page's plans of query `query` of `shop`, by the text for `server`.
fn plans_of(r: &mut Rig, query: i64, server: Server, ask: PageAsk) -> Vec<HashMap<String, String>> {
    let text = page::plans_text("shop", query, server, ask);
    assert!(is_plain_read(Engine::Mssql, &text), "{text}");
    r.named("db_viewer@other", &text)
}

/// The page's plans of query `query`, one of whose two plans ran five times before the cut
/// (`secs`) and the other six times after it: whatever the hours, both are there with what the
/// store keeps of them; the one that did not run in the hours has no numbers of them and comes
/// last; and together the plans are the query's line in the list for the same hours.
fn the_plans_answer(r: &mut Rig, secs: i64, query: i64) {
    let server = r.server;
    // What the row's menu says of them: all that the store keeps, by duration.
    let mut ever = r.named("db_viewer@other", &OneQuery::Plans.text("shop", query, server));
    ever.sort_by_key(|p| p["first_run"].clone());
    assert_eq!(ever.iter().map(|p| p["runs"].as_str()).collect::<Vec<_>>(), ["5", "6"], "{ever:?}");
    let picked = [
        (Some(Window::new(secs, secs + 3600)), [0.0, 6.0]),
        (Some(Window::new(secs - 3600, secs)), [5.0, 0.0]),
        // Neither ran then.
        (Some(Window::new(secs - 7200, secs - 3600)), [0.0, 0.0]),
    ];
    let hours: Vec<_> = OFFERED.map(|span| (span, None, [5.0, 6.0])).into_iter().chain(picked.map(|(window, runs)| (DAY, window, runs))).collect();
    for measure in Measure::ALL.into_iter().filter(|m| m.refused(server).is_none()) {
        for &(span, window, runs) in &hours {
            let ask = PageAsk { span, measure, window };
            let plans = plans_of(r, query, server, ask);
            assert_eq!(plans.len(), 2, "{ask:?}: {plans:?}");
            let avg = measure.history_column();
            for (e, runs) in ever.iter().zip(runs) {
                let p = plans.iter().find(|p| p["plan_id"] == e["plan_id"]).unwrap_or_else(|| panic!("{ask:?}: {plans:?}"));
                for column in ["query_id", "forced", "parallel", "first_run", "last_run", "query_plan"] {
                    assert_eq!(p[column], e[column], "{ask:?}: {column}");
                }
                assert!(p["query_plan"].contains("<ShowPlanXML"), "{ask:?}: {p:?}");
                let of_all = num(p, "avg_ever").unwrap_or_else(|| panic!("{ask:?}: {p:?}"));
                // How long a run took is there by every measure.
                let took = if measure == Measure::Duration { "avg_ever" } else { "avg_ms_ever" };
                assert!((num(p, took).unwrap() - num(e, "avg_ms").unwrap()).abs() < 0.02, "{ask:?}: {p:?}");
                assert_eq!(num(p, "avg_ms"), (runs > 0.0).then(|| num(p, took).unwrap()), "{ask:?}: {p:?}");
                // The hours have all of its runs or none.
                assert_eq!((num(p, "runs"), num(p, avg)), (Some(runs), (runs > 0.0).then_some(of_all)), "{ask:?}: {p:?}");
                if let Some(max) = measure.max_column() {
                    let largest = num(p, max);
                    assert_eq!(largest.is_some(), runs > 0.0, "{ask:?}: {p:?}");
                    assert!(largest.is_none_or(|l| l + 0.1 >= of_all), "{ask:?}: {p:?}");
                }
            }

            // Those that ran come first, each part from its lowest average up.
            let order: Vec<_> = plans.iter().map(|p| (num(p, "runs") == Some(0.0), num(p, avg), num(p, "avg_ever"))).collect();
            assert!(order.windows(2).all(|w| w[0] <= w[1]), "{ask:?}: {order:?}");

            // The list's line for these hours: its runs, its measure and its longest run.
            let line = |r: &mut Rig, measure: Measure| {
                let list = r.named("db_viewer@other", &page::list_text("shop", server, PageAsk { measure, ..ask }));
                list.into_iter().find(|row| row["query_id"] == query.to_string())
            };
            let ran: f64 = plans.iter().filter_map(|p| num(p, "runs")).sum();
            let by_time = line(r, Measure::Duration);
            assert_eq!(by_time.as_ref().and_then(|l| num(l, "runs")), (ran > 0.0).then_some(ran), "{ask:?}");
            if measure == Measure::Duration {
                let longest = plans.iter().filter_map(|p| num(p, "max_ms")).reduce(f64::max);
                assert_eq!(longest, by_time.as_ref().and_then(|l| num(l, "max_ms")), "{ask:?}");
            }
            let total: f64 = plans.iter().filter_map(|p| Some(num(p, avg)? * num(p, "runs")?)).sum();
            // By the waits, the list has no line of a query that waited for nothing.
            let listed = line(r, measure).and_then(|l| num(&l, measure.list_column())).unwrap_or(0.0);
            // An average is rounded to half its last digit, and so is the list's sum.
            let rounded = if measure.is_time() { 0.005 * ran + 0.1 } else { 0.05 * ran + 1.0 };
            assert!((total - listed).abs() <= rounded, "{ask:?}: {total} against the list's {listed}");
        }

        // The texts for 2016 and for a server in an availability group give the same here: this
        // query has no variants, and a server alone is its own primary.
        let ask = PageAsk { span: DAY, measure, window: Some(Window::new(secs, secs + 3600)) };
        let own = plans_of(r, query, server, ask);
        let old = Server::new(13, 3);
        if measure.refused(old).is_none() {
            assert_eq!(plans_of(r, query, old, ask), own, "{measure:?}");
        }
        if server.has_replica_groups() {
            let mut apart = plans_of(r, query, Server { replica: Replica::Primary, ..server }, ask);
            assert!(apart.iter_mut().all(|p| p.remove("replica").as_deref() == Some("primary")), "{measure:?}: {apart:?}");
            assert_eq!(apart, own, "{measure:?}");
        }
    }
    // By the pages, whose number does not hang on the machine: the plan from before the cut reads
    // fewer, and stands under the one that ran after it all the same.
    let ask = PageAsk { span: DAY, measure: Measure::Reads, window: Some(Window::new(secs, secs + 3600)) };
    let plans = plans_of(r, query, server, ask);
    assert_eq!(plans.iter().map(|p| p["plan_id"].as_str()).collect::<Vec<_>>(), [&ever[1]["plan_id"], &ever[0]["plan_id"]]);
    assert!(num(&plans[1], "avg_ever") < num(&plans[0], "avg_pages"), "{plans:?}");
}

/// One plan on both sides of the cut (`secs`): five quick runs of query `query` before it, and
/// after it one that waited a second for a lock and was given up. The numbers of the hours are
/// those of the hours, and `avg_ever` is over all six.
fn a_plan_s_hours_are_not_its_past(r: &mut Rig, secs: i64, query: i64) {
    let server = r.server;
    let only = |r: &mut Rig, measure: Measure, window: Option<Window>| {
        let mut plans = plans_of(r, query, server, PageAsk { span: DAY, measure, window });
        assert_eq!(plans.len(), 1, "{plans:?}");
        plans.remove(0)
    };
    let (before, after) = (Some(Window::new(secs - 3600, secs)), Some(Window::new(secs, secs + 3600)));
    for measure in [Measure::Duration, Measure::Waits].into_iter().filter(|m| m.refused(server).is_none()) {
        let avg = measure.history_column();
        let [was, is, both] = [before, after, None].map(|window| only(r, measure, window));
        assert_eq!([&was, &is, &both].map(|p| num(p, "runs")), [Some(5.0), Some(1.0), Some(6.0)], "{measure:?}");
        let [of_was, of_is, of_both] = [&was, &is, &both].map(|p| num(p, avg).unwrap_or_else(|| panic!("{measure:?}: {p:?}")));
        assert!(of_was < 500.0 && of_is > 900.0, "{measure:?}: {of_was} before, {of_is} after");
        assert!((of_both - (5.0 * of_was + of_is) / 6.0).abs() < 0.02, "{measure:?}: {of_was}, {of_is}, {of_both}");
        assert!([&was, &is, &both].iter().all(|p| num(p, "avg_ever") == Some(of_both)), "{measure:?}: {was:?} {is:?}");
        if let Some(max) = measure.max_column() {
            assert!(num(&was, max) < Some(500.0) && num(&is, max) > Some(900.0) && num(&both, max) == num(&is, max), "{was:?} {is:?}");
        }
        // The list's line for the hours of the wait, which was all there is of the query in them.
        let list = r.named("db_viewer@other", &page::list_text("shop", server, PageAsk { span: DAY, measure, window: after }));
        let line = list.iter().find(|row| row["query_id"] == query.to_string()).unwrap_or_else(|| panic!("{measure:?}: {list:?}"));
        assert!(num(line, "runs") == Some(1.0) && (num(line, measure.list_column()).unwrap() - of_is).abs() < 0.1, "{measure:?}: {line:?}, {is:?}");
    }
}

/// What the state says of each login's rights, and the server's refusals in words.
fn the_rights_are_told(r: &mut Rig) {
    let rights = |s: Status| (s.may_read, s.may_see_others, s.oldest_hours.is_some());
    assert_eq!(rights(r.status("db_viewer@other", Some("shop"))), (true, false, true));
    assert_eq!(rights(r.status("no_rights@other", Some("shop"))), (false, false, false));
    assert_eq!(rights(r.status("sa@shop", None)), (true, true, true));
    // A database whose name has to be quoted.
    let odd = r.status("db_viewer@other", Some("my ]shop.v2"));
    assert_eq!((odd.database.as_str(), odd.may_read), ("my ]shop.v2", true));
    assert_eq!(r.refused("no_rights@other", &Preset::Slowest.text("my ]shop.v2", r.server)).code, Some(ErrorCode::Number(262)));
    r.ok("db_viewer@other", &Preset::Slowest.text("my ]shop.v2", r.server));

    for (conn, preset, number) in [("no_rights@other", Preset::Slowest, 262), ("db_viewer@other", Preset::WhoNow, 300)] {
        let e = r.refused(conn, &preset.text("shop", r.server));
        assert_eq!(e.code, Some(ErrorCode::Number(number)), "{e:?}");
        let said = explain_refusal(number, &e.message, false).expect("explained");
        assert!(said.contains("GRANT VIEW"), "{said}");
    }
}

/// One text in two procedures and in a batch: whoever runs one of them is not shown for the
/// others, in "Who runs it now", in a watch's samples, and after the batch ended.
fn who_runs_it(r: &mut Rig) {
    r.ok("batch_job@shop", "EXEC dbo.proc_b");
    r.ok("batch_job@shop", SAME);
    let (a, b) = (r.query_of("proc_a"), r.query_of("proc_b"));
    let batch = r.number("sa@shop", "SELECT q.query_id FROM sys.query_store_query q JOIN sys.query_store_query_text t ON t.query_text_id = q.query_text_id WHERE q.object_id = 0 AND t.query_sql_text LIKE 'SELECT COUNT%same[_]text%'");
    let hash = r.number("db_viewer@other", &hash_text("shop", a, r.server));

    r.ok("web_app@shop", "DECLARE @c varbinary(128) = CONVERT(varbinary(128), 'user:17'); SET CONTEXT_INFO @c");
    r.send("web_app@shop", "EXEC dbo.proc_a");
    let now = |q| OneQuery::WhoNow.text("shop", q, r.server);
    let (of_a, of_b) = (now(a), now(b));
    r.until("srv_viewer@other", &of_a, "running", |rows| !rows.is_empty());
    let seen = r.named("srv_viewer@other", &of_a);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!((seen[0]["login_name"].as_str(), seen[0]["context_info"].trim_matches('\0')), ("web_app", "user:17"));
    assert_eq!(r.rows("srv_viewer@other", &of_b).len(), 0);
    let sampled = r.sample(Some(hash));
    assert_eq!(sampled.len(), 1, "{sampled:?}");
    assert_eq!((sampled[0].login.as_str(), sampled[0].context.as_deref()), ("web_app", Some("user:17")));
    let key = sampled[0].key.clone().expect("the statement's handles");
    assert_eq!(r.number("srv_viewer@other", &key.query_text("shop", r.server)), a);
    assert!(r.sample(Some(hash + 1)).is_empty());
    r.end("web_app@shop");

    // The batch was the last its session sent; the procedure's text is not what a session sent.
    let last = |q| OneQuery::LastSessions.text("shop", q, r.server);
    let (of_batch, of_proc) = (last(batch), last(b));
    let sent = r.named("srv_viewer@other", &of_batch);
    assert_eq!(sent.iter().map(|s| s["login_name"].as_str()).collect::<Vec<_>>(), ["batch_job"]);
    assert_eq!(r.rows("srv_viewer@other", &of_proc).len(), 0);
}

/// A running variant of a query with parameters of several sizes (SQL Server 2022) is told as the
/// query it is a variant of.
fn a_variant_is_its_query(r: &mut Rig) {
    for sql in [
        "CREATE TABLE dbo.skew (id int IDENTITY PRIMARY KEY, k int NOT NULL, pad char(60) NOT NULL DEFAULT 'x')",
        "INSERT dbo.skew (k) SELECT TOP (1500000) 1 FROM sys.all_columns a CROSS JOIN sys.all_columns b",
        "INSERT dbo.skew (k) SELECT TOP (50) 1 + ROW_NUMBER() OVER (ORDER BY (SELECT 1)) FROM sys.all_columns",
        "CREATE INDEX ix_k ON dbo.skew (k)",
        "UPDATE STATISTICS dbo.skew WITH FULLSCAN",
        "CREATE PROCEDURE dbo.by_k @k int AS SELECT COUNT_BIG(*) AS psp FROM dbo.skew a JOIN dbo.orders b ON b.amount < a.id % 400 WHERE a.k = @k OPTION (MAXDOP 1)",
    ] {
        r.ok("sa@shop", sql);
    }
    r.ok("web_app@shop", "EXEC dbo.by_k 7");
    r.send("web_app@shop", "EXEC dbo.by_k 1");
    // Its own query and its variant's carry one hash.
    let variant = "SELECT v.parent_query_id, CONVERT(bigint, q.query_hash) FROM shop.sys.query_store_query_variant AS v \
                   JOIN shop.sys.query_store_query AS q ON q.query_id = v.query_variant_query_id";
    let rows = r.until("db_viewer@other", variant, "a variant", |rows| !rows.is_empty());
    let (parent, hash): (i64, i64) = (rows[0][0].parse().unwrap(), rows[0][1].parse().unwrap());
    let of_parent = OneQuery::WhoNow.text("shop", parent, r.server);
    let seen = r.until("srv_viewer@other", &of_parent, "the variant running", |rows| !rows.is_empty());
    assert_eq!(seen[0][0], "web_app");
    // From a variant's own row, in the list of plans: the query's runs are found, whichever
    // variant runs, and there is no event session for it either.
    let own =
        r.number("db_viewer@other", &format!("SELECT MIN(query_variant_query_id) FROM shop.sys.query_store_query_variant WHERE parent_query_id = {parent}"));
    assert_ne!(own, parent);
    let seen = r.named("srv_viewer@other", &OneQuery::WhoNow.text("shop", own, r.server));
    assert_eq!(seen.iter().map(|s| (s["login_name"].as_str(), s["query_id"].clone())).collect::<Vec<_>>(), [("web_app", parent.to_string())]);
    for query in [parent, own] {
        let rows = r.rows("db_viewer@other", &hash_text("shop", query, r.server));
        assert!(rows[0][0] == hash.to_string() && rows[0][1].parse::<i64>().unwrap() > 0, "{query}: {rows:?}");
    }
    let sampled = r.sample(Some(hash));
    let key = sampled.first().and_then(|s| s.key.clone()).expect("a statement");
    assert_eq!(r.number("srv_viewer@other", &key.query_text("shop", r.server)), parent);
    let tab = r.tab("web_app@shop");
    r.h.send(Command::Cancel { tab });
    r.end("web_app@shop");

    // The page counts the variants' runs for their query: its plans are the variants' plans, and
    // their runs are those of the query's line in the list.
    let ask = PageAsk { span: DAY, measure: Measure::Duration, window: None };
    let runs = |plans: &[HashMap<String, String>]| plans.iter().filter_map(|p| num(p, "runs")).sum::<f64>();
    let deadline = Instant::now() + Duration::from_secs(30);
    let plans = loop {
        let plans = plans_of(r, parent, r.server, ask);
        if runs(&plans) >= 2.0 {
            break plans;
        }
        assert!(Instant::now() < deadline, "the runs never came: {plans:?}");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(plans.iter().all(|p| p["query_id"] != parent.to_string()), "{plans:?}");
    let list = r.named("db_viewer@other", &page::list_text("shop", r.server, ask));
    let line = list.iter().find(|row| row["query_id"] == parent.to_string()).unwrap_or_else(|| panic!("{list:?}"));
    assert_eq!((num(line, "runs"), num(line, "plans")), (Some(runs(&plans)), Some(plans.len() as f64)), "{line:?}");
    // A variant's own number asks for its plans alone.
    let of_own = plans_of(r, own, r.server, ask);
    assert!(of_own.iter().all(|p| p["query_id"] == own.to_string()), "{of_own:?}");
}

/// The event session of "Catch every run…", with the rights it takes and no more: every run over
/// its threshold by login, none of another query.
fn what_was_caught(r: &mut Rig, query: i64) {
    let rights: &[&str] = if r.server.major >= 16 {
        &["CREATE ANY EVENT SESSION", "ALTER ANY EVENT SESSION ENABLE", "ALTER ANY EVENT SESSION DISABLE", "DROP ANY EVENT SESSION"]
    } else {
        &["ALTER ANY EVENT SESSION"]
    };
    for right in rights {
        r.ok("sa@master", &format!("GRANT {right} TO srv_viewer"));
    }
    let hash = r.number("db_viewer@other", &hash_text("shop", query, r.server));
    let script = Script::Catch { query, hash }.text("shop", r.server);
    assert!(!is_plain_read(Engine::Mssql, &script));
    r.ok("srv_viewer@other", &script);
    for _ in 0..12 {
        r.ok("batch_job@shop", "EXEC dbo.by_customer 1");
    }
    for _ in 0..3 {
        r.ok("web_app@shop", "EXEC dbo.by_customer 1");
    }
    r.ok("web_app@shop", "EXEC dbo.proc_b");
    let caught = OneQuery::Caught.text("shop", query, r.server);
    let runs = |rows: &[Vec<String>]| rows.iter().filter_map(|row| row[4].parse::<i64>().ok()).sum::<i64>();
    r.until("srv_viewer@other", &caught, "caught", |rows| runs(rows) >= 15);
    let caught = r.named("srv_viewer@other", &caught);
    let by: Vec<(&str, &str)> = caught.iter().map(|c| (c["login_name"].as_str(), c["runs"].as_str())).collect();
    assert!(by.len() == 2 && by.contains(&("batch_job", "12")) && by.contains(&("web_app", "3")), "{caught:?}");
    let session = script.lines().find_map(|l| l.strip_prefix("-- DROP EVENT SESSION ")).expect("the script says how it ends");
    r.ok("srv_viewer@other", &format!("DROP EVENT SESSION {session}"));
}

/// Forcing a plan and ending it, switching the store on and giving it room, each from a session
/// in another database, which none of them may touch; and a store that is off, and one that is
/// full.
fn the_scripts_do_what_they_say(r: &mut Rig, query: i64, plans: &[HashMap<String, String>]) {
    let plan: i64 = plans[0]["plan_id"].parse().unwrap();
    let forced = Preset::Forced.text("shop", r.server);
    r.ok("sa@other", &Script::Force { query, plan, replica: None }.text("shop", r.server));
    let listed = r.named("db_viewer@other", &forced);
    assert_eq!((listed.len(), listed[0]["plan_id"].as_str()), (1, plan.to_string().as_str()));
    // The page's plans say so too, as a server alone does and as one in an availability group.
    let apart = r.server.has_replica_groups().then_some(Server { replica: Replica::Primary, ..r.server });
    for server in [r.server].into_iter().chain(apart) {
        let plans = plans_of(r, query, server, PageAsk { span: DAY, measure: Measure::Duration, window: None });
        let on: Vec<&str> = plans.iter().filter(|p| p["forced"] == "true").map(|p| p["plan_id"].as_str()).collect();
        assert!(plans.len() >= 2 && on == [plan.to_string()], "{plans:?}");
    }
    // What the row's menu goes by, on a server as old as 2016 too, which does not say by whom.
    let old = r.named("db_viewer@other", &Preset::Forced.text("shop", Server::new(13, 3)));
    assert!(!old[0].contains_key("forced_by") && [&listed[0], &old[0]].iter().all(|p| p["forced"] == "true"), "{old:?}");
    r.ok("sa@other", &Script::StopForcing { query, plan, replica: None }.text("shop", r.server));
    assert!(r.rows("db_viewer@other", &forced).is_empty());

    assert_eq!(r.status("sa@other", Some("shop")).interval_minutes, Some(1), "as the rig set it");
    r.ok("sa@master", "ALTER DATABASE shop SET QUERY_STORE = OFF; ALTER DATABASE other SET QUERY_STORE = OFF");
    let off = r.status("db_viewer@other", Some("shop"));
    // What was recorded before stays to be read.
    assert_eq!((off.mode.clone(), off.oldest_hours.is_some()), (Mode::Off, true));
    let fix = off.fix().expect("a script switches it on");
    r.ok("sa@other", &fix.script.text("shop", r.server));
    assert_eq!(r.status("db_viewer@other", Some("shop")).mode, Mode::Recording);
    assert_eq!(r.status("sa@other", None).mode, Mode::Off, "only the database asked for");

    r.ok("sa@master", "ALTER DATABASE shop SET QUERY_STORE (OPERATION_MODE = READ_ONLY)");
    let read_only = r.status("sa@other", Some("shop"));
    assert_eq!(read_only.mode, Mode::ReadOnly);
    r.ok("sa@other", &read_only.fix().unwrap().script.text("shop", r.server));
    assert_eq!(r.status("sa@other", Some("shop")).mode, Mode::Recording);

    // Full: 1 MB, and more texts than fit. The script switched it on as a new store is, which
    // leaves out what ran once (`AUTO`).
    r.ok("sa@master", "ALTER DATABASE shop SET QUERY_STORE (QUERY_CAPTURE_MODE = ALL, MAX_STORAGE_SIZE_MB = 1, SIZE_BASED_CLEANUP_MODE = OFF)");
    let many = "DECLARE @i int = 0, @s nvarchar(max); WHILE @i < 1500 BEGIN \
                SET @s = N'SELECT TOP (1) id AS c' + CAST(@i AS nvarchar(9)) + N' FROM dbo.orders WHERE customer > ' + CAST(@i AS nvarchar(9)) + N' ORDER BY amount -- ' + REPLICATE(N'x', 900); \
                DECLARE @t table (i int); INSERT @t EXEC (@s); DELETE @t; SET @i += 1 END; EXEC sp_query_store_flush_db";
    r.ok("sa@shop", many);
    let deadline = Instant::now() + Duration::from_secs(90);
    let full = loop {
        let s = r.status("sa@other", Some("shop"));
        if s.line().starts_with("Not recording: full (") {
            break s;
        }
        assert!(Instant::now() < deadline, "never full: {s:?}");
        std::thread::sleep(Duration::from_millis(500));
    };
    let fix = full.fix().expect("a script for more room");
    assert!(matches!(fix.script, Script::MoreRoom { mb: 1000 }), "{:?}", fix.script);
    r.ok("sa@other", &fix.script.text("shop", r.server));
    assert_eq!(r.status("sa@other", Some("shop")).max_mb, 1000);
}

impl Rig {
    /// Has `conn` watch `query` of `shop`, or all that runs there; waits until it looks.
    fn watch(&mut self, watch: u64, conn: &str, query: Option<i64>) -> String {
        let what = WatchRequest { connection: conn.into(), database: "shop".into(), query, server: self.server };
        self.h.send(Command::Watch { watch, what });
        let e = self.h.wait_for(
            Duration::from_secs(30),
            |e| matches!(e, Event::Watching { watch: w, event: WatchEvent::Started { .. } | WatchEvent::Ended(_) } if *w == watch),
        );
        match e {
            Event::Watching { event: WatchEvent::Started { table }, .. } => table,
            e => panic!("the watch did not start: {e:?}"),
        }
    }

    /// How watch `watch` ends, waiting for it.
    fn watch_end(&mut self, watch: u64, wait: u64) -> WatchEnd {
        let e = self.h.wait_for(Duration::from_secs(wait), |e| matches!(e, Event::Watching { watch: w, event: WatchEvent::Ended(_) } if *w == watch));
        let Event::Watching { event: WatchEvent::Ended(end), .. } = e else { unreachable!() };
        end
    }

    /// The sessions the server has of `login` besides the tabs' of the test's.
    fn sessions_of(&mut self, login: &str) -> i64 {
        let tabs = self.tabs.keys().filter(|c| c.starts_with(&format!("{login}@"))).count() as i64;
        self.number("sa@master", &format!("SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE login_name = '{login}'")) - tabs
    }
}

/// A watch sees who runs a planted slow query and who blocks whom, ties each to its query, and
/// ends when it is told to, when its time is up, when its session is lost or does not answer,
/// when its profile changes, and when its table is dropped; it leaves no session behind.
fn a_watch(r: &mut Rig) {
    const SEER: &str = "srv_viewer@other";
    r.ok("batch_job@shop", "EXEC dbo.proc_a; EXEC dbo.proc_b");
    let (a, b) = (r.query_of("proc_a"), r.query_of("proc_b"));
    r.status("srv_viewer@other", Some("shop"));
    let before = r.sessions_of("srv_viewer");
    assert_eq!(before, 1, "the schema's");

    // One query, which shares its text with another: both run, and the store tells them apart.
    let table = r.watch(1, "sa@other", Some(a));
    assert_eq!(table, "watch_shop_1");
    r.send("web_app@shop", "EXEC dbo.proc_a");
    r.send("batch_job@shop", "EXEC dbo.proc_b");
    r.end("web_app@shop");
    r.end("batch_job@shop");
    let total = in_total_text(&table);
    let seen = r.until(LOCAL_CONNECTION_ID, &total, "tied to its query", |rows| rows.len() >= 2 && rows.iter().all(|c| c[3] != "NULL"));
    let of = |login: &str| seen.iter().find(|c| c[0] == login).unwrap_or_else(|| panic!("{login}: {seen:?}"))[3].clone();
    assert_eq!((of("web_app"), of("batch_job")), (a.to_string(), b.to_string()));
    let texts = r.rows(LOCAL_CONNECTION_ID, &format!("SELECT text FROM {}", texts_table(&table)));
    assert!(texts.iter().all(|t| t[0].starts_with("SELECT COUNT_BIG(*) AS same_text")), "{texts:?}");

    // Its tables are no pin's to take, and there is nothing to refresh.
    let pinned = common::pins(&r.h);
    assert_eq!(pinned.iter().map(|p| (p.name.as_str(), p.watch.as_ref().and_then(|w| w.query))).collect::<Vec<_>>(), [("watch_shop_1", Some(a))]);
    for name in ["Watch_Shop_1", "watch_shop_1_texts"] {
        let pin = kvero_engine::PinRequest {
            name: name.into(),
            connection: "sa@shop".into(),
            sql: "SELECT 1 AS one".into(),
            trim_trailing_spaces: false,
            range: None,
        };
        r.h.send(Command::Pin { pin, tab: None });
        let e = r.h.wait_for(Duration::from_secs(10), |e| matches!(e, Event::PinRefused { .. } | Event::PinDone { .. }));
        assert!(matches!(&e, Event::PinRefused { error, .. } if error.message.contains("what a watch saw")), "{e:?}");
    }
    r.h.send(Command::RefreshPins { refresh: 1, names: vec![] });
    let e = r.h.wait_for(Duration::from_secs(10), |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(e, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{e:?}");

    // A second watch ends the first, whose table stays, with its rows. Its login is no user of
    // the database: the right to see every session is enough to watch, not to read the store.
    r.ok("sa@shop", "DROP USER srv_viewer");
    let table = r.watch(2, SEER, None);
    assert_eq!(table, "watch_shop_2");
    assert_eq!(r.watch_end(1, 10), WatchEnd::Stopped);
    assert!(common::pins(&r.h).iter().find(|p| p.name == "watch_shop_1").is_some_and(|p| p.rows > 0));

    // Everything that runs in the database: who waits, and for whom, though not which query.
    r.ok("sa@shop", "BEGIN TRAN; UPDATE dbo.orders SET note = 'held' WHERE id = 5");
    r.send("web_app@shop", "SELECT note AS held FROM dbo.orders WHERE id = 5");
    let waits = format!("SELECT login, blocked_by, wait, query_id FROM {table} WHERE blocked_by IS NOT NULL");
    let seen = r.until(LOCAL_CONNECTION_ID, &waits, "blocked", |rows| !rows.is_empty());
    assert_eq!((seen[0][0].as_str(), seen[0][1].as_str(), seen[0][3].as_str()), ("web_app", "sa", "NULL"));
    assert!(seen[0][2].starts_with("LCK_"), "{seen:?}");
    r.ok("sa@shop", "ROLLBACK");
    r.end("web_app@shop");

    // While a tab writes into Local, the watch goes on looking, and what it saw is written once
    // the tab is done.
    r.ok(LOCAL_CONNECTION_ID, "BEGIN IMMEDIATE; CREATE TABLE held (x)");
    r.send("web_app@shop", "WAITFOR DELAY '00:00:04'; SELECT 1 AS while_held");
    let sampled = |e: &Event, after: u64| matches!(e, Event::Watching { watch: 2, event: WatchEvent::Sampled { samples, .. } } if *samples > after);
    let Event::Watching { event: WatchEvent::Sampled { samples, .. }, .. } = r.h.wait_for(Duration::from_secs(10), |e| sampled(e, 0)) else { unreachable!() };
    r.h.wait_for(Duration::from_secs(8), |e| sampled(e, samples + 4));
    r.end("web_app@shop");
    let held = format!("SELECT COUNT(*) FROM {table} JOIN {} USING (statement) WHERE text LIKE 'WAITFOR%'", texts_table(&table));
    assert_eq!(r.number(LOCAL_CONNECTION_ID, &held), 0);
    r.ok(LOCAL_CONNECTION_ID, "COMMIT");
    r.until(LOCAL_CONNECTION_ID, &held, "written", |rows| rows[0][0].parse::<i64>().unwrap() >= 2);

    // Dropping its table ends it and takes both.
    r.h.send(Command::DropPin { name: table.clone() });
    assert_eq!(r.watch_end(2, 10), WatchEnd::Stopped);
    r.until(LOCAL_CONNECTION_ID, "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'watch_shop_2%'", "dropped", |rows| rows[0][0] == "0");

    // Its time is up. Until then another profile's change does not concern it.
    let started = Instant::now();
    r.watch(3, SEER, None);
    let set = |r: &Rig, conns: Vec<Connection>| {
        r.h.send(Command::SetConfig { connections: conns, ssh: vec![], scripts: vec![], settings: r.h.default_settings(), script_scopes: vec![] });
    };
    let mut conns = r.conns.clone();
    conns.iter_mut().find(|c| c.id == "no_rights@other").unwrap().group = Some("test".into());
    set(r, conns.clone());
    assert_eq!(r.watch_end(3, 60), WatchEnd::TimeUp);
    // Its last look is within the last second.
    assert!(started.elapsed() + Duration::from_secs(1) >= WATCH_FOR, "{:?}", started.elapsed());

    // Its own profile changes, or goes.
    r.watch(4, SEER, None);
    conns.iter_mut().find(|c| c.id == SEER).unwrap().group = Some("prod".into());
    set(r, conns.clone());
    assert_eq!(r.watch_end(4, 10), WatchEnd::ProfileChanged);
    r.watch(5, SEER, None);
    set(r, conns.iter().filter(|c| c.id != SEER).cloned().collect());
    assert_eq!(r.watch_end(5, 10), WatchEnd::ProfileChanged);
    set(r, r.conns.clone());

    // The login may not see the others: refused, and not told that nobody runs anything.
    r.watch(6, "db_viewer@other", None);
    let end = r.watch_end(6, 10);
    assert!(matches!(&end, WatchEnd::Failed(e) if e.code == Some(ErrorCode::Number(300))), "{end:?}");

    // Its session is ended on the server: it is over, and does not connect again.
    r.watch(7, SEER, None);
    r.ok("sa@master", "DECLARE @k nvarchar(max) = (SELECT STRING_AGG(CONCAT('KILL ', session_id, ';'), ' ') FROM sys.dm_exec_sessions WHERE login_name = 'srv_viewer'); EXEC (@k)");
    let end = r.watch_end(7, 10);
    assert!(matches!(&end, WatchEnd::Failed(_)), "{end:?}");
    std::thread::sleep(Duration::from_secs(2));
    let left = r.number("sa@master", "SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE login_name = 'srv_viewer'");
    assert_eq!(left, 0, "no second connect");

    // The server does not answer.
    r.watch(8, SEER, None);
    let name = r.container.name().to_string();
    assert!(docker_ok(&["pause", &name]));
    let end = r.watch_end(8, 20);
    assert!(docker_ok(&["unpause", &name]));
    assert!(matches!(&end, WatchEnd::Failed(e) if e.message.contains("did not answer within 5 seconds")), "{end:?}");

    // Stop, and no session is left; then the engine goes while one runs, and Local with it.
    r.watch(9, SEER, None);
    r.h.send(Command::StopWatch { watch: 8 });
    r.h.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Watching { watch: 9, event: WatchEvent::Sampled { samples: 2.., .. } }));
    r.h.send(Command::StopWatch { watch: 9 });
    assert_eq!(r.watch_end(9, 10), WatchEnd::Stopped);
    r.until("sa@master", "SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE login_name = 'srv_viewer'", "closed", |rows| rows[0][0] == "0");
    r.watch(10, SEER, None);
    r.h.stop();
    let left: Vec<_> = std::fs::read_dir(&r.h.scratch).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.iter().all(|f| !f.to_string_lossy().contains("local-")), "{left:?}");
}

/// How long a watch runs in [`a_watch`].
const WATCH_FOR: Duration = Duration::from_secs(25);

#[test]
#[ignore = "needs Docker; see the file header"]
fn the_watch_on_2022() {
    let mut r = Rig::start_with("mcr.microsoft.com/mssql/server:2022-latest", |o| o.watch_for = Some(WATCH_FOR));
    a_watch(&mut r);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn the_store_of_2017() {
    the_store_answers("mcr.microsoft.com/mssql/server:2017-latest", 14);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn the_store_of_2022() {
    the_store_answers("mcr.microsoft.com/mssql/server:2022-latest", 16);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn the_store_of_2025() {
    the_store_answers("mcr.microsoft.com/mssql/server:2025-latest", 17);
}
