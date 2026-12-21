//! Query Store on the replicas of an availability group (PLAN-QUERY-STORE.md section 14, "Replicas
//! apart"): two SQL Server 2025 servers in Docker form a read-scale availability group
//! (`CLUSTER_TYPE = NONE`) with the database `shop`; each runs statements of its own; and Kvero's
//! state, presets and scripts are then asked on each through the engine. The primary is found by
//! the question of the group, the secondary by its state and by that question too; the presets
//! tell the replicas apart;
//! a plan is forced for the secondary and that ends again; and the scripts Kvero writes for a
//! secondary run on the primary.
//!
//! This test needs Docker and is ignored by default. Run it with
//!
//! ```sh
//! cargo test -p kvero-engine --test query_store_replicas -- --ignored --nocapture
//! ```
//!
//! It takes two servers of about 2 GB of memory each and some four minutes, most of it the wait
//! for the secondary's numbers to reach the primary. The containers and their network are
//! `kvero-test-replica-…`, the servers' ports on loopback ports Docker picks, and all are removed
//! when the test ends, also when it fails. Everything is sent through Kvero's engine.

mod common;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use common::{Harness, MSSQL_PASSWORD, Outcome, schema};
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{Engine, ErrorCode};
use kvero_core::query_store::{Mode, OneQuery, Preset, Replica, Script, Status};
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_engine::TabId;
use kvero_testkit::{Container, docker, docker_output, hide, unique_id};

/// The password of the master keys and of the certificate's private key in its file.
const KEY_PW: &str = "Kvero-key-3";
/// The replicas' host names: their `@@SERVERNAME`, the names the availability group knows them
/// by, and the names they reach each other's endpoint by on the test's network.
const HOSTS: [&str; 2] = ["qsa", "qsb"];

/// A statement only the primary runs, and one only the secondary runs, each told by its
/// column's name.
const ON_PRIMARY: &str = "SELECT COUNT_BIG(*) AS on_primary FROM dbo.orders WHERE amount > 500";
const ON_SECONDARY: &str = "SELECT MAX(note) AS on_secondary, COUNT_BIG(*) AS n FROM dbo.orders WHERE customer < 5000";
/// A procedure both run. The trials counted every run of a procedure on the secondary, and not
/// every run of a statement of its own.
const BY_CUSTOMER: &str =
    "CREATE PROCEDURE dbo.by_customer @c int AS SELECT SUM(amount) AS by_customer_total, MAX(note) AS n FROM dbo.orders WHERE customer = @c";
/// The query of the procedure's statement.
const PROCEDURE_QUERY: &str = "SELECT TOP (1) q.query_id FROM sys.query_store_query AS q WHERE q.object_id = OBJECT_ID('dbo.by_customer')";

/// A docker network of the test's own, removed when dropped; the containers on it go before it.
struct Network(String);

impl Network {
    fn create(name: String) -> Network {
        assert!(name.starts_with(kvero_testkit::docker::PREFIX), "{name}");
        // The guard exists first, so a network Docker made before failing goes too.
        let network = Network(name);
        docker(&["network", "create", &network.0]);
        network
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        let _ = docker_output(&["network", "rm", &self.0]);
    }
}

/// SQL Server `image` as container `name` with `extra` options.
fn server(name: &str, image: &str, extra: &[&str]) -> Container {
    let password = format!("MSSQL_SA_PASSWORD={MSSQL_PASSWORD}");
    let mut options = vec!["-p", "127.0.0.1::1433", "-e", "ACCEPT_EULA=Y", "-e", &password, "-e", "MSSQL_MEMORY_LIMIT_MB=2048"];
    options.extend_from_slice(extra);
    Container::run(name, &options, image, &[])
}

/// Waits until the server in `c` takes logins.
fn wait_up(c: &Container) {
    let deadline = Instant::now() + Duration::from_secs(240);
    while !String::from_utf8_lossy(&docker_output(&["logs", c.name()]).stdout).contains("Recovery is complete") {
        assert!(Instant::now() < deadline, "{}", c.logs());
        std::thread::sleep(Duration::from_millis(500));
    }
}

struct Rig {
    h: Harness,
    tabs: HashMap<String, TabId>,
    /// Dropped before the network they are on.
    servers: Vec<Container>,
    _network: Network,
    dir: tempfile::TempDir,
}

