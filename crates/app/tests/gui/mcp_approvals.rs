//! What an approval and a grant fix, on an engine played by the script: the MCP settings the
//! user answered the card under cap the answer however long the request waits, and the run goes
//! only to the place the card stood for. The profile is edited as a person edits the file, while
//! requests wait on the card, for their tab, in its editor, run, or are with the engine.

use kvero::mcp_hub::{GrantFor, PROFILE_CHANGED};
use kvero_core::assist::refusal;
use kvero_core::assist::shape::PlanStep;
use kvero_core::config::azure::{AzAccounts, AzItem, ItemKind, PartAnswer, Query, fingerprint};
use kvero_core::driver::{Column, ColumnKind};
use kvero_core::schema::{ColumnInfo, KeyKind, SchemaPart, SchemaRequest};

use super::azure_view::{APP, APP_CONN, SUB, TENANT, accounts, listing};
use super::*;

const SQL: &str = "SELECT 1 AS a";
/// Two statements, the second from byte 15 on.
const TWO: &str = "SELECT 1 AS a; SELECT 2 AS b";

/// The one profile of these tests, on `host` as `user`, open to runs, with the MCP keys `keys`.
fn profile(host: &str, user: &str, keys: &str) -> String {
    format!(
        "[[connection]]\nid = \"dev\"\nname = \"Shop dev\"\nengine = \"postgres\"\nenv = \"dev\"\nhost = \"{host}\"\nuser = \"{user}\"\nmcp = \"run\"\n{keys}"
    )
}

/// The profile as it starts, but for its MCP keys.
fn keys(keys: &str) -> String {
    profile("db", "reader", keys)
}

fn rig(file: &str) -> Option<Rig> {
    Rig::builder().connections(file).mcp("/home/me/shop").scripted()
}

fn run(sql: &str) -> Request {
    Request::Run { connection: "Shop dev".into(), sql: sql.into(), note: String::new(), timespan: None }
}

/// Answers the card that shows, or the first one, with its button `label`.
fn on_card(r: &mut Rig, label: &str) {
    if r.card().is_none() {
        r.open_card();
    }
    r.wait_armed();
    r.press(label);
}

/// Two runs of `sql`, each approved on its own card: the first is sent, the second waits for the
/// tab. Their calls.
fn two_approved(r: &mut Rig, sql: &str) -> (u64, u64) {
    let first = r.request(run(sql));
    let second = r.request(run(sql));
    on_card(r, "Run");
    on_card(r, "Run");
    assert_eq!((r.mcp_waiting(), r.sent_mcp_runs(r.mcp_tab("dev")).len()), (0, 1), "one sent, one waits for the tab");
    (first, second)
}

/// `run` ends with one row for its one statement.
fn one_row(r: &mut Rig, run: &Run) {
    run.select(r, "a", &[1]);
    run.done(r);
}

/// Whether the answer `v` gives any count of statement `i`: its rows, or whether there are more.
fn counts(v: &Value, i: usize) -> bool {
    let set = &v["statements"][i]["result_sets"][0];
    assert!(set["columns"].is_array(), "a result set: {v}");
    set.get("rows").is_some() || set.get("more_rows").is_some()
}

/// Columns named `name` of a type in the schema `finance`, which only shows with the schema.
fn money(name: &str) -> RunEvent {
    RunEvent::Columns { set: 0, columns: vec![Column::new(name, "finance.money", ColumnKind::Other)].into() }
}

/// How many runs were stopped (`CancelMcp`).
fn stops(r: &Rig) -> usize {
    r.count(|c| matches!(c, Command::CancelMcp { .. }))
}

// What an approval lets the client see ---------------------------------------------------------

/// Two requests approved one by one with counts hidden, the second behind the first: counts
/// turned on before the second is sent are in neither answer.
#[test]
fn counts_turned_on_while_an_approved_run_waits_are_not_told() {
    let Some(mut r) = rig(&keys("mcp_counts = false\n")) else { return };
    let (first, second) = two_approved(&mut r, SQL);
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = true\n"));
    one_row(&mut r, &a);
    let b = r.start(tab);
    one_row(&mut r, &b);
    assert!(!counts(&r.answer_to(first).expect("the first is answered"), 0), "the one that ran");
    assert!(!counts(&r.answer_to(second).expect("the second is answered"), 0), "the one that waited");
    assert_eq!((r.answers_to(first), r.answers_to(second)), (1, 1));
}

/// The other way: approved with counts shown, and hidden before the runs end.
#[test]
fn counts_turned_off_while_an_approved_run_waits_are_not_told() {
    let Some(mut r) = rig(&keys("mcp_counts = true\n")) else { return };
    let (first, second) = two_approved(&mut r, SQL);
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = false\n"));
    one_row(&mut r, &a);
    let b = r.start(tab);
    one_row(&mut r, &b);
    assert!(!counts(&r.answer_to(first).unwrap(), 0), "the one that ran");
    assert!(!counts(&r.answer_to(second).unwrap(), 0), "the one that waited");
}

/// The moment a run is sent counts too: counts hidden just then are not told, though they were
/// shown at the approval and are again at the answer.
#[test]
fn counts_hidden_as_an_approved_run_is_sent_are_not_told() {
    let Some(mut r) = rig(&keys("mcp_counts = true\n")) else { return };
    let (_, second) = two_approved(&mut r, SQL);
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = false\n"));
    one_row(&mut r, &a);
    let b = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = true\n"));
    one_row(&mut r, &b);
    assert!(!counts(&r.answer_to(second).expect("answered"), 0));
}

