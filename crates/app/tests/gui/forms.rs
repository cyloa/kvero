//! The connection form and the switcher (and a form taller than the window, which scrolls), the
//! engine's questions as dialogs, and where the secrets typed into them go.

use kvero_ui::canvas::Rect;

use super::*;

/// Create a connection through the form (engine first, the staged Test), open it from the
/// switcher, run a batch with two result sets and an error, see the error in Messages and
/// marked in the editor, and copy cells as TSV.
#[test]
fn form_switcher_batch_and_error() {
    let Some(mut r) = Rig::builder().start() else { return };
    let file = sqlite_file(r.dir.path(), "shop.sqlite");
    assert_eq!(r.tab().connection().name, "Local", "no connections: the first tab is Local");

    // Ctrl+N works from the connection list as from anywhere.
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    assert!(r.top::<ConnForm>().is_some());
    // The engine comes first: three steps right to SQLite.
    for _ in 0..3 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    let f = r.modal::<ConnForm>();
    assert_eq!(f.draft.engine, kvero_core::driver::Engine::Sqlite);
    // Then in the order they read, two columns at a time: the environment, the name and the
    // group; the server's file; MCP.
    r.key(NamedKey::Tab, NONE); // environment
    r.key(NamedKey::Tab, NONE);
    r.type_text("Shop file");
    r.key(NamedKey::Tab, NONE);
    r.type_text("Tests");
    r.key(NamedKey::Tab, NONE); // file
    r.type_text(&file.display().to_string());
    r.key(NamedKey::Tab, NONE); // MCP
    r.key(NamedKey::Tab, NONE); // Read only
    // Saving without a name is refused at the field: first check that validation shows.
    r.key(NamedKey::Tab, NONE); // the Test button
    assert_eq!(r.modal::<ConnForm>().focused_button(), Some("Test"));
    r.key(NamedKey::Space, NONE);
    r.pump_until("the test", |a| top::<ConnForm>(a).is_some_and(|f| f.test.as_ref().is_some_and(|t| t.result.is_some())));
    let f = r.modal::<ConnForm>();
    let steps: Vec<(&str, StepState)> = f.steps().iter().map(|s| (s.label.as_str(), s.state)).collect();
    assert_eq!(steps[0], ("Database file", StepState::Passed), "{steps:?}");
    assert!(steps.iter().any(|(label, _)| label.starts_with("Connected to SQLite")), "{steps:?}");
    r.key(NamedKey::Tab, NONE); // Cancel
    r.key(NamedKey::Tab, NONE); // Save
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "saved and closed");
    let saved = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    assert!(saved.contains("name = \"Shop file\"") && saved.contains("group = \"Tests\"") && saved.contains("engine = \"sqlite\""), "{saved}");
    assert!(r.sidebar().rows.iter().any(|row| matches!(row, kvero::sidebar::Row::Group(kvero::sidebar::Group::Named(g)) if g == "Tests")));

    // The switcher: fuzzy over the name, group, host and database; Enter opens in this tab.
    r.chord("p", M::CONTROL);
    r.type_text("tests");
    let palette = r.modal::<Palette>();
    assert_eq!(palette.results().next().map(|(it, _)| it.text.clone()).as_deref(), Some("Shop file"), "found by its group");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab().connection().name, "Shop file");
    assert_eq!(r.tabs().len(), 1);
    assert_eq!(r.focused(), Focus::Editor);

    // A batch typed into the editor: DDL, an insert, two result sets, then an error.
    r.type_text("CREATE TABLE t (id INTEGER, name TEXT);\nINSERT INTO t VALUES (1, 'a'), (2, 'b');\nSELECT id, name FROM t ORDER BY id;\nSELECT count(*) AS n FROM t;\nSELECT nope FROM t;");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the batch", |a| a.tabs().active().summary().is_some());
    let t = r.tab();
    assert_eq!(t.results().len(), 2);
    assert_eq!(t.results()[0].set.rows(), 2);
    assert_eq!(t.results()[1].set.rows(), 1);
    assert_eq!(t.view(), View::Messages, "an error shows the messages");
    let msgs: Vec<&str> = t.messages().lines.iter().map(|l| l.text.as_str()).collect();
    // Where, then the server's words: no "query:" before them and no SQLite result code after.
    assert!(msgs.contains(&"Error at line 5, column 8: no such column: nope"), "{msgs:?}");
    let (start, end, message) = t.editor().error().expect("the error is marked in the editor");
    assert_eq!((start.line, start.index, end.index), (4, 7, 11), "{message}");
    // The sub-tabs are named after the table each statement reads, numbered the second time.
    assert_eq!(t.results().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["t", "t (2)"]);
    assert_eq!(t.results()[0].rows_label(), "2 rows");
    assert_eq!(t.results()[1].rows_label(), "1 row");

    // A click into the messages gives them the keyboard; Ctrl+C with nothing selected copies
    // them all, one a line, and Ctrl+A selects all of them.
    let body = r.layout().result_body;
    r.click(body.x + body.w / 2, body.bottom() - 4, MouseButton::Left);
    assert_eq!(r.focused(), Focus::Results);
    let all = r.tab().messages().lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(all.as_str()));
    assert_eq!(r.notice(), Some("Copied the messages"));
    // Selected, they are copied as the pane shows them: each after its level, an error with
    // its place in the SQL.
    let shown = r.tab().messages().lines.iter().map(|l| l.shown().to_string()).collect::<Vec<_>>().join("\n");
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(shown.as_str()));
    assert_eq!(r.notice(), Some("Copied the selected text"));
    // The right-click menu: Copy takes the selection, which the right click leaves alone;
    // without one, "Copy this message" is the first item and takes the message under it.
    let error = r.tab().messages().lines.iter().position(|l| l.level == kvero_core::driver::MessageLevel::Error).unwrap();
    let ey = (body.y..body.bottom()).find(|&y| r.tab().messages().message_at((body.x + 40) as f64, y as f64) == Some(error)).unwrap() + 2;
    r.host.clipboard = None;
    r.click(body.x + 40, ey, MouseButton::Right);
    assert!(r.no_modal(), "a menu, not a modal");
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.host.clipboard.as_deref(), Some(shown.as_str()));
    r.click(body.x + 40, ey, MouseButton::Left);
    r.click(body.x + 40, ey, MouseButton::Right);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.host.clipboard.as_deref(), Some("Error at line 5, column 8: no such column: nope"));
    assert_eq!(r.notice(), Some("Copied the message"));

    // Result 1 by its sub-tab, Ctrl+A and Ctrl+C there: TSV on the clipboard.
    let strip = r.layout().result_tabs;
    r.click(strip.x + 40, strip.y + strip.h / 2, MouseButton::Left);
    assert_eq!(r.tab().view(), View::Result(0));
    assert_eq!(r.focused(), Focus::Results);
    // The editor marks the statement the result came from, its third line.
    assert_eq!(r.tab().editor().source_mark(), Some(2..3));
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("1\ta\n2\tb\n"), "{:?}", r.host.clipboard);

    // Ctrl+Enter runs the statement under the cursor only.
    r.focus(Focus::Editor);
    let ed = r.editor_mut(0);
    ed.field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(3, 3));
    r.key(NamedKey::Enter, M::CONTROL);
    r.pump_until("the statement", |a| a.tabs()[0].summary().is_some_and(|s| s.error.is_none()));
    assert_eq!(r.tab().results().len(), 1);
    assert_eq!(r.tab().results()[0].sql, "SELECT count(*) AS n FROM t");

    // F3 opens the cell viewer beside the results.
    r.key(NamedKey::F3, NONE);
    assert!(r.viewer_open());
}

