//! The texts as a whole: each names its database, runs on production without a question where it
//! only reads, and has nothing a server's version lacks.

use super::*;
use crate::driver::Engine;
use crate::query;
use crate::result::chart::Render;
use crate::sql::{TokenKind, batches, tokenize};

const OLD: Server = Server { major: 14, azure: false, current: false, sees_waiting: true, replica: Replica::Alone };

fn new() -> Server {
    Server::new(16, 3)
}

/// A server of 2022 that is `replica` of the database.
fn of_group(replica: Replica) -> Server {
    Server { replica, ..new() }
}

/// A name with everything that ends a quoted one, and with what a template has.
const ODD: &str = "my ]shop's {query} Ä";

fn questions(db: &str, server: Server) -> Vec<(String, String)> {
    let presets = Preset::ALL.map(|p| (p.title().to_string(), p.text(db, server)));
    let one = [OneQuery::History, OneQuery::Plans, OneQuery::WhoNow, OneQuery::LastSessions].map(|q| (q.title().to_string(), q.text(db, 42, server)));
    let own = [("state".to_string(), Status::state_text(db)), ("reach".to_string(), Status::reach_text(db)), ("hash".to_string(), hash_text(db, 42, server))];
    presets.into_iter().chain(one).chain(own).collect()
}

/// Every question is one statement that only reads, so production protection lets it run, and it
/// names the database it is about, whatever its name.
#[test]
fn each_question_is_one_plain_read_of_the_database_named() {
    let servers = [
        new(),
        OLD,
        Server::unknown(),
        Server::new(12, 5),
        Server { sees_waiting: false, ..Server::new(12, 5) },
        of_group(Replica::Primary),
        of_group(Replica::Secondary),
        Server { replica: Replica::Primary, ..Server::new(12, 8) },
    ];
    for server in servers {
        for db in ["shop", ODD] {
            for (title, sql) in questions(db, server) {
                assert!(query::is_plain_read(Engine::Mssql, &sql), "{title}: {sql}");
                assert_eq!(query::outline(Engine::Mssql, &sql).count, 1, "{title}: {sql}");
                assert_eq!(batches(Dialect::Mssql, &sql).len(), 1, "{title}");
                assert_eq!(reads(&sql), Some(Named::Database(db.to_string())), "{title}: {sql}");
                // Nothing of a template is left: what is in braces is the name's.
                assert_eq!(sql.matches('{').count(), sql.matches("{query} Ä").count(), "{title}: {sql}");
            }
        }
    }
}

/// The charts: the text ends with a hint that reads as one.
#[test]
fn a_chart_s_hint_parses() {
    for p in Preset::ALL {
        let sql = p.text("shop", new());
        assert_eq!(Render::from_sql(Engine::Mssql, &sql).is_some(), p.has_chart(), "{}", p.title());
    }
    assert!(Render::from_sql(Engine::Mssql, &OneQuery::History.text("shop", 42, new())).is_some());
    assert!(Render::from_sql(Engine::Sqlite, &watch::over_time_text("watch_shop_1")).is_some());
}

/// Before 2022 no text names the variants; before 2017 none the waits and who forced a plan.
#[test]
fn an_older_server_is_asked_for_what_it_has() {
    for (title, sql) in questions("shop", OLD) {
        assert!(!sql.contains("variant") && !sql.contains("v.parent"), "{title}: {sql}");
        assert_eq!(sql.matches('(').count(), sql.matches(')').count(), "{title}: {sql}");
    }
    let forced = Preset::Forced.text("shop", Server::new(13, 3));
    assert!(forced.starts_with("SELECT p.query_id, p.plan_id, p.is_forced_plan AS forced, p.force_failure_count"), "{forced}");
    assert!(Preset::Forced.text("shop", OLD).contains("p.is_forced_plan AS forced, p.plan_forcing_type_desc AS forced_by"));
    assert!(Preset::Slowest.text("shop", new()).contains("query_store_query_variant"));
}