/// With nothing changed the counts are told, also to the one that waited.
#[test]
fn counts_shown_at_the_approval_and_since_are_told() {
    let Some(mut r) = rig(&keys("mcp_counts = true\n")) else { return };
    let (first, second) = two_approved(&mut r, SQL);
    let tab = r.mcp_tab("dev");
    for call in [first, second] {
        let run = r.start(tab);
        one_row(&mut r, &run);
        assert!(counts(&r.answer_to(call).unwrap(), 0));
    }
}

/// Counts turned on while the run waits, for a run of two statements answered at the pause of
/// the second: neither the set of the statement that ended nor the paused one tells any.
#[test]
fn a_paused_answer_keeps_to_the_approval_in_every_result_set() {
    let Some(mut r) = rig(&keys("mcp_counts = false\n")) else { return };
    let (_, second) = two_approved(&mut r, TWO);
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = true\n"));
    a.cancelled(&mut r, &[]);
    let b = r.start(tab);
    b.statement(&mut r, 0, 0..13);
    b.columns(&mut r, 0, &["a"]);
    b.rows(&mut r, 0, &[1, 1]);
    b.result(&mut r, 0, ResultState::Complete);
    b.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 2, ..Summary::default() });
    b.statement(&mut r, 1, 15..28);
    b.columns(&mut r, 1, &["b"]);
    b.rows(&mut r, 1, &[2]);
    b.pause(&mut r, 1);
    let v = r.answer_to(second).expect("answered at the pause");
    assert!(!counts(&v, 0), "the statement that ended before: {v}");
    assert!(!counts(&v, 1), "the one that paused: {v}");
}

/// Schemas shown to the client while an approved run waits do not show in its answer, nor do
/// those hidden meanwhile.
#[test]
fn schemas_changed_while_an_approved_run_waits_stay_hidden() {
    let (hidden, shown) = ("mcp_schemas = [\"public\"]\n", "mcp_schemas = [\"public\", \"finance\"]\n");
    for (was, then) in [(hidden, shown), (hidden, ""), (shown, hidden), ("", hidden)] {
        let Some(mut r) = rig(&keys(was)) else { return };
        let (_, second) = two_approved(&mut r, SQL);
        let tab = r.mcp_tab("dev");
        let a = r.start(tab);
        r.rewrite_config(&keys(then));
        one_row(&mut r, &a);
        let b = r.start(tab);
        b.statement(&mut r, 0, 0..SQL.len());
        b.send(&mut r, money("a"));
        b.statement_done(&mut r, 0, Summary { result_sets: 1, ..Summary::default() });
        b.done(&mut r);
        let v = r.answer_to(second).unwrap();
        assert_eq!(v["statements"][0]["result_sets"][0]["columns"][0]["type"], "money", "{was:?}, then {then:?}");
    }
}

/// A plan goes by the schemas as they were when it was approved, too.
#[test]
fn a_plan_keeps_to_the_schemas_of_its_approval() {
    let (hidden, shown) = ("mcp_schemas = [\"public\"]\n", "mcp_schemas = [\"public\", \"finance\"]\n");
    for (was, then) in [(hidden, shown), (shown, hidden)] {
        let Some(mut r) = rig(&keys(was)) else { return };
        r.request(run(SQL));
        let plan = r.request(Request::Explain { connection: "Shop dev".into(), sql: SQL.into(), note: String::new() });
        on_card(&mut r, "Run");
        on_card(&mut r, "Get plan");
        let tab = r.mcp_tab("dev");
        let a = r.start(tab);
        r.rewrite_config(&keys(then));
        one_row(&mut r, &a);
        let b = r.start(tab);
        let step = |schema: &str, relation: &str| PlanStep {
            depth: 0,
            op: "Seq Scan",
            schema: Some(schema.into()),
            relation: Some(relation.into()),
            index: None,
            rows: None,
            cost: None,
        };
        b.send(&mut r, RunEvent::Explained(Ok(vec![step("finance", "ledger"), step("public", "orders")])));
        b.done(&mut r);
        let v = r.answer_to(plan).expect("the plan is answered");
        assert!(!v.to_string().contains("ledger") && !v.to_string().contains("finance"), "{was:?}, then {then:?}: {v}");
        assert_eq!(v["plan"][1]["relation"]["name"], "orders", "{v}");
    }
}

/// A run the engine refused as busy waits for the tab again, and keeps to its approval.
#[test]
fn a_busy_retry_keeps_the_limits_of_the_approval() {
    let Some(mut r) = rig(&keys("mcp_counts = false\n")) else { return };
    let long = r.request(run("SELECT x FROM big"));
    on_card(&mut r, "Run");
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    a.statement(&mut r, 0, 0..a.sql.len());
    a.columns(&mut r, 0, &["x"]);
    a.rows(&mut r, 0, &[1, 2, 3]);
    a.pause(&mut r, 0);
    assert!(r.answer_to(long).is_some());
    let c = r.request(run(SQL));
    on_card(&mut r, "Run");
    assert_eq!(r.sent_mcp_runs(tab).len(), 2, "sent while the tab looks paused");
    // The engine took the grid's fetch first.
    a.fetched(&mut r, 0);
    r.refuse_mcp_busy(tab);
    r.rewrite_config(&keys("mcp_counts = true\n"));
    a.rows(&mut r, 0, &[4]);
    a.pause(&mut r, 0);
    a.cancelled(&mut r, &[0]);
    let b = r.start(tab);
    assert_eq!(b.sql, SQL);
    one_row(&mut r, &b);
    assert!(!counts(&r.answer_to(c).unwrap(), 0));
    assert_eq!(r.answers_to(c), 1);
}

