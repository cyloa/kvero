//! A connection or an SSH profile that logs in somewhere else now (`kvero_core::targets`): one
//! the user moved in our own forms takes its kept passwords along, one that moved in
//! `connections.toml` does not. That the engine sends nothing to the new place is in
//! `crates/engine/tests/moved_logins.rs`, what the question says in `prompts.rs`.

use kvero_core::config::{Connection, SshProfile};
use kvero_core::secrets::{Lookup, Secret};
use kvero_core::targets::{Credential, Moved, Place, Target};

use super::*;

const SHOP: &str = "[ssh.jump]\nhost = \"jump.example\"\nuser = \"tester\"\nauth = \"password\"\n\n\
[[connection]]\nid = \"shop\"\nname = \"Shop\"\nengine = \"postgres\"\nssh = \"jump\"\nhost = \"old.example\"\nuser = \"app\"\n";

/// Whether the database password and the SSH password are handed out for where the profiles, as
/// the window has them, go to.
fn fits(r: &Rig, secrets: &Secrets) -> (bool, bool) {
    let (connections, ssh): (&[Connection], &[SshProfile]) = (r.conns().profiles(), r.conns().file.ssh_profiles());
    let fits = |key, target| matches!(secrets.lookup(&key, &target), Lookup::Fits(_));
    (fits(SecretKey::database("shop"), Target::of(&connections[0], ssh)), fits(SecretKey::ssh_password("jump"), Target::ssh(ssh, "jump")))
}

/// The keyring's changes are made on another thread: waits until `secrets` say `want`.
fn wait_fits(r: &mut Rig, secrets: &Secrets, want: (bool, bool), why: &str) {
    let deadline = Instant::now() + T;
    while fits(r, secrets) != want {
        assert!(Instant::now() < deadline, "{why}: {:?}", fits(r, secrets));
        r.pump_now();
    }
}

#[test]
fn a_form_takes_the_kept_passwords_along_and_the_file_does_not() {
    let secrets = Arc::new(Secrets::memory_keyring());
    for key in [SecretKey::database("shop"), SecretKey::ssh_password("jump")] {
        secrets.set(&key, Secret::new("kept"), true).unwrap();
        secrets.forget_session(&key);
    }
    let Some(mut r) = Rig::builder().connections(SHOP).secrets(secrets.clone()).start() else { return };
    assert_eq!(fits(&r, &secrets), (true, true), "from before there was a record: taken over as they are");

    // Another host in the connection's form.
    r.sidebar_select(Row::Conn { id: "shop".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    while r.modal::<ConnForm>().focused_field() != Some("Host and port") {
        r.key(NamedKey::Tab, NONE);
    }
    r.chord("a", M::CONTROL);
    r.type_text("new.example");
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.conns().profiles()[0].host.as_deref(), Some("new.example"));
    wait_fits(&mut r, &secrets, (true, true), "the user moved the connection");

    let moved = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&moved.replace("new.example", "elsewhere.example"));
    assert_eq!(r.conns().profiles()[0].host.as_deref(), Some("elsewhere.example"));
    r.settle(Duration::from_millis(100));
    assert_eq!(fits(&r, &secrets), (false, true), "the file moved the connection");
    r.rewrite_config(&moved.replace("jump.example", "elsewhere.example"));
    r.settle(Duration::from_millis(100));
    assert_eq!(fits(&r, &secrets), (false, false), "the file moved the profile both go through");
    r.rewrite_config(&moved);
    r.settle(Duration::from_millis(100));
    assert_eq!(fits(&r, &secrets), (true, true), "back where they were given for");

    // Another user on the jump host drops the SSH password, as before. The connection goes
    // through the profile, so its own password follows.
    r.key(NamedKey::F2, NONE);
    r.tab_to::<ConnForm>("SSH profile…");
    r.key(NamedKey::Space, NONE);
    while r.modal::<SshForm>().focused_field() != Some("User") {
        r.key(NamedKey::Tab, NONE);
    }
    r.chord("a", M::CONTROL);
    r.type_text("other");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.conns().file.ssh_profiles()[0].user.as_deref(), Some("other"));
    wait_fits(&mut r, &secrets, (true, false), "the user moved the profile");
}

/// A Windows login has no password and is recorded all the same: one saved, duplicated or moved
/// in our own forms goes where they say without a question, one the file moved does not. (Its
/// question is `kvero_engine`'s, tested in its `handover.rs`.)
#[test]
fn a_windows_login_is_recorded_as_the_forms_make_it() {
    let secrets = Arc::new(Secrets::memory_keyring());
    let erp = "[[connection]]\nid = \"erp\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"sql01\"\nauth = \"windows\"\n";
    let Some(mut r) = Rig::builder().connections(erp).secrets(secrets.clone()).start() else { return };
    let given = |id: &str| secrets.record().get(&Credential::Windows(id.into())).map(|t| t.host);
    assert_eq!(given("erp").as_deref(), Some("sql01"), "as it was at the first start");

    r.sidebar_select(Row::Conn { id: "erp".into(), grouped: false });
    r.chord("d", M::CONTROL);
    let copy = r.modal::<ConnForm>().draft.id.clone();
    r.pump_until("the copy's record", |_| given(&copy).as_deref() == Some("sql01"));
    r.key(NamedKey::Escape, NONE);

    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&text.replace("sql01", "elsewhere.example"));
    r.settle(Duration::from_millis(100));
    assert_eq!((given("erp").as_deref(), given(&copy).as_deref()), (Some("sql01"), Some("sql01")), "the file's word is not the user's");
}

/// Where the login of a question in a test goes, and where the kept one was given for.
pub fn place(from: Option<&str>) -> Box<Place> {
    let at = |host: &str| Target { host: host.into(), port: Some(1433), user: Some("report".into()), ..Target::default() };
    Box::new(Place { target: at("sql.acme.example"), moved: from.map(|f| Moved { from: Some(at(f)) }) })
}