/// A preset counts neither Kvero's own reading nor the server's internal queries.
/// An empty answer says nothing only for the question that cannot tell.
#[test]
fn nobody_is_explained_where_it_is_not_sure() {
    let server = Server::new(16, 3);
    for which in [OneQuery::History, OneQuery::Plans, OneQuery::WhoNow, OneQuery::LastSessions, OneQuery::Caught] {
        let text = which.text("shop", 42, server);
        assert_eq!(explain_nobody(&text).is_some(), which == OneQuery::LastSessions, "{text}");
    }
}

#[test]
fn lists_leave_out_the_store_s_own_readers() {
    for p in [Preset::Slowest, Preset::Slower, Preset::MoreThanOnePlan, Preset::SometimesSlow, Preset::WaitLongest, Preset::Failed, Preset::FirstSeen] {
        let sql = p.text("shop", new());
        assert!(sql.contains("q.is_internal_query = 0") && sql.contains("NOT LIKE '%sys.%query[_]store[_]%'"), "{}", p.title());
    }
}

#[test]
fn slowest_by_another_measure_only_sorts_anew() {
    let end = |p: Preset| p.text("shop", new()).lines().last().unwrap_or_default().to_string();
    assert_eq!(end(Preset::Slowest), "ORDER BY s.total_ms DESC");
    assert_eq!(end(Preset::SlowestByCpu), "ORDER BY s.cpu_ms DESC");
    assert_eq!(end(Preset::SlowestByReads), "ORDER BY s.pages DESC");
    assert_eq!(end(Preset::SlowestByAverage), "ORDER BY s.total_ms / s.runs DESC");
}

/// The time each text has, as the box over the editor shows it (PLAN-QUERY-STORE.md section 3).
#[test]
fn the_range_of_each_preset() {
    let day = Some(InText::Last(Span { n: 24, unit: Unit::Hour }));
    for p in Preset::ALL {
        let want = match p {
            Preset::Slower => Some(InText::Own),
            Preset::Forced | Preset::Recording | Preset::ManyTexts | Preset::WhoNow => None,
            _ => day,
        };
        assert_eq!(range_of(&p.text("shop", new())), want, "{}", p.title());
    }
    assert_eq!(range_of(&OneQuery::History.text("shop", 42, new())), Some(InText::Last(Span { n: 7, unit: Unit::Day })));
    for q in [OneQuery::Plans, OneQuery::WhoNow, OneQuery::LastSessions] {
        assert_eq!(range_of(&q.text("shop", 42, new())), None, "{}", q.title());
    }
}

/// Who runs a query is asked so that a login without the right is refused, not shown "nobody":
/// `sys.dm_exec_requests` alone gives such a login its own session and no error.
#[test]
fn who_keeps_a_view_that_refuses() {
    let all = Preset::WhoNow.text("shop", new());
    for view in ["sys.dm_exec_connections", "sys.dm_os_waiting_tasks", "sys.dm_exec_sql_text"] {
        assert!(all.contains(view), "{view}");
    }
    let few = Preset::WhoNow.text("shop", Server { sees_waiting: false, ..Server::new(12, 5) });
    assert!(few.contains("sys.dm_exec_sql_text") && !few.contains("dm_os_waiting") && !few.contains("dm_exec_conn"), "{few}");
    assert!(!few.contains("w.") && few.contains("NULLIF(r.blocking_session_id, 0) AS blocking_session"), "{few}");
    let one = OneQuery::WhoNow.text("shop", 42, new());
    assert!(one.contains("r.database_id = DB_ID(N'shop') AND q.query_id = COALESCE((SELECT TOP (1) v.parent_query_id FROM [shop].sys."), "{one}");
    assert!(one.ends_with("WHERE v.query_variant_query_id = 42), 42)\nORDER BY r.total_elapsed_time DESC"), "{one}");
    let old = OneQuery::WhoNow.text("shop", 42, OLD);
    assert!(old.ends_with(" AND q.query_id = 42\nORDER BY r.total_elapsed_time DESC"), "{old}");
}