/// An edited request goes by what the card stood for when Edit was pressed and by the profile
/// when Ctrl+Enter ran it: counts hidden at either are not told.
#[test]
fn an_edited_run_keeps_to_the_card_and_to_the_moment_it_was_run() {
    let (on, off) = ("mcp_counts = true\n", "mcp_counts = false\n");
    for (card, run_at, answer) in [(off, on, on), (on, off, on), (on, on, off)] {
        let Some(mut r) = rig(&keys(card)) else { return };
        // Something runs already, so the edited one waits for the tab once it is approved.
        r.request(run(SQL));
        on_card(&mut r, "Run");
        let tab = r.mcp_tab("dev");
        let a = r.start(tab);
        let c = r.request(run(SQL));
        on_card(&mut r, "Edit");
        r.rewrite_config(&keys(run_at));
        r.active_editor_mut().set_text("SELECT 3 AS c");
        r.key(NamedKey::Enter, M::CONTROL);
        r.rewrite_config(&keys(answer));
        one_row(&mut r, &a);
        let b = r.start(tab);
        assert_eq!(b.sql, "SELECT 3 AS c");
        one_row(&mut r, &b);
        assert!(!counts(&r.answer_to(c).unwrap(), 0), "on the card {card:?}, run at {run_at:?}, answered at {answer:?}");
    }
}

// What a grant lets the client see -------------------------------------------------------------

/// A grant given with counts hidden covers later requests as before once they are shown, with
/// no card and no counts; one given with them follows the profile below that.
#[test]
fn a_grant_covers_no_more_than_the_client_saw_when_it_was_given() {
    let (on, off) = ("mcp_counts = true\n", "mcp_counts = false\n");
    for (given, then, told) in [(off, on, false), (on, off, false), (on, on, true)] {
        let Some(mut r) = rig(&keys(given)) else { return };
        let dev = r.conns().get("dev").unwrap();
        assert!(r.grant(&dev, GrantFor::Session));
        r.rewrite_config(&keys(then));
        let c = r.request(run(SQL));
        assert_eq!(r.mcp_waiting(), 0, "covered, no card");
        let a = r.start(r.mcp_tab("dev"));
        one_row(&mut r, &a);
        assert_eq!(counts(&r.answer_to(c).unwrap(), 0), told, "given with {given:?}, asked with {then:?}");
    }
}

/// Counts hidden as a covered request comes and shown again before it is sent stay hidden for it,
/// though the grant was given with them.
#[test]
fn a_covered_request_keeps_to_the_profile_it_came_under() {
    let Some(mut r) = rig(&keys("mcp_counts = true\n")) else { return };
    let dev = r.conns().get("dev").unwrap();
    assert!(r.grant(&dev, GrantFor::Session));
    r.request(run(SQL));
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("mcp_counts = false\n"));
    let c = r.request(run(SQL));
    r.rewrite_config(&keys("mcp_counts = true\n"));
    one_row(&mut r, &a);
    let b = r.start(tab);
    one_row(&mut r, &b);
    assert!(!counts(&r.answer_to(c).unwrap(), 0));
    let d = r.request(run(SQL));
    let e = r.start(tab);
    one_row(&mut r, &e);
    assert!(counts(&r.answer_to(d).unwrap(), 0), "one that comes after goes by the grant again");
}

// Where an approval lets it run ----------------------------------------------------------------

