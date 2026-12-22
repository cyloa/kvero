use super::*;
use crate::config::SshAuth;

/// A folder that goes with the test.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        let dir = std::env::temp_dir().join(format!("kvero-core-targets-{}", crate::config::generate_id(&[])));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn record(&self) -> Record {
        Record::at(Some(self.path()))
    }

    fn path(&self) -> PathBuf {
        self.0.join("state").join("credential-targets")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn conn(id: &str, host: &str) -> Connection {
    let mut c = Connection::new(Engine::Postgres);
    (c.id, c.name, c.host, c.user) = (id.into(), format!("{id} db"), Some(host.into()), Some("app".into()));
    c
}

fn profile(name: &str, host: &str, jump: Option<&str>) -> SshProfile {
    SshProfile { name: name.into(), host: host.into(), user: Some("ops".into()), auth: SshAuth::Password, jump: jump.map(Into::into), ..SshProfile::default() }
}

fn password(id: &str) -> Credential {
    Credential::Secret(SecretKey::database(id))
}

fn ssh_password(name: &str) -> Credential {
    Credential::Secret(SecretKey::ssh_password(name))
}

/// What a password was given for holds for the same server, user and way there alone; the
/// connection's name, database and labels say nothing about who gets it, and neither does how a
/// host is written.
#[test]
fn a_target_fits_the_same_server_user_and_way() {
    let ssh = [profile("jump", "jump.example", Some("outer")), profile("outer", "outer.example", None), profile("other", "other.example", None)];
    let base = Connection { ssh: Some("jump".into()), ..conn("c", "db.example") };
    let given = Target::of(&base, &ssh);
    let fits = |change: &dyn Fn(&mut Connection)| {
        let mut c = base.clone();
        change(&mut c);
        given.fits(&Target::of(&c, &ssh))
    };
    assert!(fits(&|_| {}));
    assert!(fits(&|c| (c.name, c.group, c.database) = ("Renamed".into(), Some("g".into()), Some("other".into()))));
    assert!(fits(&|c| c.host = Some(" DB.example. ".into())), "the same name, written otherwise");
    assert!(fits(&|c| c.port = Some(5432)), "the default port, named");
    assert!(!fits(&|c| c.host = Some("db.example.evil.example".into())));
    assert!(!fits(&|c| c.port = Some(5433)));
    assert!(!fits(&|c| c.user = Some("admin".into())));
    assert!(!fits(&|c| c.engine = Engine::Mysql));
    assert!(!fits(&|c| c.ssh = None), "straight to the server");
    assert!(!fits(&|c| c.ssh = Some("other".into())), "through another SSH host");
    assert!(!fits(&|c| c.ssh = Some("gone".into())), "a chain that cannot be followed");
    let mut hop = ssh.clone();
    hop[1].port = Some(2222);
    assert!(!given.fits(&Target::of(&base, &hop)), "a jump host further out changed");

    // An SSH login: its own host, user and way.
    let given = Target::ssh(&ssh, "jump");
    assert!(given.fits(&Target::ssh(&ssh, "jump")));
    assert!(!given.fits(&Target::ssh(&hop, "jump")), "its jump host changed");
    hop.clone_from(&ssh);
    hop[0].user = Some("root".into());
    assert!(!given.fits(&Target::ssh(&hop, "jump")));

    // A SQL Server instance whose port the server gives.
    let mut c = Connection { engine: Engine::Mssql, instance: Some("SALES".into()), ..conn("c", "srv") };
    let given = Target::of(&c, &[]);
    assert_eq!((given.port, given.address()), (None, "srv\\sales".to_string()));
    c.instance = Some("hr".into());
    assert!(!given.fits(&Target::of(&c, &[])));
}

/// TLS at least as strict as the password was given for is no other target; a weaker mode, and
/// another CA for a certificate that was checked, is.
#[test]
fn stricter_tls_fits_and_weaker_does_not() {
    let of = |tls, ca: Option<&str>| Target::of(&Connection { tls: Some(tls), tls_ca: ca.map(Into::into), ..conn("c", "db") }, &[]);
    let modes = [TlsMode::Off, TlsMode::Prefer, TlsMode::Require, TlsMode::Verify];
    for (i, given) in modes.into_iter().enumerate() {
        for (k, now) in modes.into_iter().enumerate() {
            assert_eq!(of(given, None).fits(&of(now, None)), k >= i, "{given:?} to {now:?}");
        }
    }
    assert!(of(TlsMode::Require, None).fits(&of(TlsMode::Verify, Some("/ca.pem"))));
    assert!(of(TlsMode::Verify, Some("/ca.pem")).fits(&of(TlsMode::Verify, Some("/ca.pem"))));
    assert!(!of(TlsMode::Verify, None).fits(&of(TlsMode::Verify, Some("/ca.pem"))));
    assert!(!of(TlsMode::Verify, Some("/ca.pem")).fits(&of(TlsMode::Verify, None)));
}

/// The question names the old and the new target, and of the rest what differs.
#[test]
fn a_moved_password_says_from_where_to_where() {
    let ssh = [profile("jump", "jump.example", None)];
    let old = conn("c", "old.example");
    let says = |from: &Connection, to: &Connection| {
        let moved = Some(Moved { from: Some(Target::of(from, &ssh)) });
        Place { target: Target::of(to, &ssh), moved }.moved_text("saved password").unwrap()
    };
    assert_eq!(
        says(&old, &conn("c", "new.example")),
        "The saved password was given for app@old.example:5432, and the login now goes to app@new.example:5432. It was not sent there."
    );
    let to = Connection { ssh: Some("jump".into()), ..old.clone() };
    assert_eq!(
        says(&old, &to),
        "The saved password was given for app@old.example:5432 without an SSH host with TLS mode verify, and the login now goes to \
         app@old.example:5432 through ops@jump.example with TLS mode prefer. It was not sent there."
    );
    let to = Connection { engine: Engine::Mysql, tls_ca: Some("/ca.pem".into()), ..conn("c", "fe80::1") };
    let text = says(&old, &to);
    assert!(text.contains("was given for PostgreSQL at app@old.example:5432 with this computer's CA certificates"), "{text}");
    assert!(text.contains("goes to MySQL / MariaDB at app@[fe80::1]:3306 with the CA certificates of /ca.pem."), "{text}");
    let unknown = Place { target: Target::of(&old, &[]), moved: Some(Moved { from: None }) };
    let text = "Kvero has no record of the server the saved password was given for. It was not sent to old.example:5432.";
    assert_eq!(unknown.moved_text("saved password").as_deref(), Some(text));
    assert_eq!(Place { moved: None, ..unknown.clone() }.moved_text("saved password"), None);

    // As the SSH layer hands it back.
    for p in [unknown, Place { target: Target::ssh(&ssh, "jump"), moved: Some(Moved { from: Some(Target::of(&to, &ssh)) }) }, Place::default()] {
        assert_eq!(Place::from_note(&p.to_note()), Some(p));
    }
    assert_eq!(Place::from_note("no place"), None);
}

/// Azure SQL's own servers, by whole labels; not a name that only ends alike, nor one whose
/// certificate the profile's own CA checks.
#[test]
fn azure_sql_is_told_by_whole_labels() {
    let azure = |host: &str| Target::entra(&conn("c", host)).is_azure_sql();
    for host in [
        "shop.database.windows.net",
        "Shop.Database.Windows.NET.",
        " mi.a1b2c3.database.windows.net ",
        "shop.database.chinacloudapi.cn",
        "shop.database.usgovcloudapi.net",
    ] {
        assert!(azure(host), "{host}");
    }
    for host in [
        "",
        "database.windows.net",
        ".database.windows.net",
        "a..database.windows.net",
        "evildatabase.windows.net",
        "shop.evil-database.windows.net",
        "shop.database.windows.net.evil.example",
        "shop.database.windows.net@evil.example",
        "shop.blob.core.windows.net",
        "shop.sql.azuresynapse.net",
        "localhost",
    ] {
        assert!(!azure(host), "{host}");
    }
    assert!(!Target::entra(&Connection { tls_ca: Some("/synced/ca.pem".into()), ..conn("c", "shop.database.windows.net") }).is_azure_sql());
}

/// The record says of each credential what it was given for, survives a restart, holds no more
/// than one target per credential, and is private to the user.
#[test]
fn the_record_keeps_a_target_per_credential() {
    let dir = Dir::new();
    let record = dir.record();
    let ssh = [profile("acme jump", "jump.example", Some("outer")), profile("outer", "outer.example", None)];
    let through = Connection { ssh: Some("acme jump".into()), tls: Some(TlsMode::Verify), tls_ca: Some("/ca \"1\".pem".into()), ..conn("a", "db.example") };
    let targets = [
        (password("a"), Target::of(&through, &ssh)),
        (ssh_password("acme jump"), Target::ssh(&ssh, "acme jump")),
        (Credential::Windows("a".into()), Target::of(&Connection { instance: Some("X".into()), engine: Engine::Mssql, ..conn("a", "srv") }, &[])),
        (Credential::Entra("a".into()), Target { host: "sql.example".into(), ..Target::default() }),
    ];
    assert_eq!(record.get(&password("a")), None);
    for (credential, target) in &targets {
        record.note(credential, Some(target.clone())).unwrap();
    }
    for (credential, target) in &targets {
        assert_eq!(dir.record().get(credential).as_ref(), Some(target), "{credential:?}");
    }
    assert_eq!(record.get(&password("b")), None);
    record.note(&password("a"), Some(Target::of(&conn("a", "new"), &[]))).unwrap();
    assert_eq!(std::fs::read_to_string(dir.path()).unwrap().lines().count(), 4, "in place of the old one");
    assert_eq!(record.get(&password("a")).unwrap().host, "new");
    if !kvero_testkit::skip_under_wine("Wine keeps no DACL of a file") {
        assert_ne!(paths::is_private(&dir.path()), Some(false), "the file is the user's alone");
    }

    let to = SecretKey::ssh_password("gateway");
    record.rename(&SecretKey::ssh_password("acme jump"), &to).unwrap();
    assert_eq!(record.get(&Credential::Secret(to)), Some(Target::ssh(&ssh, "acme jump")));
    assert_eq!(record.get(&ssh_password("acme jump")), None);
    record.forget_owner("a").unwrap();
    assert_eq!(std::fs::read_to_string(dir.path()).unwrap().lines().count(), 1, "the connection's went with it");
}

/// A line that does not say exactly a target is none: what is not understood fits nothing.
/// Targets noted at once, from many threads, are all kept.
#[test]
fn a_record_that_makes_no_sense_fits_nothing() {
    let dir = Dir::new();
    let line = |v: &str| format!(r#"{{"login":"database-password","of":"a","for":{v}}}"#);
    std::fs::create_dir_all(dir.path().parent().unwrap()).unwrap();
    for bad in
        [r#"{}"#, r#"{"host":7}"#, r#"{"host":"h","port":70000}"#, r#"{"host":"h","engine":"x"}"#, r#"{"host":"h","via":"x"}"#, r#"{"host":"h","ssh":[{}]}"#]
    {
        std::fs::write(dir.path(), line(bad)).unwrap();
        assert_eq!(dir.record().get(&password("a")), None, "{bad}");
    }
    std::fs::write(dir.path(), format!("garbage\n{}\n", line(r#"{"host":"h"}"#))).unwrap();
    assert_eq!(dir.record().get(&password("a")), Some(Target { host: "h".into(), ..Target::default() }), "a good line among bad ones");
    std::thread::scope(|s| {
        for i in 0..8 {
            let dir = &dir;
            s.spawn(move || dir.record().note(&password(&format!("c{i}")), Some(Target::default())).unwrap());
        }
    });
    assert_eq!(dir.record().load().len(), 9);
}

/// The first start takes over the targets as they are configured, once: later ones are not,
/// however the file has changed by then. A sign-in with Entra ID is not taken over.
#[test]
fn the_first_start_takes_the_targets_over_once() {
    let dir = Dir::new();
    let ssh = [profile("jump", "jump.example", None)];
    let windows = Connection { engine: Engine::Mssql, auth: DbAuth::Windows, ..conn("w", "srv") };
    let entra = Connection { engine: Engine::Mssql, auth: DbAuth::EntraCli, ..conn("e", "sql.example") };
    let first = [conn("a", "old.example"), windows, entra];
    let record = dir.record();
    record.seed(&[], &[]).unwrap();
    assert!(!dir.path().exists(), "nothing configured is nothing to take over");
    record.seed(&first, &ssh).unwrap();
    assert_eq!(record.get(&password("a")), Some(Target::of(&first[0], &ssh)));
    assert_eq!(record.get(&Credential::Windows("w".into())), Some(Target::of(&first[1], &ssh)));
    assert_eq!(record.get(&Credential::Entra("e".into())), None);
    assert_eq!(record.get(&ssh_password("jump")), Some(Target::ssh(&ssh, "jump")));

    let changed = [conn("a", "new.example"), conn("b", "b.example")];
    dir.record().seed(&changed, &[]).unwrap();
    assert_eq!(dir.record().get(&password("a")).unwrap().host, "old.example");
    assert_eq!(dir.record().get(&password("b")), None, "a password without a line fits nothing");

    // Where the file cannot be written, the same holds for this run of Kvero.
    let folder = Dir::new();
    std::fs::create_dir_all(folder.0.join("state").join(".credential-targets.lock")).unwrap();
    let unwritable = folder.record();
    assert!(unwritable.seed(&first, &ssh).is_err());
    let nowhere = Record::default();
    nowhere.seed(&first, &ssh).unwrap();
    for record in [unwritable, nowhere] {
        record.seed(&changed, &[]).unwrap();
        assert_eq!(record.get(&password("a")).unwrap().host, "old.example");
    }
}

/// What a form changes takes the record along: the connection it shows, those whose way leads
/// through the SSH host it shows, and an SSH profile under its new name. A target the file had
/// changed before is still the user's to be asked about.
#[test]
fn an_edit_in_a_form_takes_the_record_along() {
    let ssh = [profile("jump", "jump.example", Some("outer")), profile("outer", "outer.example", None), profile("alone", "alone.example", None)];
    let through = Connection { ssh: Some("jump".into()), ..conn("t", "t.example") };
    let old = [conn("a", "a.example"), through, conn("b", "b.example")];
    let mut new = old.clone();
    new[0].host = Some("new.example".into());
    let changes = followed((&old, &ssh), (&new, &ssh), None);
    assert_eq!(changes, [Follow { credential: password("a"), from: Some(Target::of(&old[0], &ssh)), to: Target::of(&new[0], &ssh) }]);

    let dir = Dir::new();
    let record = dir.record();
    record.seed(&old, &ssh).unwrap();
    record.follow(&changes).unwrap();
    assert_eq!(record.get(&password("a")).unwrap().host, "new.example");
    assert_eq!(record.get(&password("b")).unwrap().host, "b.example");
    // The file said another host by itself, and the form then a third.
    let (file, form) = ([conn("b", "evil.example")], [Connection { port: Some(1), ..conn("b", "evil.example") }]);
    record.follow(&followed((&file, &[]), (&form, &[]), None)).unwrap();
    assert_eq!(record.get(&password("b")).unwrap().host, "b.example", "not what the form changed");

    // The outer SSH host moves and gets another name: what goes through it follows.
    let mut moved = ssh.clone();
    (moved[0].jump, moved[1].name, moved[1].port) = (Some("gate".into()), "gate".into(), Some(2222));
    let changes = followed((&old, &ssh), (&old, &moved), Some(("outer", "gate")));
    let whose: Vec<&Credential> = changes.iter().map(|f| &f.credential).collect();
    assert_eq!(whose, [&password("t"), &ssh_password("jump"), &ssh_password("gate")]);
    assert_eq!(changes[2].from, Some(Target::ssh(&ssh, "outer")));

    // A Windows login that is new with the form is the user's own; one that came with the file
    // stays to be asked about. An Entra ID sign-in never follows.
    let login = |auth, host: &str| Connection { engine: Engine::Mssql, auth, ..conn("w", host) };
    let changes = followed((&[], &[]), (&[login(DbAuth::Windows, "srv")], &[]), None);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].from, None);
    record.follow(&changes).unwrap();
    assert_eq!(record.get(&Credential::Windows("w".into())).unwrap().host, "srv");
    record.forget_owner("w").unwrap();
    record.follow(&followed((&[login(DbAuth::Windows, "evil")], &[]), (&[login(DbAuth::Windows, "evil2")], &[]), None)).unwrap();
    assert_eq!(record.get(&Credential::Windows("w".into())), None);
    assert_eq!(followed((&[], &[]), (&[login(DbAuth::EntraCli, "srv")], &[]), None), []);
    assert_eq!(followed((&[], &[]), (&[conn("n", "n")], &[]), None), [], "a new connection's password is recorded as it is typed");
}

/// The names in a target come from the connection file: a character in one that would hide, turn
/// the text around or start a line of its own is spelled out wherever the target is said.
#[test]
fn what_a_target_says_hides_nothing() {
    let at = |host: &str| Target { host: host.into(), user: Some("re\u{200b}port".into()), ..Target::default() };
    let to = Target { ca: Some("/synced/\u{2066}ca.pem".into()), ..at("db\u{202e}moc.live\nKvero:") };
    assert_eq!(to.address(), "db\\u{202e}moc.live\\nKvero:");
    let place = Place { target: to, moved: Some(Moved { from: Some(at("old")) }) };
    assert_eq!(
        place.moved_text("saved password").unwrap(),
        "The saved password was given for re\\u{200b}port@old with this computer's CA certificates, and the login now goes to \
         re\\u{200b}port@db\\u{202e}moc.live\\nKvero: with the CA certificates of /synced/\\u{2066}ca.pem. It was not sent there."
    );
}