/// Replicas are told apart only where the store keeps them apart and the database is in an
/// availability group; elsewhere no text but "Load by replica" names them, which is refused there.
#[test]
fn replicas_are_told_apart_in_an_availability_group() {
    let names_replicas = |sql: &str| sql.contains("replica") || sql.contains("secondaries");
    for server in [new(), OLD, Server { replica: Replica::Primary, ..OLD }, Server { replica: Replica::Secondary, ..OLD }] {
        for (title, sql) in questions("shop", server) {
            assert_eq!(names_replicas(&sql), title == Preset::LoadByReplica.title(), "{title} on {server:?}: {sql}");
            assert_eq!(sql.matches('(').count(), sql.matches(')').count(), "{title}: {sql}");
        }
    }
    for replica in [Replica::Primary, Replica::Secondary] {
        let server = of_group(replica);
        let slowest = Preset::Slowest.text("shop", server);
        assert!(slowest.contains("AS percent_on_secondaries,") && slowest.contains("WHEN rs.replica_group_id > 1"), "{slowest}");
        assert!(Preset::SlowestByCpu.text("shop", server).contains("percent_on_secondaries"));
        let history = OneQuery::History.text("shop", 42, server);
        assert!(history.contains("GROUP BY i.start_time, p.plan_id\n       , rs.replica_group_id"), "{history}");
        assert!(history.contains("WHEN 2 THEN 'secondary'"), "{history}");
        for sql in [OneQuery::Plans.text("shop", 42, server), Preset::Forced.text("shop", server)] {
            assert!(sql.contains("[shop].sys.query_store_plan_forcing_locations") && sql.contains(" AS replica,"), "{sql}");
        }
        // The load as a whole adds the replicas together.
        assert!(!names_replicas(&Preset::Load.text("shop", server)));
        assert!(Render::from_sql(Engine::Mssql, &Preset::LoadByReplica.text("shop", server)).is_some());
    }
    // Every name the texts give a group reads back as its number.
    let history = OneQuery::History.text("shop", 42, of_group(Replica::Primary));
    for (id, name) in REPLICA_GROUPS {
        assert!(history.contains(&format!("WHEN {id} THEN '{name}'")));
        assert_eq!(replica_group(name), Some(id));
    }
    assert_eq!(replica_group("group 7"), Some(7));
    assert_eq!(replica_group(" Secondary "), Some(2));
    assert_eq!(replica_group("nobody"), None);
}

/// Forcing for a secondary names its group, which the primary's needs not; a secondary refuses
/// every change to the store, so a script says there where to run it, and switching on there is
/// for the secondaries.
#[test]
fn scripts_for_and_on_a_secondary() {
    let (query, plan) = (42, 7);
    let force = |replica| Script::Force { query, plan, replica };
    assert_eq!(force(Some(2)).text("shop", new()), "EXEC [shop].sys.sp_query_store_force_plan @query_id = 42, @plan_id = 7, @replica_group_id = 2");
    assert_eq!(force(Some(1)).text("shop", new()), force(None).text("shop", new()));
    assert_eq!(
        Script::StopForcing { query, plan, replica: Some(2) }.text("shop", new()),
        "EXEC [shop].sys.sp_query_store_unforce_plan @query_id = 42, @plan_id = 7, @replica_group_id = 2"
    );
    assert_eq!(force(Some(2)).tab_name(), "Query 42: force a plan for the secondary");
    assert_eq!(force(Some(9)).tab_name(), "Query 42: force a plan for group 9");
    assert_eq!(force(Some(1)).tab_name(), "Query 42: force a plan");

    let secondary = of_group(Replica::Secondary);
    let forced = force(Some(2)).text("shop", secondary);
    assert!(forced.starts_with("-- This server is a secondary replica of the database, which refuses this: run it on the primary replica.\nEXEC "), "{forced}");
    let on = Script::SwitchOn.text("shop", secondary);
    assert!(
        on.starts_with("-- Run this on the primary replica")
            && on.contains("enabled in READ_WRITE mode on the primary")
            && on.contains("trace flag 12606")
            && on.contains("unsupported in production")
            && on.ends_with("\nALTER DATABASE [shop] FOR SECONDARY SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE)"),
        "{on}"
    );
    let newer = Script::SwitchOn.text("shop", Server { major: 17, ..secondary });
    assert!(newer.contains("enabled in READ_WRITE mode on the primary") && !newer.contains("12606"), "{newer}");
    for sql in [&on, &newer] {
        assert_eq!(sql.lines().filter(|l| !l.starts_with("-- ")).count(), 1, "{sql}");
    }
    let catch = Script::Catch { query, hash: -1 };
    assert_eq!(catch.text("shop", secondary), catch.text("shop", new()), "an event session is the server's");
    for s in [Script::SwitchOn, Script::Record, Script::MoreRoom { mb: 2000 }, force(Some(2))] {
        assert!(!query::is_plain_read(Engine::Mssql, &s.text("shop", secondary)));
        assert!(!s.text("shop", of_group(Replica::Primary)).starts_with("--"), "the primary needs no word");
    }
}