/// The profile moved to another host, or to another login on the same one.
fn moves() -> [(&'static str, String); 2] {
    [("host", profile("other-db", "reader", "")), ("login", profile("db", "somebody", ""))]
}

/// A request approved for one place and waiting for its tab does not run at another: it is
/// refused as the profile moves, and nothing of it is sent.
#[test]
fn an_approved_run_does_not_follow_the_profile_elsewhere() {
    for (what, moved) in moves() {
        let Some(mut r) = rig(&keys("")) else { return };
        let (first, second) = two_approved(&mut r, SQL);
        let tab = r.mcp_tab("dev");
        let a = r.start(tab);
        r.rewrite_config(&moved);
        assert_eq!(r.answer_to(second).expect("answered at the move")["refused"], PROFILE_CHANGED, "another {what}");
        a.cancelled(&mut r, &[]);
        assert_eq!(r.sent_mcp_runs(tab).len(), 1, "another {what}: the one that waited is not sent");
        assert_eq!((r.answers_to(first), r.answers_to(second)), (1, 1));
    }
}

/// A run under way when its connection moves is refused and stopped, sent or started, and what
/// it still tells answers nothing. The next request runs on a session of the new place.
#[test]
fn a_run_under_way_is_stopped_when_its_connection_moves() {
    for (what, moved) in moves() {
        for started in [false, true] {
            let Some(mut r) = rig(&keys("")) else { return };
            let c = r.request(run(SQL));
            on_card(&mut r, "Run");
            let tab = r.mcp_tab("dev");
            let mut going = None;
            if started {
                let a = r.start(tab);
                a.statement(&mut r, 0, 0..SQL.len());
                a.columns(&mut r, 0, &["a"]);
                going = Some(a);
            }
            r.rewrite_config(&moved);
            let how = format!("another {what}, started {started}");
            assert_eq!(r.answer_to(c).expect("answered at the move")["refused"], PROFILE_CHANGED, "{how}");
            assert_eq!(stops(&r), 1, "{how}: the engine is to stop it");
            match going {
                Some(a) => {
                    a.rows(&mut r, 0, &[1]);
                    a.result(&mut r, 0, ResultState::Complete);
                    a.cancelled(&mut r, &[]);
                }
                None => assert!(r.start(tab).ended, "{how}: it ends as it starts"),
            }
            assert_eq!(r.answers_to(c), 1, "{how}");

            let next = r.request(run(SQL));
            on_card(&mut r, "Run");
            assert_eq!(r.opens(tab), 2, "{how}: a session of the new place");
            let b = r.start(tab);
            one_row(&mut r, &b);
            assert_eq!(r.answer_to(next).unwrap()["statements"][0]["outcome"], "ok", "{how}");
        }
    }
}

/// A run stopped because its connection moved is stopped before the engine hears of the new
/// place, so it cannot open its session there. So is one whose connection was closed to runs in
/// the same edit, which the client hears as such.
#[test]
fn a_moved_run_is_stopped_before_the_engine_learns_the_new_place() {
    let moved = profile("other-db", "reader", "");
    for (file, why) in [
        (moved.clone(), PROFILE_CHANGED),
        (moved.replace("\"run\"", "\"schema\""), refusal::NEEDS_RUN),
        (moved.replace("\"run\"", "\"off\""), refusal::NOT_OPEN_TO_MCP),
    ] {
        let Some(mut r) = rig(&keys("")) else { return };
        let c = r.request(run(SQL));
        on_card(&mut r, "Run");
        let before = r.rec.0.lock().unwrap().len();
        r.rewrite_config(&file);
        assert_eq!((r.answer_to(c).expect("answered")["refused"].as_str(), r.answers_to(c), stops(&r)), (Some(why), 1, 1), "{file}");
        let sent = r.rec.0.lock().unwrap();
        let at = |f: &dyn Fn(&Command) -> bool| sent[before..].iter().position(f).expect("sent");
        assert!(at(&|c| matches!(c, Command::CancelMcp { .. })) < at(&|c| matches!(c, Command::SetConfig { .. })), "{file}");
    }
}

/// The MCP tab still holds the paused, answered result of a run at the old place when the user
/// approves a request on a card that stands for the new one: the old session is ended first, and
/// the run goes to a session of the new place, never to the old one.
#[test]
fn a_run_approved_after_a_move_never_runs_on_the_old_session() {
    let Some(mut r) = rig(&keys("")) else { return };
    let long = r.request(run("SELECT x FROM big"));
    on_card(&mut r, "Run");
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    a.statement(&mut r, 0, 0..a.sql.len());
    a.columns(&mut r, 0, &["x"]);
    a.rows(&mut r, 0, &[1, 2, 3]);
    a.pause(&mut r, 0);
    assert!(r.answer_to(long).is_some());
    r.rewrite_config(&profile("other-db", "reader", ""));
    assert_eq!(r.answers_to(long), 1, "answered before the move: nothing more is said of it");
    assert_eq!((r.opens(tab), stops(&r)), (1, 0), "the user reads on in the paused result");

    let c = r.request(run(SQL));
    let d = r.request(run(SQL));
    on_card(&mut r, "Run");
    on_card(&mut r, "Run");
    assert_eq!(r.sent_mcp_runs(tab).len(), 1, "not sent to the old session");
    assert_eq!(stops(&r), 1, "which is asked to end its result, once");
    assert!(r.answer_to(c).is_none() && r.answer_to(d).is_none(), "both wait for the new session");
    a.cancelled(&mut r, &[0]);
    assert_eq!((r.opens(tab), r.sent_mcp_runs(tab).len()), (2, 2), "a new session, then the run");
    for call in [c, d] {
        let b = r.start(tab);
        assert_eq!(b.session, r.session_of(tab), "on the new session");
        one_row(&mut r, &b);
        assert_eq!(r.answer_to(call).unwrap()["statements"][0]["outcome"], "ok");
        assert_eq!(r.answers_to(call), 1);
    }
}

/// The SQL being edited was put there from a card that stood for the old place: Ctrl+Enter does
/// not run it at the new one. The client is told, and so is the user.
#[test]
fn an_edited_request_does_not_run_where_its_card_did_not_say() {
    for (what, moved) in moves() {
        let Some(mut r) = rig(&keys("")) else { return };
        let c = r.request(run(SQL));
        on_card(&mut r, "Edit");
        r.rewrite_config(&moved);
        r.key(NamedKey::Enter, M::CONTROL);
        assert_eq!(r.answer_to(c).expect("answered")["refused"], PROFILE_CHANGED, "another {what}");
        assert!(r.sent_mcp_runs(r.mcp_tab("dev")).is_empty(), "another {what}: nothing is sent");
        assert!(r.notice().is_some_and(|n| n.starts_with("Not run: ")), "another {what}: {:?}", r.notice());
        assert_eq!(r.active_editor_mut().text(), SQL, "the text stays");
    }
}

/// The user said nothing yet of a request on the card: it goes on waiting when its connection
/// moves, the card says that it moved, and approved there it runs at the new place.
#[test]
fn a_request_on_the_card_waits_on_when_its_connection_moves() {
    let Some(mut r) = rig(&keys("")) else { return };
    let c = r.request(run(SQL));
    r.open_card();
    r.rewrite_config(&profile("other-db", "reader", ""));
    assert!(r.answer_to(c).is_none());
    assert!(r.card().unwrap().card.facts.iter().any(|f| f.label == "Changed"));
    on_card(&mut r, "Run");
    let a = r.start(r.mcp_tab("dev"));
    one_row(&mut r, &a);
    assert_eq!(r.answer_to(c).unwrap()["statements"][0]["outcome"], "ok");
}

/// The environment alone is no other place: a run approved on its card runs when the connection
/// is called production meanwhile, which asks for a card for each run, and this one had its own.
#[test]
fn an_approved_run_still_runs_when_only_the_environment_changes() {
    let Some(mut r) = rig(&keys("")) else { return };
    let (first, second) = two_approved(&mut r, SQL);
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    r.rewrite_config(&keys("").replace("env = \"dev\"", "env = \"prod\""));
    for (call, run) in [(first, Some(a)), (second, None)] {
        let run = run.unwrap_or_else(|| r.start(tab));
        one_row(&mut r, &run);
        assert_eq!(r.answer_to(call).unwrap()["statements"][0]["outcome"], "ok");
    }
    assert_eq!((r.mcp_waiting(), stops(&r)), (0, 0));
}

// What the engine or the schema still works on ---------------------------------------------------

/// The jobs of `check_sql` and `describe` the engine was given, in order.
fn jobs(r: &Rig) -> Vec<u64> {
    let sent = r.rec.0.lock().unwrap();
    let of = |c: &Command| match c {
        Command::ForClient { command, .. } => match **command {
            Command::Check { job, .. } | Command::Describe { job, .. } => Some(job),
            _ => None,
        },
        _ => None,
    };
    sent.iter().filter_map(of).collect()
}

/// A `check_sql` and a `describe` with the engine when their connection moves are refused at the
/// move, however long the old server takes, and what it says then answers nothing.
#[test]
fn checks_and_descriptions_end_when_their_connection_moves() {
    for (what, moved) in moves() {
        let Some(mut r) = rig(&keys("")) else { return };
        let check = r.request(Request::CheckSql { connection: "Shop dev".into(), sql: SQL.into() });
        let describe = r.request(Request::Describe { connection: "Shop dev".into(), filter: None, page: 0 });
        r.rewrite_config(&moved);
        for call in [check, describe] {
            assert_eq!(r.answer_to(call).expect("answered at the move")["refused"], PROFILE_CHANGED, "another {what}");
        }
        let gone = || DbError::new(Stage::Query, "gone");
        let [a, b] = jobs(&r)[..] else { panic!("two jobs") };
        r.event(Event::Checked { job: a, result: Err(gone()) });
        r.event(Event::Described { job: b, result: Err(gone()) });
        assert_eq!((r.answers_to(check), r.answers_to(describe)), (1, 1), "another {what}");
    }
}

/// A workspace open to MCP runs.
fn logs(workspace: char, tenant: &str) -> String {
    let id = format!("{0}-2222-4222-8222-{1}", workspace.to_string().repeat(8), workspace.to_string().repeat(12));
    format!("[[connection]]\nid = \"logs\"\nname = \"Shop logs\"\nengine = \"azure-logs\"\nworkspace = \"{id}\"\ntenant = \"{tenant}\"\nmcp = \"run\"\n")
}

/// The schema levels asked for the client's requests, in order.
fn client_loads(r: &Rig) -> Vec<SchemaRequest> {
    let sent = r.rec.0.lock().unwrap();
    let of = |c: &Command| match c {
        Command::ForClient { command, .. } => match &**command {
            Command::LoadSchema { request, .. } => Some(request.clone()),
            _ => None,
        },
        _ => None,
    };
    sent.iter().filter_map(of).collect()
}

/// The engine answers `loads` for connection `id`: the table's columns, and no functions.
fn tables_come(r: &mut Rig, id: &str, loads: &[SchemaRequest]) {
    let message =
        ColumnInfo { name: "Message".into(), type_name: "string".into(), kind: ColumnKind::Text, nullable: true, key: KeyKind::None, description: None };
    for request in loads {
        let part = match request {
            SchemaRequest::Columns { .. } => SchemaPart::Columns(vec![message.clone()]),
            SchemaRequest::Routines { .. } => SchemaPart::Routines(vec![]),
            other => panic!("{other:?}"),
        };
        r.schema_part(id, request.clone(), part);
    }
}

/// KQL requests waiting for the tables they read are refused when the workspace or its login
/// changes. The old one's tables coming late answer none of them again and bring none back; a
/// request asked anew loads the new one's and goes on.
#[test]
fn a_kql_request_waiting_for_its_tables_ends_when_its_connection_moves() {
    for (what, moved) in [("workspace", logs('c', "shop.example")), ("login", logs('b', "other.example"))] {
        let Some(mut r) = rig(&logs('b', "shop.example")) else { return };
        let kql = || String::from("AppTraces | take 1");
        let calls = [
            r.request(Request::Run { connection: "Shop logs".into(), sql: kql(), note: String::new(), timespan: None }),
            r.request(Request::CheckSql { connection: "Shop logs".into(), sql: kql() }),
            r.request(Request::Propose { connection: "Shop logs".into(), sql: kql(), note: String::new(), timespan: None }),
        ];
        let old = client_loads(&r);
        assert!(!old.is_empty() && calls.iter().all(|c| r.answer_to(*c).is_none()), "each waits for its tables");
        let tabs = r.tabs().len();
        r.rewrite_config(&moved);
        for c in calls {
            assert_eq!(r.answer_to(c).unwrap_or_else(|| panic!("another {what}: answered at the move"))["refused"], PROFILE_CHANGED);
        }
        tables_come(&mut r, "logs", &old);
        assert_eq!(calls.map(|c| r.answers_to(c)), [1, 1, 1], "another {what}: answered once");
        assert_eq!((r.mcp_waiting(), r.tabs().len(), jobs(&r).len()), (0, tabs, 0), "another {what}: none goes on");

        r.request(Request::Run { connection: "Shop logs".into(), sql: kql(), note: String::new(), timespan: None });
        let new = client_loads(&r).split_off(old.len());
        assert!(!new.is_empty(), "the new one's tables are asked for");
        tables_come(&mut r, "logs", &new);
        assert_eq!(r.mcp_waiting(), 1, "it waits for the card");
    }
}

// A connection the Azure view lists ------------------------------------------------------------

/// A second subscription of the tenant, which another account reads.
const SUB_2: &str = "33333333-3333-4333-8333-333333333333";

/// The listing's part of subscription `sub`, with the App Insights resource `shop-ai` in it.
fn shop_ai_in(sub: &str) -> PartAnswer {
    let mut app = AzItem::new(ItemKind::App);
    app.arm_id = format!("/subscriptions/{sub}/resourceGroups/shop/providers/microsoft.insights/components/shop-ai");
    app.name = "shop-ai".into();
    app.resource_group = "shop".into();
    app.subscription = sub.into();
    app.target = Some(APP.into());
    PartAnswer {
        tenant: TENANT.into(),
        query: Query::Monitor,
        asked: vec![SUB.into(), SUB_2.into()],
        named: vec![SUB.into(), SUB_2.into()],
        items: vec![app],
        cut: false,
        error: None,
        problems: Vec::new(),
        tenants: Vec::new(),
        server: None,
    }
}

/// The app with a listing under way that has `shop-ai` in the first subscription, open to runs,
/// and that listing's number.
fn listed() -> Option<(Rig, u64)> {
    listed_with("")
}

/// [`listed`], with `more` set for the whole view.
fn listed_with(more: &str) -> Option<(Rig, u64)> {
    let file = format!("[azure.global]\nmcp = \"run\"\nmcp_tenants = [\"{TENANT}\"]\n{more}");
    let mut r = Rig::builder().connections(&file).mcp("/home/me/shop").scripted()?;
    r.chord("m", M::CONTROL | M::SHIFT);
    let list = listing(&r);
    let mut both: AzAccounts = accounts();
    let mut other = both.subscriptions[0].clone();
    (other.id, other.account.name, other.default) = (SUB_2.into(), "bob@contoso.com".into(), false);
    both.subscriptions.push(other);
    r.event(Event::AzureListed { list, result: Ok(both) });
    r.event(Event::AzurePartListed { list, part: Box::new(shop_ai_in(SUB)) });
    Some((r, list))
}

/// Parts of listing `list` come, the last one with `shop-ai` in the second subscription and so
/// under another account. The tabs, the engine and an open card follow at most once a second,
/// and did with the first part; the next command takes the profiles along to the engine, unless
/// it stops a run.
fn moves_in_the_listing(r: &mut Rig, list: u64) {
    for _ in 0..2 {
        r.event(Event::AzurePartListed { list, part: Box::new(shop_ai_in(SUB)) });
    }
    let account = |r: &Rig| r.conns().get(APP_CONN).and_then(|c| c.account.clone());
    assert_eq!(account(r).as_deref(), Some("ann@contoso.com"));
    let told = commands(&r.rec, "SetConfig").len();
    r.event(Event::AzurePartListed { list, part: Box::new(shop_ai_in(SUB_2)) });
    assert_eq!(account(r).as_deref(), Some("bob@contoso.com"));
    assert_eq!(commands(&r.rec, "SetConfig").len(), told, "neither the engine nor the tabs know yet");
}

fn traces() -> Request {
    Request::Run { connection: "shop-ai".into(), sql: "traces | take 1".into(), note: String::new(), timespan: None }
}

/// A card that still stands for the account of before, as the listing just moved the connection
/// to another one, approves nothing there: the request is refused and nothing of it is sent.
#[test]
fn a_card_a_listing_left_behind_approves_nothing_elsewhere() {
    let Some((mut r, list)) = listed() else { return };
    let c = r.request(traces());
    let loads = client_loads(&r);
    tables_come(&mut r, APP_CONN, &loads);
    r.open_card();
    r.wait_armed();
    moves_in_the_listing(&mut r, list);
    assert!(r.answer_to(c).is_none(), "nobody approved it yet: it waits on");
    r.press("Run");
    assert_eq!(r.answer_to(c).expect("answered")["refused"], PROFILE_CHANGED);
    assert_eq!((commands(&r.rec, "McpRun").len(), r.answers_to(c)), (0, 1));
}

/// A listing moves a connection while the user looks at another window and thinks the grant there
/// holds. The requests it covered wait for the card now, which the user is told as of any other
/// that waits: once, however many they are and whether the tabs follow with that part of the
/// listing or later. Not if the user looks at the window, where the badge shows it.
#[test]
fn a_request_that_goes_back_to_the_card_is_told_to_a_user_elsewhere() {
    for (front, later) in [(false, false), (false, true), (true, false)] {
        let Some((mut r, list)) = listed_with("env = \"dev\"\n") else { return };
        let told = r.notifications();
        assert!(r.grant(&r.conns().get(APP_CONN).unwrap(), GrantFor::Session));
        r.window_focus_at(front, r.now());
        r.request(traces());
        let loads = client_loads(&r);
        tables_come(&mut r, APP_CONN, &loads);
        let a = r.start(r.mcp_tab(APP_CONN));
        a.statement(&mut r, 0, 0..15);
        let calls = [r.request(traces()), r.request(traces())];
        assert_eq!((r.mcp_waiting(), told.lock().unwrap().len()), (0, 0), "the grant covers them");

        if later {
            moves_in_the_listing(&mut r, list);
        } else {
            r.pass(Duration::from_secs(2));
            r.event(Event::AzurePartListed { list, part: Box::new(shop_ai_in(SUB_2)) });
        }
        assert_eq!(r.mcp_waiting(), 2);
        assert!(calls.iter().all(|c| r.answer_to(*c).is_none()), "they wait for the user");
        let once: &[&str] = if front { &[] } else { &["shop-ai"] };
        assert_eq!(*told.lock().unwrap(), once, "front {front}, later {later}");
        r.event(Event::AzureListDone { list });
        assert_eq!(*told.lock().unwrap(), once, "at the listing's end; front {front}, later {later}");
    }
}

/// A request that comes after the listing moved the connection has a card for the new place, and
/// runs there once approved, though the MCP tab is still open on the old one: that tab connects
/// anew first, also from a paused result.
#[test]
fn a_run_approved_for_the_new_place_waits_for_no_later_part() {
    for paused in [false, true] {
        let Some((mut r, list)) = listed() else { return };
        r.request(traces());
        let loads = client_loads(&r);
        tables_come(&mut r, APP_CONN, &loads);
        on_card(&mut r, "Run");
        let tab = r.mcp_tab(APP_CONN);
        let a = r.start(tab);
        if paused {
            a.statement(&mut r, 0, 0..15);
            a.columns(&mut r, 0, &["a"]);
            a.rows(&mut r, 0, &[1]);
            a.pause(&mut r, 0);
        } else {
            one_row(&mut r, &a);
        }
        let opened = r.opens(tab);
        moves_in_the_listing(&mut r, list);
        let c = r.request(traces());
        let loads = client_loads(&r)[loads.len()..].to_vec();
        tables_come(&mut r, APP_CONN, &loads);
        on_card(&mut r, "Run");
        if paused {
            a.cancelled(&mut r, &[0]);
        }
        assert!(r.answer_to(c).is_none(), "paused {paused}: {:?}", r.answer_to(c));
        assert_eq!((r.opens(tab), r.sent_mcp_runs(tab).len()), (opened + 1, 2), "paused {paused}: on a new session");
        let account = r.rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
            Command::SetConfig { connections, .. } => connections.iter().find(|c| c.id == APP_CONN).and_then(|c| c.account.clone()),
            _ => None,
        });
        assert_eq!(account.as_deref(), Some("bob@contoso.com"), "the engine knows the new place first");
        let b = r.start(tab);
        one_row(&mut r, &b);
        assert_eq!(r.answer_to(c).expect("answered")["statements"][0]["outcome"], "ok", "paused {paused}");
    }
}