/// The engine's questions as dialogs, answered with the right command; a changed host key is
/// a hard error with nothing but Close.
#[test]
fn prompt_dialogs() {
    let Some(mut r) = Rig::builder().keyring().scripted() else { return };
    let rec = r.rec.clone();
    let answers =
        |rec: &Recorder| -> Vec<String> { rec.0.lock().unwrap().iter().filter(|c| matches!(c, Command::Answer { .. })).map(|c| format!("{c:?}")).collect() };
    let key = UnknownHostKey {
        host: "jump.acme.example".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM".into(),
        other_known_types: vec![],
        certificate_set_aside: None,
        chain: Default::default(),
    };
    r.event(Event::Prompt { prompt: 7, kind: PromptKind::HostKey(key) });
    assert!(r.top::<PromptDialog>().is_some());
    // Enter, maybe meant for the editor, does not trust the key.
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(answers(&rec), [format!("{:?}", Command::Answer { prompt: 7, answer: Answer::HostKey(HostKeyDecision::Reject) })]);

    let target = LoginTarget { profile: "acme-jump".into(), user: "andreas".into(), host: "jump.acme.example".into(), port: 22, chain: Default::default() };
    r.event(Event::Prompt { prompt: 8, kind: PromptKind::SshPassword { target: target.clone(), can_remember: true } });
    assert!(r.host.ime_allowed, "the password field has the input method");
    r.type_text("s3cret");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE); // remember
    r.key(NamedKey::Enter, NONE);
    let a = answers(&rec);
    assert!(a[1].contains("prompt: 8") && a[1].contains("remember: true") && !a[1].contains("s3cret"), "{a:?}");
    // The engine keeps it under the profile the question names, once that login worked: the
    // app has nothing to add (it used to guess the profile, and say when it could not).
    assert!(r.notice().is_none(), "{:?}", r.notice());
    // Without a keyring the dialog says the secret is not kept, not even in memory.
    let Some(mut plain) = Rig::builder().scripted() else { return };
    plain.event(Event::Prompt { prompt: 99, kind: PromptKind::SshPassword { target: target.clone(), can_remember: true } });
    let p = plain.modal::<PromptDialog>();
    assert!(p.message().contains("memory"));

    let round = KeyboardInteractive {
        target,
        name: "".into(),
        instructions: "Password and code".into(),
        prompts: vec![("Password:".into(), false), ("Verification code:".into(), true)],
    };
    r.event(Event::Prompt { prompt: 9, kind: PromptKind::KeyboardInteractive(round) });
    r.type_text("pw");
    r.key(NamedKey::Tab, NONE);
    r.type_text("123456");
    r.key(NamedKey::Enter, NONE);
    assert!(answers(&rec)[2].contains("Secrets(["), "{:?}", answers(&rec));

    r.event(Event::Prompt {
        prompt: 10,
        kind: PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: true, place: Box::default() },
    });
    r.key(NamedKey::Escape, NONE);
    assert!(answers(&rec)[3].contains("prompt: 10, answer: Cancel"), "{:?}", answers(&rec));

    // A changed host key, as the run of a tab reports it: a dialog with Close only.
    let tab = r.tabs()[0].id();
    let msg = "Host key: the ssh-ed25519 key of jump.acme.example has CHANGED. The server now presents SHA256:xyz, but /home/u/.ssh/known_hosts line 3 holds a different key.";
    let changed = HostKeyFailure::Changed {
        host: "jump.acme.example".into(),
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:xyz".into(),
        trusted: Some("SHA256:abc".into()),
        trusted_added: None,
        known_hosts: "/home/u/.ssh/known_hosts".into(),
        line: 3,
    };
    r.run_of(tab, 1).send(&mut r, RunEvent::Started);
    r.run_of(tab, 1).send(
        &mut r,
        RunEvent::Done { summary: Summary { error: Some(DbError::new(Stage::HostKey, msg).with_host_key(changed)), ..Summary::default() }, recorded: true },
    );
    let d = r.modal::<FormDialog<()>>();
    // A danger dialog: what happened, then the fingerprint and the command on lines of their
    // own; Close has the focus.
    assert_eq!((d.title.as_str(), d.subtitle.as_str(), d.danger), ("Host key changed", "jump.acme.example", true));
    assert_eq!(d.focused_button(), Some("Close"));
    let codes: Vec<&str> = d.body.codes().into_iter().map(|i| d.body.block_text(i).unwrap()).collect();
    assert_eq!(codes, ["SHA256:abc", "SHA256:xyz", "ssh-keygen -R 'jump.acme.example' -f /home/u/.ssh/known_hosts"]);
    // Ctrl+C copies the first fingerprint, the trusted one; Close is the only way out (no way
    // to connect anyway).
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("SHA256:abc"));
    assert!(r.top::<FormDialog<()>>().is_some());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert!(rec.0.lock().unwrap().iter().all(|c| !matches!(c, Command::Answer { prompt: 11.., .. })), "nothing answered");
    assert_eq!(r.tab().view(), View::Messages);
    // Messages has one line saying so, not the whole text again.
    let lines: Vec<&str> = r.tab().messages().lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(lines, ["The SSH host key of jump.acme.example has changed: not connected, nothing was sent."]);
    // "Not built yet" from an engine without the driver is a normal error in Messages.
    r.run_of(tab, 2).send(&mut r, RunEvent::Started);
    let e = DbError::new(Stage::Driver, "SQL Server connections are not built yet in this version of Kvero");
    r.run_of(tab, 2).send(&mut r, RunEvent::Done { summary: Summary { error: Some(e), ..Summary::default() }, recorded: true });
    assert!(r.no_modal());
    assert!(r.tab().messages().lines.iter().any(|l| l.text.contains("not built yet")));
}