impl Rig {
    /// The engine, with the connections `a@master`, `a@shop`, `b@master` and `b@shop` as `sa`.
    fn new(servers: Vec<Container>, network: Network) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let mut conns = Vec::new();
        for (name, c) in ["a", "b"].iter().zip(&servers) {
            let port = c.published(1433);
            for database in ["master", "shop"] {
                let mut conn = Connection::new(Engine::Mssql);
                conn.id = format!("{name}@{database}");
                conn.name = conn.id.clone();
                conn.host = Some("127.0.0.1".into());
                conn.port = Some(port);
                conn.user = Some("sa".into());
                conn.database = Some(database.into());
                conn.tls = Some(TlsMode::Prefer);
                conns.push(conn);
            }
        }
        let ids: Vec<String> = conns.iter().map(|c| c.id.clone()).collect();
        let passwords: Vec<(&str, &str)> = ids.iter().map(|id| (id.as_str(), MSSQL_PASSWORD)).collect();
        let h = common::engine_in(dir.path(), conns, vec![], MSSQL_PASSWORD, |o| o.secrets = common::stored(&passwords));
        Rig { h, tabs: HashMap::new(), servers, _network: network, dir }
    }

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
        let t = self.tab(conn);
        self.h.send_run(t, sql);
        self.h.collect(t, true, Duration::from_secs(600))
    }

    /// Runs `sql`, which must not fail.
    fn ok(&mut self, conn: &str, sql: &str) -> Outcome {
        let o = self.run(conn, sql);
        assert!(o.summary.error.is_none(), "{conn}: {:?}\n{}", o.summary.error, sql.replace(KEY_PW, "***"));
        o
    }

    /// The rows of `sql`'s first result, by the names of its columns.
    fn table(&mut self, conn: &str, sql: &str) -> Vec<HashMap<String, String>> {
        let o = self.ok(conn, sql);
        let names: Vec<String> = o.sets[0].columns().iter().map(|c| c.name.to_string()).collect();
        o.rows(0).into_iter().map(|row| names.iter().cloned().zip(row).collect()).collect()
    }

    /// The first cell of `sql`'s result as a number.
    fn number(&mut self, conn: &str, sql: &str) -> i64 {
        let rows = self.ok(conn, sql).rows(0);
        rows.first().and_then(|r| r[0].parse().ok()).unwrap_or_else(|| panic!("no number from {sql}: {rows:?}"))
    }

    /// Asks `sql` again until `done` says yes to its rows, for at most `wait`.
    fn until(&mut self, conn: &str, sql: &str, wait: Duration, done: impl Fn(&[Vec<String>]) -> bool) -> bool {
        let start = Instant::now();
        loop {
            let o = self.run(conn, sql);
            if o.summary.error.is_none() && !o.sets.is_empty() && done(&o.rows(0)) {
                println!("  {:?} for {}", start.elapsed(), sql.chars().take(80).collect::<String>());
                return true;
            }
            if start.elapsed() > wait {
                return false;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// The state of the store of `shop`, as Kvero's tree asks for it, on `conn`'s server.
    fn status(&mut self, conn: &str) -> Status {
        let part = schema(&mut self.h, conn, SchemaRequest::QueryStore { database: Some("shop".to_string()) });
        let SchemaPart::QueryStore(s) = part else { panic!("{part:?}") };
        println!("  {conn}: {:?}, {:?}: {}", s.mode, s.server.replica, s.line());
        *s
    }

    /// Waits for the start of the next minute and five seconds more, when Query Store's
    /// interval of the minute before (one minute here) has closed.
    fn next_interval(&mut self, conn: &str) {
        self.ok(
            conn,
            "DECLARE @at char(8) = CONVERT(char(8), DATEADD(second, 5, DATEADD(minute, DATEDIFF(minute, 0, GETDATE()) + 1, 0)), 108); WAITFOR TIME @at",
        );
    }
}

/// Builds the availability group `ag1` of servers `a` (the primary) and `b`, with the database
/// `shop` in it, its Query Store on with intervals of a minute. The secondaries do not record
/// yet.
fn build_group(r: &mut Rig) {
    hide(KEY_PW);
    let data = "/var/opt/mssql/data";
    for s in ["a", "b"] {
        r.ok(&format!("{s}@master"), &format!("CREATE MASTER KEY ENCRYPTION BY PASSWORD = '{KEY_PW}'"));
    }
    // One certificate for both endpoints, made on the primary and taken to the secondary with
    // its private key.
    r.ok("a@master", "CREATE CERTIFICATE dbm_certificate WITH SUBJECT = 'Kvero test replicas'");
    r.ok(
        "a@master",
        &format!("BACKUP CERTIFICATE dbm_certificate TO FILE = '{data}/dbm_certificate.cer' WITH PRIVATE KEY (FILE = '{data}/dbm_certificate.pvk', ENCRYPTION BY PASSWORD = '{KEY_PW}')"),
    );
    let (a, b) = (r.servers[0].name().to_string(), r.servers[1].name().to_string());
    for f in ["dbm_certificate.cer", "dbm_certificate.pvk"] {
        let inside = format!("{data}/{f}");
        let here = r.dir.path().join(f);
        let here = here.to_str().unwrap();
        docker(&["cp", &format!("{a}:{inside}"), here]);
        docker(&["cp", here, &format!("{b}:{inside}")]);
        // `docker cp` gives the file to root; the server runs as mssql.
        docker(&["exec", "-u", "0", &b, "chown", "mssql", &inside]);
    }
    r.ok(
        "b@master",
        &format!("CREATE CERTIFICATE dbm_certificate FROM FILE = '{data}/dbm_certificate.cer' WITH PRIVATE KEY (FILE = '{data}/dbm_certificate.pvk', DECRYPTION BY PASSWORD = '{KEY_PW}')"),
    );
    for s in ["a", "b"] {
        r.ok(
            &format!("{s}@master"),
            "CREATE ENDPOINT [Hadr_endpoint] AS TCP (LISTENER_PORT = 5022) \
             FOR DATABASE_MIRRORING (ROLE = ALL, AUTHENTICATION = CERTIFICATE dbm_certificate, ENCRYPTION = REQUIRED ALGORITHM AES)",
        );
        r.ok(&format!("{s}@master"), "ALTER ENDPOINT [Hadr_endpoint] STATE = STARTED");
    }
    let replica = |host: &str| {
        format!(
            "N'{host}' WITH (ENDPOINT_URL = N'tcp://{host}:5022', AVAILABILITY_MODE = SYNCHRONOUS_COMMIT, FAILOVER_MODE = MANUAL, \
             SEEDING_MODE = AUTOMATIC, SECONDARY_ROLE (ALLOW_CONNECTIONS = ALL))"
        )
    };
    r.ok("a@master", &format!("CREATE AVAILABILITY GROUP [ag1] WITH (CLUSTER_TYPE = NONE) FOR REPLICA ON {}, {}", replica(HOSTS[0]), replica(HOSTS[1])));
    r.ok("a@master", "ALTER AVAILABILITY GROUP [ag1] GRANT CREATE ANY DATABASE");
    r.ok("b@master", "ALTER AVAILABILITY GROUP [ag1] JOIN WITH (CLUSTER_TYPE = NONE)");
    r.ok("b@master", "ALTER AVAILABILITY GROUP [ag1] GRANT CREATE ANY DATABASE");

    r.ok("a@master", "CREATE DATABASE shop");
    r.ok("a@master", "ALTER DATABASE shop SET RECOVERY FULL");
    r.ok(
        "a@master",
        "ALTER DATABASE shop SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE, INTERVAL_LENGTH_MINUTES = 1, QUERY_CAPTURE_MODE = ALL, DATA_FLUSH_INTERVAL_SECONDS = 60)",
    );
    for sql in [
        "CREATE TABLE dbo.orders (id int IDENTITY PRIMARY KEY, customer int NOT NULL, amount int NOT NULL, note char(100) NOT NULL DEFAULT 'x')",
        "INSERT INTO dbo.orders (customer, amount) SELECT TOP (200000) CASE WHEN a.number % 100 = 0 THEN 1 ELSE a.number END, \
         CAST((CAST(a.number AS bigint) * 7919 + CAST(b.number AS bigint) * 104729) % 100000 AS int) \
         FROM master.dbo.spt_values a CROSS JOIN master.dbo.spt_values b",
        "CREATE INDEX ix_customer ON dbo.orders (customer)",
        BY_CUSTOMER,
    ] {
        r.ok("a@shop", sql);
    }
    r.ok("a@master", &format!("BACKUP DATABASE shop TO DISK = N'{data}/shop.bak'"));
    r.ok("a@master", "ALTER AVAILABILITY GROUP [ag1] ADD DATABASE shop");
    let seeded = r.until("b@master", "SELECT COUNT(*) FROM sys.databases WHERE name = 'shop' AND state_desc = 'ONLINE'", Duration::from_secs(180), |rows| {
        rows[0][0] == "1"
    });
    let readable = seeded && r.until("b@master", "SELECT COUNT(*) FROM shop.dbo.orders", Duration::from_secs(120), |rows| rows[0][0] == "200000");
    assert!(readable, "the secondary never had shop");
}

/// The login `kvero_plain` on both servers, with a user in `shop` and no right on either server.
/// The secondary's is made with the primary's SID, as the database's users come from the primary.
fn plain_login(r: &mut Rig) {
    r.ok("a@master", &format!("CREATE LOGIN [kvero_plain] WITH PASSWORD = '{KEY_PW}'"));
    let sid = r.table("a@master", "SELECT CONVERT(varchar(200), sid, 1) AS sid FROM sys.server_principals WHERE name = N'kvero_plain'")[0]["sid"].clone();
    r.ok("b@master", &format!("CREATE LOGIN [kvero_plain] WITH PASSWORD = '{KEY_PW}', SID = {sid}"));
    r.ok("a@shop", "CREATE USER [kvero_plain] FOR LOGIN [kvero_plain]");
    let user = "SELECT COUNT(*) FROM sys.database_principals WHERE name = N'kvero_plain'";
    assert!(r.until("b@shop", user, Duration::from_secs(60), |rows| rows[0][0] == "1"), "the user never reached the secondary");
}

/// The role [`Status::group_text`] gives on `conn`'s server, asked as `kvero_plain`.
fn role_as_plain_login(r: &mut Rig, conn: &str) -> String {
    let sql = format!("EXECUTE AS LOGIN = N'kvero_plain';\n{};\nREVERT;", Status::group_text("shop"));
    r.table(conn, &sql)[0]["role"].clone()
}

/// Every question Kvero offers for this store, as the state of `conn`'s server lets it: each runs
/// from a session in another database, as a preset's tab may be.
fn every_question_runs(r: &mut Rig, conn: &str, status: &Status, query: i64) {
    for p in Preset::ALL {
        if status.refuses(p).is_none() {
            r.ok(conn, &p.text("shop", status.server));
        }
    }
    for q in [OneQuery::History, OneQuery::Plans, OneQuery::WhoNow, OneQuery::LastSessions] {
        r.ok(conn, &q.text("shop", query, status.server));
    }
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn replicas_apart_on_2025() {
    let image = "mcr.microsoft.com/mssql/server:2025-latest";
    let id = unique_id();
    let network = Network::create(format!("kvero-test-replica-{id}"));
    let mut servers = Vec::new();
    for (side, host) in ["a", "b"].into_iter().zip(HOSTS) {
        let name = format!("kvero-test-replica-{id}-{side}");
        servers.push(server(&name, image, &["--network", &network.0, "--hostname", host, "--network-alias", host, "-e", "MSSQL_ENABLE_HADR=1"]));
    }
    for s in &servers {
        wait_up(s);
    }
    let mut r = Rig::new(servers, network);
    build_group(&mut r);

    // The primary knows it is one by asking; the secondary says so in its state, and its store
    // is off until the primary switches it on for the secondaries. That is the script Kvero
    // writes there, to be run on the primary.
    let primary = r.status("a@master");
    assert_eq!((primary.mode.clone(), primary.server.replica), (Mode::Recording, Replica::Primary));
    let before = r.status("b@master");
    assert_eq!((before.mode.clone(), before.server.replica, before.line().as_str()), (Mode::Off, Replica::Secondary, "Off for secondary replicas"));
    let fix = before.fix().expect("a script for the primary");
    let script = fix.script.text("shop", before.server);
    assert!(script.starts_with("-- Run this on the primary replica"), "{script}");
    let refused = r.run("b@master", &script);
    assert!(refused.summary.error.is_some(), "the secondary refuses it");
    r.ok("a@master", &script);
    assert!(r.until("b@shop", "SELECT actual_state_desc FROM sys.database_query_store_options", Duration::from_secs(120), |rows| {
        rows[0][0] == "READ_CAPTURE_SECONDARY"
    }));
    let secondary = r.status("b@master");
    assert_eq!((secondary.mode.clone(), secondary.server.replica), (Mode::SecondaryOnly, Replica::Secondary));
    assert!(secondary.line().starts_with("Recording, a secondary replica"), "{}", secondary.line());

    // Where the state does not say, the question of the group tells the replicas apart, for a
    // login with a user in `shop` and no right on the server: the primary may write, a secondary
    // only read. A primary cannot be set read only, so it is never taken for a secondary.
    plain_login(&mut r);
    assert_eq!((role_as_plain_login(&mut r, "a@master"), role_as_plain_login(&mut r, "b@master")), ("1".to_string(), "2".to_string()));
    let read_only = r.run("a@master", "ALTER DATABASE shop SET READ_ONLY WITH NO_WAIT");
    if read_only.summary.error.is_none() {
        r.ok("a@master", "ALTER DATABASE shop SET READ_WRITE WITH NO_WAIT");
    }
    assert_eq!(
        read_only.summary.error.as_ref().and_then(|e| e.code),
        Some(ErrorCode::Number(1468)),
        "the primary refuses to be read only: {:?}",
        read_only.summary.error
    );

    // What each replica runs. The secondary's numbers go to the primary's store, under its
    // replica group, a minute or two later.
    r.next_interval("a@master");
    for _ in 0..6 {
        r.ok("a@shop", ON_PRIMARY);
    }
    for _ in 0..3 {
        r.ok("a@shop", "EXEC dbo.by_customer 77");
    }
    for round in 0..3 {
        for _ in 0..5 {
            r.ok("b@shop", ON_SECONDARY);
        }
        for _ in 0..3 {
            r.ok("b@shop", "EXEC dbo.by_customer 77");
        }
        if round == 0 {
            // Once the primary knows the secondary's statements, their next runs are counted.
            let known = "SELECT COUNT(*) FROM sys.query_store_query_text AS t WHERE t.query_sql_text LIKE '%on[_]secondary%' AND t.query_sql_text NOT LIKE '%query[_]store%'";
            assert!(r.until("a@shop", known, Duration::from_secs(300), |rows| rows[0][0] != "0"), "the secondary's statement never reached the primary");
        }
    }
    let query = r.number("a@shop", PROCEDURE_QUERY);
    let theirs = format!(
        "SELECT COALESCE(SUM(rs.count_executions), 0) FROM sys.query_store_runtime_stats AS rs JOIN sys.query_store_plan AS p ON p.plan_id = rs.plan_id \
         WHERE p.query_id = {query} AND rs.replica_group_id = 2"
    );
    assert!(r.until("a@shop", &theirs, Duration::from_secs(300), |rows| rows[0][0].parse::<i64>().unwrap_or(0) >= 9), "the secondary's runs never came");
    r.ok("a@shop", "EXEC sp_query_store_flush_db");

    // Every question runs on both replicas, and the primary's tell the replicas apart.
    let primary = r.status("a@master");
    every_question_runs(&mut r, "a@master", &primary, query);
    every_question_runs(&mut r, "b@master", &secondary, query);
    let load = r.table("a@master", &Preset::LoadByReplica.text("shop", primary.server));
    for replica in ["primary", "secondary"] {
        assert!(load.iter().any(|row| row["replica"] == replica), "{load:?}");
    }
    let slowest = r.table("a@master", &Preset::Slowest.text("shop", primary.server));
    let share = |marker: &str| {
        let row = slowest.iter().find(|row| row["query_sql_text"].contains(marker)).unwrap_or_else(|| panic!("no {marker} in {slowest:?}"));
        row["percent_on_secondaries"].parse::<f64>().unwrap()
    };
    assert_eq!((share("on_primary"), share("on_secondary")), (0.0, 100.0));
    assert!((1.0..100.0).contains(&share("by_customer_total")));
    let history = r.table("a@master", &OneQuery::History.text("shop", query, primary.server));
    assert!(history.iter().any(|row| row["plan_name"].ends_with(", secondary")), "{history:?}");
    let plans = r.table("a@master", &OneQuery::Plans.text("shop", query, primary.server));
    let plan: i64 = plans.iter().find(|row| row["replica"] == "secondary").expect("a plan run on the secondary")["plan_id"].parse().unwrap();

    // A plan forced for the secondary is forced there only, listed as such, and ends on its own.
    let force = Script::Force { query, plan, replica: Some(2) };
    let on_secondary = r.run("b@master", &force.text("shop", secondary.server));
    assert_eq!(on_secondary.summary.error.as_ref().and_then(|e| e.code), Some(ErrorCode::Number(12446)), "a secondary refuses to force");
    r.ok("a@master", &force.text("shop", primary.server));
    let forced = r.table("a@master", &Preset::Forced.text("shop", primary.server));
    assert_eq!(forced.iter().map(|row| (row["plan_id"].as_str(), row["replica"].as_str())).collect::<Vec<_>>(), [(plan.to_string().as_str(), "secondary")]);
    let plans = r.table("a@master", &OneQuery::Plans.text("shop", query, primary.server));
    let forced_where = |plans: &[HashMap<String, String>]| -> Vec<String> {
        plans.iter().filter(|row| row["forced"] == "true").map(|row| format!("{} {}", row["plan_id"], row["replica"])).collect()
    };
    assert_eq!(forced_where(&plans), [format!("{plan} secondary")]);
    r.ok("a@master", &Script::StopForcing { query, plan, replica: Some(2) }.text("shop", primary.server));
    assert!(r.table("a@master", &Preset::Forced.text("shop", primary.server)).is_empty());
}