/// What is under way on a connection ends as the listing moves it, also before the tabs and the
/// engine follow: a run that is going, one approved behind it, and one waiting for its tables.
#[test]
fn what_is_under_way_ends_as_a_listing_moves_its_connection() {
    let Some((mut r, list)) = listed() else { return };
    let first = r.request(traces());
    let parked = client_loads(&r);
    tables_come(&mut r, APP_CONN, &parked);
    let second = r.request(traces());
    on_card(&mut r, "Run");
    on_card(&mut r, "Run");
    let tab = r.mcp_tab(APP_CONN);
    let a = r.start(tab);
    let waits = r.request(Request::CheckSql { connection: "shop-ai".into(), sql: "requests | take 1".into() });
    assert!(client_loads(&r).len() > parked.len(), "its table is asked for");
    moves_in_the_listing(&mut r, list);
    for call in [first, second, waits] {
        assert_eq!(r.answer_to(call).expect("answered at the move")["refused"], PROFILE_CHANGED);
    }
    assert_eq!(stops(&r), 1);
    a.cancelled(&mut r, &[]);
    assert_eq!((r.sent_mcp_runs(tab).len(), [first, second, waits].map(|c| r.answers_to(c))), (1, [1, 1, 1]));
}

// The planner's estimate ----------------------------------------------------------------------