/// A host that presented a certificate the engine set aside (expired, here) is asked about by
/// the plain key inside it, and the question says in one line why the certificate was not
/// used, after the fingerprint; without a certificate there is no such line. The frame is
/// drawn offscreen, and written as `hostkey-certificate.ppm` to the snapshot folder. Before,
/// the reason went only to the log.
#[test]
fn the_host_key_question_says_why_a_certificate_was_not_used() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let key = UnknownHostKey {
        host: "db.acme.example".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM".into(),
        other_known_types: vec![],
        certificate_set_aside: Some("it expired on 2026-10-01".into()),
        chain: Default::default(),
    };
    r.event(Event::Prompt { prompt: 7, kind: PromptKind::HostKey(key.clone()) });
    r.snap("hostkey-certificate");
    let body = r.modal::<PromptDialog>().body_text();
    let lines: Vec<&str> = body.lines().collect();
    let at = lines.iter().position(|l| l.starts_with("Presented now")).expect("the fingerprint is shown");
    assert_eq!(lines.get(at + 1), Some(&"The host's certificate was not used: it expired on 2026-10-01."), "{body}");
    assert_eq!(lines.iter().filter(|l| l.contains("certificate")).count(), 1, "{body}");
    // Cancel keeps the focus: the line changes nothing about how the key is trusted.
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Cancel"));
    r.key(NamedKey::Escape, NONE);

    r.event(Event::Prompt { prompt: 8, kind: PromptKind::HostKey(UnknownHostKey { certificate_set_aside: None, ..key }) });
    assert!(!r.modal::<PromptDialog>().body_text().contains("certificate"));
}

/// B38: the fingerprint's Copy button on the first-time host-key question is a Tab stop, as a
/// Copy button is on every dialog: Tab from Cancel, which has the focus, goes to it, and Enter
/// there copies the fingerprint and answers nothing. Shift+Tab goes back to Cancel, and the
/// ways to trust come after the Copy button.
#[test]
fn the_host_keys_copy_button_is_a_tab_stop() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let rec = r.rec.clone();
    let fingerprint = "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM";
    let key = UnknownHostKey {
        host: "jump.acme.example".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: fingerprint.into(),
        other_known_types: vec![],
        certificate_set_aside: None,
        chain: Default::default(),
    };
    r.event(Event::Prompt { prompt: 7, kind: PromptKind::HostKey(key) });
    let answered = |rec: &Recorder| rec.0.lock().unwrap().iter().any(|c| matches!(c, Command::Answer { .. }));
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Cancel"), "the safe answer has the focus first");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<PromptDialog>().focused_button(), None, "the Copy button has the focus");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.host.clipboard.as_deref(), Some(fingerprint));
    assert!(r.top::<PromptDialog>().is_some() && !answered(&rec), "copying answers nothing");
    r.key(NamedKey::Tab, M::SHIFT);
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Cancel"));
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Trust once"));
}