/// What changes a server is never a plain read, so production asks before the user's run of it.
#[test]
fn scripts_are_no_plain_reads() {
    let (query, plan, hash) = (42, 7, -123);
    let all = [
        Script::SwitchOn,
        Script::Record,
        Script::MoreRoom { mb: 2000 },
        Script::Catch { query, hash },
        Script::Force { query, plan, replica: None },
        Script::StopForcing { query, plan, replica: None },
    ];
    for s in all {
        for db in ["shop", ODD] {
            let sql = s.text(db, new());
            assert!(!query::is_plain_read(Engine::Mssql, &sql), "{sql}");
            assert_eq!(sql.matches('{').count(), sql.matches("{query} Ä").count(), "{sql}");
        }
    }
    assert_eq!(
        Script::MoreRoom { mb: 2000 }.text("a]b", new()),
        "ALTER DATABASE [a]]b] SET QUERY_STORE (OPERATION_MODE = READ_WRITE, MAX_STORAGE_SIZE_MB = 2000)"
    );
    assert_eq!(Script::Force { query, plan, replica: None }.text("shop", new()), "EXEC [shop].sys.sp_query_store_force_plan @query_id = 42, @plan_id = 7");
}

/// The script and the query that reads what it caught name the same session, on Azure the
/// database's.
#[test]
fn the_event_session_is_read_by_its_name() {
    let script = Script::Catch { query: 42, hash: -123 }.text("shop", new());
    assert_eq!(script.matches("[kvero shop query 42]").count(), 3, "{script}");
    assert_eq!(script.matches("sqlserver.query_hash_signed = -123").count(), 2);
    let read = OneQuery::Caught.text("shop", 42, new());
    assert!(read.contains("WHERE s.name = N'kvero shop query 42'"), "{read}");
    assert!(!query::is_plain_read(Engine::Mssql, &read), "its DECLARE makes production ask");
    let azure = Server::new(12, 5);
    let script = Script::Catch { query: 42, hash: -123 }.text("shop", azure);
    assert_eq!((script.matches(" ON DATABASE").count(), script.matches(" ON SERVER").count()), (3, 0), "{script}");
    let read = OneQuery::Caught.text("shop", 42, azure);
    assert!(read.contains("sys.dm_xe_database_sessions AS s") && read.contains("sys.dm_xe_database_session_targets AS t"), "{read}");
    // A name of the server's is at most 128 characters, and the one in a comment stays in it.
    let long = session_name(&"ä".repeat(128), 42);
    assert_eq!(long.chars().count(), 128);
    assert!(long.ends_with(" query 42"));
    let script = Script::Catch { query: 42, hash: 1 }.text("a\nDROP DATABASE b", new());
    let toks = tokenize(Dialect::Mssql, &script);
    let drops = toks.iter().filter(|t| t.kind == TokenKind::Word && t.text(&script).eq_ignore_ascii_case("DROP")).count();
    assert_eq!(drops, 0, "{script}");
}