/// The estimates asked of the engine, each with its job and the SQL planned.
fn planned(r: &Rig) -> Vec<(u64, String)> {
    let cmds = r.rec.0.lock().unwrap();
    cmds.iter()
        .filter_map(|c| match c {
            Command::ForClient { command, .. } => match &**command {
                Command::Estimate { job, sql, .. } => Some((*job, sql.clone())),
                _ => None,
            },
            Command::Estimate { .. } => panic!("in nobody's name: {c:?}"),
            _ => None,
        })
        .collect()
}

/// Planning can call functions, so nothing of a request is planned before the user approved it,
/// whatever they or the client do with its card.
#[test]
fn a_request_nobody_approved_is_not_planned() {
    let Some(mut r) = rig(&keys("")) else { return };
    let first = r.request(run(SQL));
    r.open_card();
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    // The client takes it back, so the card shows the next one by itself.
    let second = r.request(run("SELECT 2 AS b"));
    r.request(Request::Cancel { call: first });
    assert_eq!(r.card().map(|c| c.call.call), Some(second));
    r.key(NamedKey::Tab, NONE);
    on_card(&mut r, "Reject");
    r.request(run("SELECT 3 AS c"));
    on_card(&mut r, "Edit");
    assert_eq!(planned(&r), []);
}