/// M8: an SSH password typed with "Remember" goes to the engine with the answer; the app keeps
/// nothing itself, the engine keeps it once the login worked (`crates/engine/tests/ssh_secrets.rs`).
/// A renamed profile takes its secrets along. A password typed for the connection form's test
/// goes with the test and never into the store.
#[test]
fn ssh_secrets_are_kept_where_they_work() {
    use kvero_core::secrets::SecretKey;
    let conns = "[ssh.web1]\nhost = \"gw\"\nport = 2201\nuser = \"root\"\nauth = \"password\"\n\n[ssh.web2]\nhost = \"gw\"\nport = 2202\nuser = \"root\"\nauth = \"password\"\n\n\
[[connection]]\nid = \"w2\"\nname = \"Web2\"\nengine = \"postgres\"\nssh = \"web2\"\nhost = \"db\"\nuser = \"u\"\n";
    let secrets = Arc::new(Secrets::memory_keyring());
    let Some(mut r) = Rig::builder().connections(conns).secrets(secrets.clone()).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    // Whether profile `name` holds `want`: the secrets are compared, never printed.
    let holds = |name: &str, want: Option<&str>| secrets.get(&SecretKey::ssh_password(name)).as_ref().map(|s| s.expose()) == want;
    let wait_kept = |name: &str, want: Option<&str>| {
        let deadline = Instant::now() + T;
        while !holds(name, want) {
            assert!(Instant::now() < deadline, "{name} does not hold the password it should");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let target = LoginTarget { profile: "web2".into(), user: "root".into(), host: "gw".into(), port: 2202, chain: Default::default() };
    r.event(Event::Prompt { prompt: 1, kind: PromptKind::SshPassword { target: target.clone(), can_remember: true } });
    r.type_text("typo");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Enter, NONE);
    r.run_of(tab, 1).send(&mut r, RunEvent::Started);
    let refused = DbError::new(Stage::SshAuth, "SSH authentication as root@gw:2202 failed.");
    r.run_of(tab, 1).send(&mut r, RunEvent::Done { summary: Summary { error: Some(refused), ..Summary::default() }, recorded: true });
    std::thread::sleep(Duration::from_millis(50));
    assert!(holds("web2", None) && holds("web1", None), "a refused password is not kept");

    r.event(Event::Prompt { prompt: 2, kind: PromptKind::SshPassword { target, can_remember: true } });
    r.type_text("right");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(holds("web2", None), "not before the login worked");
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Postgres,
        server_version: None,
        database: None,
        schema: None,
        tls: false,
        legacy_tls: false,
        signed_in: None,
    };
    r.tab_event(tab, TabEvent::Connected(info));
    std::thread::sleep(Duration::from_millis(50));
    assert!(holds("web2", None), "the app keeps nothing itself: the engine does");
    // As the engine keeps it once web2's login worked.
    secrets.set(&SecretKey::ssh_password("web2"), kvero_core::secrets::Secret::new("right"), true).unwrap();
    assert!(holds("web1", None), "port 2201 is the other profile");

    // The profile renamed in its form: the password goes along.
    r.sidebar_select(kvero::sidebar::Row::Conn { id: "w2".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    assert!(r.top::<ConnForm>().is_some());
    // "SSH profile…" sits beside the SSH choice, and Tab reaches it right after it.
    r.tab_to::<ConnForm>("SSH profile…");
    r.key(NamedKey::Space, NONE);
    let f = r.modal_mut::<SshForm>();
    f.set_name("web2b");
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<ConnForm>().is_some(), "{:?}", r.notice());
    wait_kept("web2b", Some("right"));
    wait_kept("web2", None);

    // The connection form's test: its typed password goes when the form is cancelled.
    let f = r.modal_mut::<ConnForm>();
    let id = f.draft.id.clone();
    f.set_password("test-only");
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert_eq!(commands(&rec, "Test").len(), 1);
    // The typed password goes with the test, so the connection's own session password stays
    // (B59), and nothing of the test's is left in the store.
    let sent = rec.0.lock().unwrap().iter().find_map(|c| match c {
        Command::Test { connection, password, .. } => Some((connection.id.clone(), password.clone())),
        _ => None,
    });
    let (test_id, password) = sent.unwrap();
    assert_eq!(test_id, id);
    assert!(password.is_some_and(|p| p.expose() == "test-only"), "the typed password goes with the test");
    assert!(secrets.get(&SecretKey::database(&id)).is_none());
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert!(secrets.get(&SecretKey::database(&id)).is_none(), "nothing of the test's after Cancel");
}

/// B27: an SSH profile renamed twice in a row, while the keyring takes its time (as one waiting
/// for the desktop to unlock it does), keeps its password under the name it has now. The second
/// rename waits for the first: made at the same time, it found nothing under the middle name,
/// and the first then moved the password there, under a name no profile has.
#[test]
fn renames_in_a_row_keep_the_secret_under_the_last_name() {
    let conns = "[ssh.web1]\nhost = \"gw\"\nuser = \"root\"\nauth = \"password\"\n\n\
[[connection]]\nid = \"w\"\nname = \"Web\"\nengine = \"postgres\"\nssh = \"web1\"\nhost = \"db\"\nuser = \"u\"\n";
    let secrets = Arc::new(Secrets::slow_keyring(Duration::from_millis(400)));
    secrets.set(&SecretKey::ssh_password("web1"), kvero_core::secrets::Secret::new("right"), true).unwrap();
    let Some(mut r) = Rig::builder().connections(conns).secrets(secrets.clone()).start() else { return };
    r.sidebar_select(kvero::sidebar::Row::Conn { id: "w".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    for name in ["web2", "web3"] {
        r.tab_to::<ConnForm>("SSH profile…");
        r.key(NamedKey::Space, NONE);
        r.modal_mut::<SshForm>().set_name(name);
        r.key(NamedKey::Enter, NONE);
        assert!(r.top::<ConnForm>().is_some(), "{:?}", r.notice());
    }
    // What the keyring holds, not this session's copy: the secrets are compared, never printed.
    let in_keyring = |name: &str| {
        let key = SecretKey::ssh_password(name);
        secrets.forget_session(&key);
        secrets.get(&key).is_some_and(|s| s.expose() == "right")
    };
    // The keyring's changes take their time: once they are made, the password is under web3
    // and nothing is left under the names the profile had.
    let deadline = Instant::now() + T;
    while !(in_keyring("web3") && !in_keyring("web1") && !in_keyring("web2")) {
        assert!(Instant::now() < deadline, "the keyring does not hold the password under web3 alone");
        r.pump_now();
    }
}

/// B59: a password given at the prompt without Remember is kept in memory for the session. The
/// connection form's Test with another password typed, then Cancel, leaves it as it was.
#[test]
fn a_test_in_the_form_keeps_the_sessions_password() {
    use kvero_core::secrets::{Secret, SecretKey};
    let conns = "[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\nuser = \"u\"\n";
    let secrets = Arc::new(Secrets::session_only("tests"));
    let Some(mut r) = Rig::builder().connections(conns).secrets(secrets.clone()).scripted() else { return };
    let rec = r.rec.clone();
    let key = SecretKey::database("pg");
    // As the engine keeps an answer to its password question without Remember.
    secrets.set(&key, Secret::new("given-at-the-prompt"), false).unwrap();
    r.sidebar_select(kvero::sidebar::Row::Conn { id: "pg".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    let f = r.modal_mut::<ConnForm>();
    f.set_password("typed-for-the-test");
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let tests = commands(&rec, "Test");
    assert_eq!(tests.len(), 1);
    assert!(!tests[0].contains("typed-for-the-test"), "no password in the command");
    assert!(secrets.get(&key).is_some_and(|s| s.expose() == "given-at-the-prompt"), "the test did not touch it");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert!(secrets.get(&key).is_some_and(|s| s.expose() == "given-at-the-prompt"), "still there after Cancel");
}

/// R10: a test of the connection form with a typed password. The password goes with the test
/// and never into memory or the keyring under the connection, also when the test ends or the
/// form is saved; Save keeps it under the connection. A password question of such a test, also
/// one that comes after the form closed, is answered as any: the engine runs the test under no
/// id and keeps nothing it is given there (`crates/engine/tests/postgres.rs`,
/// `a_tests_password_is_kept_nowhere`).
#[test]
fn a_tests_password_stays_out_of_memory_and_the_keyring() {
    use kvero_core::secrets::SecretKey;
    let conns = "[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\nuser = \"u\"\n";
    let secrets = Arc::new(Secrets::memory_keyring());
    let Some(mut r) = Rig::builder().connections(conns).secrets(secrets.clone()).scripted() else { return };
    let rec = r.rec.clone();
    // Opens the form, types a password and presses Test; the test's number and id.
    let test = |r: &mut Rig, rec: &Recorder| -> (u64, String) {
        r.sidebar_select(kvero::sidebar::Row::Conn { id: "pg".into(), grouped: false });
        r.key(NamedKey::F2, NONE);
        let f = r.modal_mut::<ConnForm>();
        f.set_password("typed-for-the-test");
        r.tab_to::<ConnForm>("Test");
        r.key(NamedKey::Space, NONE);
        let last = rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
            Command::Test { test, connection, password, .. } => {
                assert!(password.as_ref().is_some_and(|p| p.expose() == "typed-for-the-test"), "the typed password goes with the test");
                Some((*test, connection.id.clone()))
            }
            _ => None,
        });
        last.expect("a test")
    };
    let kept = |id: &str| secrets.get(&SecretKey::database(id)).is_some();

    // The test ends: nothing of it is in memory.
    let (n, id) = test(&mut r, &rec);
    assert_eq!(id, "pg");
    assert!(!kept(&id), "not in memory while the test runs");
    r.event(Event::TestDone { test: n, result: Err(DbError::new(Stage::Login, "password authentication failed")) });
    assert!(!kept(&id), "nor when the test ended");
    for _ in 0..5 {
        if r.no_modal() {
            break;
        }
        r.key(NamedKey::Escape, NONE);
    }
    assert!(r.no_modal(), "Escape closes the form and what is over it");

    // Test, then Save before it ends: the connection keeps the password.
    let (_, id) = test(&mut r, &rec);
    assert!(!kept(&id));
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "saved; notice {:?}", r.notice());
    let saved = SecretKey::database("pg");
    let deadline = Instant::now() + T;
    while secrets.get(&saved).is_none() {
        assert!(Instant::now() < deadline, "the connection keeps the typed password");
        std::thread::sleep(Duration::from_millis(10));
    }

    // The test's password question comes after the form closed: the engine asks it for a
    // connection of no id, and the answer goes back as for any question.
    let kind = PromptKind::DatabasePassword { connection: None, name: "Shop".into(), user: "u".into(), retry: true, place: Box::default() };
    r.event(Event::Prompt { prompt: 7, kind });
    let p = r.modal_mut::<PromptDialog>();
    assert!(!p.remember(), "a test keeps nothing: Remember is not offered");
    p.set_secret(0, "given-late");
    r.key(NamedKey::Enter, NONE);
    let answered = rec.0.lock().unwrap().iter().any(|c| matches!(c, Command::Answer { prompt: 7, answer: Answer::Secret { .. } }));
    assert!(answered, "the answer goes to the engine");
}

const DIALOG_CONNS: &str = "[ssh.acme-jump]\nhost = \"jump.acme.example\"\nuser = \"andreas\"\n\n\
[[connection]]\nid = \"erp1\"\nname = \"ACME ERP prod\"\ngroup = \"ACME\"\nenv = \"prod\"\nengine = \"sqlite\"\ndatabase = \"$DIR/erp.sqlite\"\nmcp = \"run\"\n\n\
[[connection]]\nid = \"shop\"\nname = \"shop-pg\"\nenv = \"dev\"\nengine = \"postgres\"\nhost = \"db.shop.internal\"\ndatabase = \"shop\"\n";

/// Plays the connection test of the form on top to its end: `passed` stages, then `info`.
fn pass_test(r: &mut Rig, passed: &[Stage], info: kvero_engine::SessionInfo) {
    let test = r.rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
        Command::Test { test, .. } => Some(*test),
        _ => None,
    });
    let test = test.expect("a test was sent");
    for &passed in passed {
        r.event(Event::TestStep { test, passed });
    }
    r.event(Event::TestDone { test, result: Ok(info) });
}

