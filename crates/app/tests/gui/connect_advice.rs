//! What a failed connect says to check: one sentence under the server's own error, in the
//! messages after a run and in the connection form's test.

use super::*;
use kvero_core::driver::Obstacle;

/// The texts of the active tab's messages.
fn messages(r: &Rig) -> Vec<String> {
    r.messages(r.tab_id())
}

/// A connection to a port of this machine nothing listens on.
fn closed_port() -> String {
    // Bound and let go of again.
    let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    format!("[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\nuser = \"report\"\ntls = \"off\"\n")
}

/// A run on a connection that is refused has the error as the system gave it, and under it what
/// to check.
#[test]
fn a_refused_run_says_what_to_check() {
    let Some(mut r) = Rig::builder().connections(&closed_port()).start() else { return };
    r.run_to_end("SELECT 1");
    let m = messages(&r);
    let [error, advice, ..] = m.as_slice() else { panic!("{m:?}") };
    assert!(error.starts_with("Error: connection to the database: cannot connect to 127.0.0.1:"), "{error}");
    assert_eq!(advice, "Nothing listens on that port: check the port, and that the server runs.");
    assert!(!error.contains(advice.as_str()), "the error stays the system's: {error}");
}

/// The form's test has both under the step that failed, and behind an SSH host the advice looks
/// from there.
#[test]
fn a_failed_test_says_what_to_check() {
    let ssh = "[ssh.jump]\nhost = \"jump.acme.example\"\n\n";
    let behind = "[[connection]]\nid = \"far\"\nname = \"Far\"\nengine = \"postgres\"\nhost = \"db.internal\"\nuser = \"report\"\nssh = \"jump\"\n";
    let Some(mut r) = Rig::builder().connections(&format!("{ssh}{}\n{behind}", closed_port())).scripted() else { return };
    let cases = [
        ("pg", Stage::Tcp, "cannot connect to 127.0.0.1:5432: Connection refused (os error 111)", "Nothing listens on that port: check the port"),
        (
            "far",
            Stage::Channel,
            "Channel to db.internal:5432 through SSH host jump.acme.example:22: connect failed: Connection refused",
            "came from the SSH host's side",
        ),
    ];
    for (i, (id, stage, error, advice)) in cases.into_iter().enumerate() {
        r.sidebar_select(Row::Conn { id: id.into(), grouped: false });
        r.key(NamedKey::F2, NONE);
        r.tab_to::<ConnForm>("Test");
        r.key(NamedKey::Space, NONE);
        let e = DbError::new(stage, error).with_blocked(kvero_core::driver::Blocked::Database).with_obstacle(Some(Obstacle::Refused));
        r.event(Event::TestDone { test: i as u64 + 1, result: Err(e) });
        let steps = r.modal::<ConnForm>().steps();
        let failed = steps.iter().find(|s| s.state == StepState::Failed).unwrap_or_else(|| panic!("{steps:?}"));
        let detail = failed.detail.as_deref().unwrap();
        let (first, second) = detail.split_once('\n').unwrap_or_else(|| panic!("{detail:?}"));
        assert_eq!(first, error);
        assert!(second.contains(advice), "{second}");
        r.key(NamedKey::Escape, NONE);
    }
}

/// An error of the SQL itself gets no advice.
#[test]
fn an_error_of_the_sql_is_left_as_it_is() {
    let Some(mut r) = Rig::builder().connections(&closed_port()).scripted() else { return };
    r.set_sql("SELECT x");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let tab = r.tab_id();
    r.start(tab).failed(&mut r, DbError::new(Stage::Query, "column \"x\" does not exist"));
    assert_eq!(messages(&r).len(), 1, "{:?}", messages(&r));
}