/// Once the first statement of an approved run has started its estimate is asked for, of the SQL
/// that runs, and shows in the run's messages. The client hears nothing of it.
#[test]
fn an_approved_run_shows_its_estimate() {
    let Some(mut r) = rig(&keys("")) else { return };
    let c = r.request(run(SQL));
    on_card(&mut r, "Run");
    assert_eq!(planned(&r), [], "the engine may still refuse the run");
    let tab = r.mcp_tab("dev");
    let a = r.start(tab);
    a.statement(&mut r, 0, 0..SQL.len());
    let [(job, sql)] = &planned(&r)[..] else { panic!("one estimate: {:?}", planned(&r)) };
    assert_eq!(sql, SQL);
    r.event(Event::Estimated { job: *job, result: Ok(Some(kvero_engine::Estimate { rows: Some(1200.0), cost: Some(35.4) })) });
    let said = |r: &Rig| r.tabs().iter().find(|t| t.id() == tab).unwrap().messages().lines.iter().filter(|l| l.text.contains("estimate")).count();
    assert!(r.tabs().iter().find(|t| t.id() == tab).unwrap().messages().lines.iter().any(|l| l.text == "The planner's estimate: about 1,200 rows · cost 35"));
    one_row(&mut r, &a);
    let v = r.answer_to(c).expect("answered");
    assert!(!v.to_string().contains("1200") && !v.to_string().contains("estimate"), "{v}");
    assert_eq!(v["statements"][0]["messages"], 0, "nor that there was a message: {v}");

    // One that comes when the next run shows is of no run on screen.
    r.request(run("SELECT 2 AS b"));
    on_card(&mut r, "Run");
    let b = r.start(tab);
    one_row(&mut r, &b);
    let late = planned(&r)[1].0;
    r.request(run("SELECT 3 AS c"));
    on_card(&mut r, "Run");
    r.start(tab);
    r.event(Event::Estimated { job: late, result: Ok(Some(kvero_engine::Estimate { rows: Some(7.0), cost: None })) });
    assert_eq!(said(&r), 0);
}