/// The connection form on top lies inside the window, and its steps show whole between its
/// header and its footer.
fn steps_show(r: &Rig) {
    let d = r.modal::<ConnForm>().dialog();
    let window = Rect::new(0, 0, r.w as i32, r.h as i32);
    let (panel, view, steps) = (d.rect(), d.view(), d.steps_rect());
    assert_eq!(window.intersect(&panel), panel, "the panel stays inside the window");
    assert!(view.y >= panel.y && view.bottom() <= panel.bottom());
    assert!(steps.h > 0 && steps.y >= view.y && steps.bottom() <= view.bottom(), "the steps show whole: {steps:?} in {view:?}");
}

/// A form taller than the window scrolls between its header and its footer, so all of it can
/// be reached (it was cut off at the footer): the form for Azure Monitor Logs after a test that
/// got through, in a window 600 px tall, and a SQL Server profile through SSH with MCP on, in
/// one 800 px tall. The panel stays inside the window, and the steps show down to their last
/// line, whom `az` signed in as.
#[test]
fn a_form_taller_than_the_window_scrolls() {
    let Some(mut r) = Rig::builder().window(1280, 600).scripted() else { return };
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    for _ in 0..4 {
        r.key(NamedKey::ArrowRight, NONE); // Azure Monitor Logs
    }
    r.key(NamedKey::Tab, NONE); // environment
    r.key(NamedKey::Tab, NONE);
    r.type_text("Shop telemetry");
    for _ in 0..4 {
        r.key(NamedKey::Tab, NONE); // the group, the target, the sign-in, the ID
    }
    r.type_text("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let signed_in = kvero_engine::SignedIn { account: Some("ann@contoso.com".into()), tenant: Some("72f988bf-86f1-41af-91ab-2d7cd011db47".into()) };
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::AzureLogs,
        server_version: None,
        database: None,
        schema: None,
        tls: true,
        legacy_tls: false,
        signed_in: Some(signed_in),
    };
    pass_test(&mut r, &[Stage::Token, Stage::Tcp, Stage::Tls, Stage::Query], info);
    let last = r.modal::<ConnForm>().steps().last().unwrap().clone();
    assert!(last.detail.as_deref().is_some_and(|d| d.starts_with("signed in as ann@contoso.com")), "{last:?}");
    steps_show(&r);
    assert!(r.modal::<ConnForm>().dialog().scrolled() > 0, "scrolled down to the steps");

    // The wheel brings the top back, the steps going under the footer; Tab then brings each
    // field into view as it gets the keyboard, down to the last.
    r.send(Input::WheelLines { x: 0.0, y: 20.0, mods: NONE });
    let d = r.modal::<ConnForm>().dialog();
    assert_eq!(d.scrolled(), 0);
    assert!(d.steps_rect().y >= d.view().bottom(), "under the footer now");
    let mut seen = Vec::new();
    while seen.last().map(String::as_str) != Some("Tenant") {
        r.key(NamedKey::Tab, NONE);
        let f = r.modal::<ConnForm>();
        let Some(label) = f.focused_field() else { continue };
        let (top, bottom) = f.dialog().form.focus_span().expect("a field has the keyboard");
        let view = f.dialog().view();
        assert!(top >= view.y && bottom <= view.bottom(), "{label} shows: {top}..{bottom} in {view:?}");
        seen.push(label.to_string());
        assert!(seen.len() < 20, "Tab never reaches the tenant: {seen:?}");
    }
    assert!(r.modal::<ConnForm>().dialog().scrolled() > 0, "scrolled down to the last fields");

    // SQL Server through an SSH host, with MCP clients let in, in the usual window.
    let conns = "[ssh.acme-jump]\nhost = \"jump.acme.example\"\n\n[[connection]]\nid = \"erp\"\nname = \"ACME ERP\"\nengine = \"mssql\"\n\
        ssh = \"acme-jump\"\nhost = \"10.0.4.12\"\ndatabase = \"erp\"\nuser = \"report\"\nmcp = \"run\"\n";
    let Some(mut r) = Rig::builder().connections(conns).scripted() else { return };
    r.sidebar_select(Row::Conn { id: "erp".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: Some("16.0.4135".into()),
        database: Some("erp".into()),
        schema: None,
        tls: true,
        legacy_tls: false,
        signed_in: None,
    };
    pass_test(&mut r, &[Stage::SshAuth, Stage::Channel, Stage::Tls, Stage::Login], info);
    steps_show(&r);
}

/// Opens a new connection's form, chooses Azure Monitor Logs and Tabs to the name.
fn new_azure_form(r: &mut Rig) {
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    for _ in 0..4 {
        r.key(NamedKey::ArrowRight, NONE); // Azure Monitor Logs
    }
    r.key(NamedKey::Tab, NONE); // environment
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Name"));
}

/// Down to the content's end with the wheel, then a click on the footer's button `b`.
fn scroll_down_and_click<B: Fn(&ConnForm) -> usize>(r: &mut Rig, b: B) {
    r.send(Input::WheelLines { x: 640.0, y: -50.0, mods: NONE });
    let f = r.modal::<ConnForm>();
    let d = f.dialog();
    assert!(d.scrolled() > 0, "scrolled down");
    let at = d.form.button_rect(b(f)).unwrap();
    r.click(at.x + 4, at.y + 4, MouseButton::Left);
}

/// The field with the keyboard in the connection form shows whole between its header and footer.
fn focus_shows(r: &Rig) -> bool {
    let d = r.modal::<ConnForm>().dialog();
    let (top, bottom) = d.form.focus_span().expect("a field has the keyboard");
    top >= d.view().y && bottom <= d.view().bottom()
}

/// In a window too short for the form, Save and Test refused for a field scrolled out of view
/// give it the keyboard, which brings it into view: here the Azure form's missing name, with
/// the content scrolled to its end and the button clicked. The SSH profile form does the same.
#[test]
fn a_refused_save_shows_the_field_it_is_refused_for() {
    let Some(mut r) = Rig::builder().window(1280, 460).scripted() else { return };
    let rec = r.rec.clone();
    new_azure_form(&mut r);
    for _ in 0..4 {
        r.key(NamedKey::Tab, NONE); // the group, the target, the sign-in, the ID
    }
    r.type_text("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    scroll_down_and_click(&mut r, |f| f.dialog().form.primary_button().unwrap());
    let f = r.modal::<ConnForm>();
    assert_eq!(f.field("Name").unwrap().1, Some("missing"), "refused at the name");
    assert_eq!((f.focused_field(), f.focused_button()), (Some("Name"), None), "the name has the keyboard");
    assert!(focus_shows(&r), "and shows: {:?} in {:?}", f.dialog().form.focus_span(), f.dialog().view());

    // Test, refused alike: nothing is sent.
    scroll_down_and_click(&mut r, |_| 0);
    let f = r.modal::<ConnForm>();
    assert_eq!(f.focused_field(), Some("Name"));
    assert!(focus_shows(&r));
    assert!(commands(&rec, "Test").is_empty());

    // The SSH profile form, saved without a host, gives the host's field the keyboard.
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    r.tab_to::<ConnForm>("SSH profile…");
    r.key(NamedKey::Space, NONE);
    r.modal_mut::<SshForm>().set_name("acme-jump");
    for _ in 0..12 {
        if r.modal::<SshForm>().focused_button() == Some("Save") {
            break;
        }
        r.key(NamedKey::Tab, NONE);
    }
    r.key(NamedKey::Space, NONE);
    let f = r.modal::<SshForm>();
    assert_eq!((f.focused_field(), f.focused_button()), (Some("Host and port"), None), "refused at the host");
}

/// While a choice's options are open, the content stays where it was under them: a press on
/// the scrollbar closes the options, as a press anywhere outside them does, and scrolls
/// nothing; the steps of a test that come meanwhile scroll into view once they are closed.
#[test]
fn the_content_does_not_scroll_under_an_open_choice() {
    let Some(mut r) = Rig::builder().window(1280, 600).scripted() else { return };
    new_azure_form(&mut r);
    r.type_text("Shop telemetry");
    for _ in 0..2 {
        r.key(NamedKey::Tab, NONE); // the group, the target
    }
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Target"));
    r.key(NamedKey::Space, NONE);
    let d = r.modal::<ConnForm>().dialog();
    assert!(d.form.choice_open(), "the target's options are open");
    let view = d.view();
    assert_eq!(d.scrolled(), 0);
    // The bar's track near the bottom of the view, under its thumb: a page down, were the
    // options closed.
    r.click(view.right() - 4, view.bottom() - 6, MouseButton::Left);
    let d = r.modal::<ConnForm>().dialog();
    assert_eq!(d.scrolled(), 0, "nothing scrolled under the options");
    assert!(!d.form.choice_open(), "the press closed them");
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Target"));

    // A test under way, its steps under the fields; the options open again, up at the top.
    for _ in 0..2 {
        r.key(NamedKey::Tab, NONE); // the sign-in, the ID
    }
    r.type_text("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    r.send(Input::WheelLines { x: 640.0, y: 50.0, mods: NONE });
    for _ in 0..12 {
        if r.modal::<ConnForm>().focused_field() == Some("Target") {
            break;
        }
        r.key(NamedKey::Tab, NONE);
    }
    r.key(NamedKey::Space, NONE);
    let d = r.modal::<ConnForm>().dialog();
    let at = d.scrolled();
    assert!(d.form.choice_open() && d.steps_rect().y >= d.view().bottom(), "the steps are under the footer");
    let test = r.rec.0.lock().unwrap().iter().find_map(|c| match c {
        Command::Test { test, .. } => Some(*test),
        _ => None,
    });
    r.event(Event::TestStep { test: test.expect("a test was sent"), passed: Stage::Token });
    let d = r.modal::<ConnForm>().dialog();
    assert_eq!(d.scrolled(), at, "a step that came scrolls nothing while the options are open");
    assert!(d.form.choice_open());
    // Closed, the step scrolls the content towards the steps, as far as the target, which has
    // the keyboard, stays in view.
    r.key(NamedKey::Escape, NONE);
    let d = r.modal::<ConnForm>().dialog();
    assert!(!d.form.choice_open() && r.top::<ConnForm>().is_some(), "Esc closed the options only");
    assert!(d.scrolled() > at, "towards the steps");
    assert!(focus_shows(&r), "the target still shows");
}

/// Images of the dialogs and forms for a person to look at, in the themes and at twice the
/// scale, written where `snapshots::snapshots` writes its own (`$KVERO_SNAPSHOT_DIR`): the
/// connection form with the environment its name sets and after a failed test, the script form
/// over it, the confirmation of a write on production and of an `UPDATE` without a `WHERE`, the
/// pin form, the export dialog, the path prompt, a plain confirmation, the request card, and the
/// engine's questions. Ignored, as that one is.
#[test]
#[ignore = "writes snapshot images to look at; see the header of main.rs"]
fn dialog_snapshots() {
    let variants = [("dark", Theme::default(), 1.0), ("light", Theme::of(LATTE), 1.0), ("dark-2x", Theme::default(), 2.0)];
    for (variant, theme, scale) in variants.clone() {
        let Some(mut r) = Rig::builder().connections(DIALOG_CONNS).theme(theme.clone(), scale).start() else { return };
        sqlite_file(r.dir.path(), "erp.sqlite");
        let s = |r: &mut Rig, name: &str| r.snap(&format!("{name}-{variant}"));
        r.chord("p", M::CONTROL);
        r.type_text("ACME ERP prod");
        r.key(NamedKey::Enter, NONE);
        r.run_to_end("SELECT 1 AS id, 'Müller GmbH' AS customer, 'Zürich' AS city");

        // A write on production: the safety question, Cancel focused, before and after it is
        // armed (the window came back long ago, as for the request card below).
        r.editor_mut(0).set_text("DELETE FROM orders\n WHERE created_at < '2026-11-05';");
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        assert!(r.top::<Confirm>().is_some());
        s(&mut r, "d28-confirm-write");
        r.window_focus_at(true, Instant::now() - Duration::from_secs(5));
        s(&mut r, "d28b-confirm-write-armed");
        r.key(NamedKey::Escape, NONE);
        // Without a WHERE, in a batch, here and off production.
        let batch = "INSERT INTO log (what) VALUES ('fix');\nUPDATE orders\n   SET paid = 1;\nSELECT count(*) FROM orders";
        r.run_all(batch);
        s(&mut r, "d28c-no-where-prod");
        r.key(NamedKey::Escape, NONE);
        r.switch_to("shop-pg");
        r.run_all(batch);
        s(&mut r, "d28d-no-where-dev");
        r.key(NamedKey::Escape, NONE);
        r.switch_to("ACME ERP prod");

        // The connection form, its environment set by the name, and with a test that failed at
        // its stage.
        r.focus(Focus::Sidebar);
        r.chord("n", M::CONTROL);
        r.key(NamedKey::Tab, NONE);
        r.key(NamedKey::Tab, NONE);
        r.type_text("ACME CRM prod");
        s(&mut r, "d07b-conn-form-environment");
        r.key(NamedKey::Escape, NONE);
        r.chord("n", M::CONTROL);
        r.key(NamedKey::Tab, NONE); // environment
        for _ in 0..3 {
            r.key(NamedKey::ArrowRight, NONE);
        }
        r.key(NamedKey::Tab, NONE);
        r.type_text("New server");
        r.key(NamedKey::Tab, NONE);
        r.type_text("ACME");
        r.key(NamedKey::Tab, NONE);
        r.type_text("127.0.0.1");
        r.key(NamedKey::Tab, NONE);
        r.type_text("1");
        r.tab_to::<ConnForm>("Test");
        r.key(NamedKey::Space, NONE);
        r.pump_until("the test", |a| top::<ConnForm>(a).is_some_and(|f| f.test.as_ref().is_some_and(|t| t.result.is_some())));
        s(&mut r, "d07-conn-form");
        // The script form over it, opened beside "Before connecting".
        r.tab_to::<ConnForm>("Script…");
        r.key(NamedKey::Space, NONE);
        let f = r.modal_mut::<ScriptForm>();
        f.set("Name", "acme-firewall");
        f.set("Command", "~/bin/allow-me --rule \"kvero acme\"");
        s(&mut r, "d30-script-form");
        r.key(NamedKey::Escape, NONE);
        r.key(NamedKey::Escape, NONE);

        // The pin form, the export dialog, the path prompt and a plain confirmation.
        r.focus(Focus::Editor);
        r.chord("P", M::CONTROL | M::SHIFT);
        s(&mut r, "d05-pin-form");
        r.key(NamedKey::Escape, NONE);
        r.chord("e", M::CONTROL);
        s(&mut r, "d33-export-dialog");
        r.key(NamedKey::Escape, NONE);
        std::fs::write(r.dir.path().join("monthly_report.sql"), "SELECT 1;\n").unwrap();
        std::fs::write(r.dir.path().join("monthly_totals.sql"), "SELECT 2;\n").unwrap();
        r.chord("o", M::CONTROL);
        r.type_text("mon");
        r.key(NamedKey::Tab, NONE);
        s(&mut r, "d19-open-file");
        r.key(NamedKey::Escape, NONE);
        r.sidebar_select(kvero::sidebar::Row::Conn { id: "shop".into(), grouped: false });
        r.key(NamedKey::Delete, NONE);
        s(&mut r, "d21-confirm");
        r.key(NamedKey::Escape, NONE);

        // An MCP client's request on production: the card, before and after it is armed.
        use kvero::control::ControlEvent;
        use kvero_core::assist::Request;
        let now = Instant::now();
        r.focus(Focus::Editor);
        r.control(ControlEvent::Connected(1));
        r.control(ControlEvent::Request {
            bridge: 1,
            call: 0,
            request: Request::Hello { project: "~/work/erp-reports".into(), client: Some("claude-code".into()) },
        });
        let ask = Request::Run {
            connection: "ACME ERP prod".into(),
            sql: "SELECT city, count(*) AS orders, sum(total) AS total\n  FROM orders\n GROUP BY city\n ORDER BY total DESC;\nSELECT count(*) FROM orders"
                .into(),
            note: "Totals per city, to check the monthly report's numbers.".into(),
            timespan: None,
        };
        r.control(ControlEvent::Request { bridge: 1, call: 1, request: ask.clone() });
        r.control(ControlEvent::Request { bridge: 1, call: 2, request: ask });
        r.chord("A", M::CONTROL | M::SHIFT);
        s(&mut r, "d41-mcp-card");
        r.window_focus_at(true, now - Duration::from_secs(5));
        r.draw();
        s(&mut r, "d42-mcp-card-armed");
        r.key(NamedKey::Escape, NONE);
        r.stop_events();
    }
    // The engine's questions, on scripted events.
    for (variant, theme, scale) in variants {
        let Some(mut r) = Rig::builder().theme(theme.clone(), scale).scripted() else { return };
        let key = UnknownHostKey {
            host: "jump.acme.example".into(),
            port: 2222,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM".into(),
            other_known_types: vec!["ssh-rsa".into()],
            certificate_set_aside: None,
            chain: Default::default(),
        };
        r.event(Event::Prompt { prompt: 1, kind: PromptKind::HostKey(key.clone()) });
        r.snap(&format!("d10-hostkey-{variant}"));
        r.key(NamedKey::Escape, NONE);
        let set_aside = UnknownHostKey { certificate_set_aside: Some("it expired on 2026-10-01".into()), other_known_types: vec![], ..key };
        r.event(Event::Prompt { prompt: 5, kind: PromptKind::HostKey(set_aside) });
        r.snap(&format!("d10-hostkey-certificate-{variant}"));
        r.key(NamedKey::Escape, NONE);
        let target = LoginTarget { profile: "acme-jump".into(), user: "andreas".into(), host: "jump.acme.example".into(), port: 22, chain: Default::default() };
        let Some(mut k) = Rig::builder().theme(theme.clone(), scale).keyring().scripted() else { return };
        k.event(Event::Prompt { prompt: 2, kind: PromptKind::SshPassword { target: target.clone(), can_remember: true } });
        k.type_text("secret");
        k.snap(&format!("d11-password-{variant}"));
        let round = KeyboardInteractive {
            target,
            name: "Duo two-factor".into(),
            instructions: "Enter your password, then the code from the app.".into(),
            prompts: vec![("Password:".into(), false), ("Passcode or option (1-3):".into(), true)],
        };
        r.event(Event::Prompt { prompt: 3, kind: PromptKind::KeyboardInteractive(round) });
        r.snap(&format!("d12-keyboard-interactive-{variant}"));
        r.key(NamedKey::Escape, NONE);
        r.event(Event::Prompt {
            prompt: 4,
            kind: PromptKind::DatabasePassword {
                connection: Some("c".into()),
                name: "ACME ERP prod".into(),
                user: "report".into(),
                retry: true,
                place: moved_logins::place(Some("old.acme.example")),
            },
        });
        r.snap(&format!("d13-db-password-{variant}"));
        r.key(NamedKey::Escape, NONE);
        let place = moved_logins::place(Some("old.acme.example"));
        r.event(Event::Prompt { prompt: 5, kind: PromptKind::HandOver { name: "ACME ERP prod".into(), auth: DbAuth::EntraCli, place, kept: true } });
        r.snap(&format!("d13-hand-over-{variant}"));
        r.key(NamedKey::Escape, NONE);
        let tab = r.tabs()[0].id();
        let changed = HostKeyFailure::Changed {
            host: "jump.acme.example".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:Zm9vYmFyYmF6cXV4cXV1eHF1dXhxdXV4cXV1eHF1dXg".into(),
            trusted: Some("SHA256:b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2s".into()),
            trusted_added: None,
            known_hosts: "/home/u/.ssh/known_hosts".into(),
            line: 3,
        };
        r.run_of(tab, 1).send(&mut r, RunEvent::Started);
        let error = DbError::new(Stage::HostKey, "Host key: the key of jump.acme.example has CHANGED.").with_host_key(changed);
        r.run_of(tab, 1).send(&mut r, RunEvent::Done { summary: Summary { error: Some(error), ..Summary::default() }, recorded: true });
        r.snap(&format!("d14-hostkey-changed-{variant}"));
        r.key(NamedKey::Escape, NONE);
    }
}