/// The estimate is planned on a session of its own. Asked for while the run's session connects, it
/// would connect beside it: two questions for one password, and two failed logins with a wrong
/// one. So nothing is planned until the first statement goes out, nor for a run that never gets
/// that far, and a run of several statements is planned once.
#[test]
fn a_run_is_planned_once_its_session_is_open() {
    let Some(mut r) = rig(&keys("")) else { return };
    let c = r.request(run(TWO));
    on_card(&mut r, "Run");
    let tab = r.mcp_tab("dev");
    let a = r.begin(tab);
    a.state(&mut r, TabState::Connecting);
    assert_eq!(planned(&r), [], "the run waits for its session");
    a.failed(&mut r, DbError::new(Stage::Login, "password authentication failed"));
    assert!(r.answer_to(c).is_some());
    assert_eq!(planned(&r), [], "it never had one");

    r.request(run(TWO));
    on_card(&mut r, "Run");
    let a = r.start(tab);
    assert_eq!(planned(&r), []);
    for (i, range) in [0..13, 15..28].into_iter().enumerate() {
        a.statement(&mut r, i, range);
        a.statement_done(&mut r, i, Summary::default());
        assert_eq!(planned(&r).iter().map(|(_, sql)| sql.as_str()).collect::<Vec<_>>(), [TWO], "statement {i}");
    }
}

/// The estimate goes with the place the user approved the run for: the engine plans nothing at
/// another one.
#[test]
fn an_estimate_names_the_place_it_was_approved_for() {
    let Some(mut r) = rig(&keys("")) else { return };
    r.request(run(SQL));
    on_card(&mut r, "Run");
    let approved = fingerprint(&r.conns().get("dev").unwrap(), &[]);
    let a = r.start(r.mcp_tab("dev"));
    a.statement(&mut r, 0, 0..SQL.len());
    let targets: Vec<u64> = r.rec.0.lock().unwrap().iter().filter_map(estimate_target).collect();
    assert_eq!(targets, [approved]);
}

fn estimate_target(c: &Command) -> Option<u64> {
    let Command::ForClient { command, .. } = c else { return None };
    if let Command::Estimate { target, .. } = &**command { Some(*target) } else { None }
}

/// An edited request is planned as edited. What a grant runs and what only gets its plan are not
/// planned for an estimate: nobody looks at the one, and the other is a plan.
#[test]
fn only_runs_the_user_approved_one_by_one_are_estimated() {
    let Some(mut r) = rig(&keys("")) else { return };
    r.request(run(SQL));
    on_card(&mut r, "Edit");
    let tab = r.mcp_tab("dev");
    let i = r.tabs().iter().position(|t| t.id() == tab).unwrap();
    r.editor_mut(i).set_text("SELECT 5 AS edited");
    r.key(NamedKey::Enter, M::CONTROL);
    let a = r.start(tab);
    one_row(&mut r, &a);
    assert_eq!(planned(&r).iter().map(|(_, sql)| sql.as_str()).collect::<Vec<_>>(), ["SELECT 5 AS edited"]);

    r.request(Request::Explain { connection: "Shop dev".into(), sql: SQL.into(), note: String::new() });
    on_card(&mut r, "Get plan");
    let a = r.start(tab);
    a.done(&mut r);
    r.request(run(SQL));
    r.open_card();
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    on_card(&mut r, "Run");
    let a = r.start(tab);
    one_row(&mut r, &a);
    assert_eq!(planned(&r).len(), 2, "the run the grant was given with had a card");
    r.request(run("SELECT 6 AS covered"));
    let a = r.start(tab);
    one_row(&mut r, &a);
    assert_eq!((planned(&r).len(), r.mcp_waiting()), (2, 0), "covered by the grant");
}
