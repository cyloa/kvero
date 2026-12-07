//! Tests of the SSH login: which methods are tried in which order, when a remembered secret is
//! sent and when the user is asked, and how the log names what was tried.

use super::super::test_server::*;
use super::*;
use crate::profile::DEFAULT_IDENTITY_FILES;

/// The log reads as the error texts have always named what was tried.
#[test]
fn attempts_read_as_before() {
    let path = PathBuf::from("/k/id_ed25519");
    let texts: Vec<String> = [
        Attempt::Agent { keys: 1 },
        Attempt::Agent { keys: 2 },
        Attempt::AgentUnavailable { why: "no SSH_AUTH_SOCK".into() },
        Attempt::Key { path: path.clone(), state: KeyState::Offered },
        Attempt::Key { path, state: KeyState::PassedOver },
        Attempt::Password { remembered: true },
        Attempt::Password { remembered: false },
        Attempt::PasswordNotOffered,
        Attempt::KeyboardInteractive,
    ]
    .into_iter()
    .map(|a| a.to_string())
    .collect();
    assert_eq!(
        texts,
        [
            "publickey from the agent (1 key)",
            "publickey from the agent (2 keys)",
            "agent (no SSH_AUTH_SOCK)",
            "publickey /k/id_ed25519",
            "key file /k/id_ed25519",
            "remembered password",
            "password",
            "password (not offered by the server)",
            "keyboard-interactive",
        ]
    );
    let partial = Tried { attempt: Attempt::Password { remembered: false }, more_required: true };
    assert_eq!(partial.to_string(), "password (accepted, more required)");
}

/// A remembered password the server refuses is asked for once; cancelling that question
/// reports the refusal, not a cancel.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_stored_password_is_asked_for_once() {
    let dir = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some("right"), None);
    let r = login(stored_password("stale-secret"), answers.clone(), dir.path()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["password"]);

    let answers = Answers::new(None, None);
    let e = login(stored_password("stale-secret"), answers.clone(), dir.path()).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
    assert!(text.contains(STORED_PASSWORD_REFUSED) && !text.contains("stale-secret"), "{text}");
    assert_eq!(answers.asked(), ["password"]);

    let answers = Answers::new(Some("wrong too"), None);
    let e = login(stored_password("stale-secret"), answers.clone(), dir.path()).await.err().unwrap();
    assert_eq!(e.stage(), crate::Stage::Auth);
    assert_eq!(answers.asked(), ["password"], "asked once, not again and again");

    let answers = Answers::new(None, None);
    assert!(login(stored_password("right"), answers.clone(), dir.path()).await.is_ok());
    assert!(answers.asked().is_empty());
}

/// A server that takes the password only through keyboard-interactive gets the remembered
/// one at its hidden password prompt. One it refuses is asked for once, the server's own
/// prompts then going to the prompter; cancelling that reports the refusal. Without a
/// remembered one the prompts are asked, once.
#[tokio::test(flavor = "current_thread")]
async fn a_remembered_password_goes_to_a_keyboard_interactive_password_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    let server = TestServer { methods: methods(&[MethodKind::KeyboardInteractive]), kbd_password: true, ..TestServer::default() };
    let hop = |p: &str| test_hop(stored_password(p));

    let answers = Answers::keyboard("wrong");
    let r = connect_to(server.clone(), &env, &hop("right"), answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert!(answers.asked().is_empty());

    let answers = Answers::keyboard("right");
    let r = connect_to(server.clone(), &env, &hop("stale-secret"), answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["keyboard-interactive"]);

    let answers = Answers::new(None, None);
    let e = connect_to(server.clone(), &env, &hop("stale-secret"), answers.clone()).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
    assert!(text.contains(STORED_PASSWORD_REFUSED) && !text.contains("stale-secret"), "{text}");
    assert_eq!(answers.asked(), ["keyboard-interactive"]);

    let answers = Answers::keyboard("wrong");
    let e = connect_to(server, &env, &test_hop(SshAuth::Password { password: None }), answers.clone()).await.err().unwrap();
    assert_eq!(e.stage(), crate::Stage::Auth, "{e}");
    assert_eq!(answers.asked(), ["keyboard-interactive"], "asked once, not again");
}

/// The password policy, pinned: a remembered password the server refuses is sent once and
/// never again; the user is then asked, once, whatever the answer; and a cancel of that
/// question reports the refusal. The same through the password method and through a
/// keyboard-interactive password prompt. What the server got is checked by name.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_remembered_password_is_sent_once_and_then_asked_for_once() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    let by_password = TestServer { methods: methods(&[MethodKind::Password]), ..TestServer::default() };
    let by_kbd = TestServer { methods: methods(&[MethodKind::KeyboardInteractive]), kbd_password: true, ..TestServer::default() };
    for (server, method, question) in [(by_password, "password", "password"), (by_kbd, "kbd", "keyboard-interactive")] {
        for (case, answer, sent, ok) in [
            ("the right answer", Some("right"), &["stale", "right"][..], true),
            ("a wrong answer", Some("wrong"), &["stale", "wrong"][..], false),
            ("a cancel", None, &["stale"][..], false),
        ] {
            let server = TestServer { tries: Arc::default(), ..server.clone() };
            let tries = server.tries.clone();
            let answers = match method {
                "password" => Answers::new(answer, None),
                _ => Answers::keyboard_or_cancel(answer),
            };
            let r = connect_to(server, &env, &test_hop(stored_password("stale-secret")), answers.clone()).await;
            assert_eq!(r.is_ok(), ok, "{method}, {case}: {:?}", r.as_ref().err());
            let want: Vec<String> = sent.iter().map(|s| format!("{method} {s}")).collect();
            assert_eq!(*tries.lock().unwrap(), want, "{method}, {case}");
            assert_eq!(answers.asked(), [question], "{method}, {case}");
            if answer.is_none() {
                let text = r.err().unwrap().to_string();
                assert!(text.contains(STORED_PASSWORD_REFUSED), "{method}, {case}: {text}");
            }
        }
    }
}

/// The password policy, pinned: the user is never asked twice for the password. One asked
/// for and refused is not asked for again, through the password method or a
/// keyboard-interactive password prompt, and a password profile on a server that offers
/// both methods is asked through the password method alone.
#[tokio::test(flavor = "current_thread")]
async fn the_user_is_never_asked_twice_for_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    let server = |m: &[MethodKind]| TestServer { methods: methods(m), kbd_password: true, ..TestServer::default() };
    let both = [MethodKind::Password, MethodKind::KeyboardInteractive];
    for (case, server, remembered, answers, question, sent) in [
        ("the password method", server(&[MethodKind::Password]), None, Answers::new(Some("wrong"), None), "password", &["password wrong"][..]),
        ("keyboard-interactive", server(&[MethodKind::KeyboardInteractive]), None, Answers::keyboard("wrong"), "keyboard-interactive", &["kbd wrong"][..]),
        ("both methods", server(&both), None, Answers::new(Some("wrong"), Some("wrong")), "password", &["password wrong"][..]),
        ("both, remembered", server(&both), Some("stale-secret"), Answers::new(Some("wrong"), None), "password", &["password stale", "password wrong"][..]),
    ] {
        let tries = server.tries.clone();
        let auth = SshAuth::Password { password: remembered.map(Secret::from) };
        let e = connect_to(server, &env, &test_hop(auth), answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Auth, "{case}: {e}");
        assert_eq!(answers.asked(), [question], "{case}");
        assert_eq!(*tries.lock().unwrap(), sent, "{case}");
    }
}

/// A server that asks for the password again within one keyboard-interactive exchange,
/// after a wrong answer, is not answered again: the user is asked once, as everywhere else
/// ([`Remembered`]). With a remembered password, the question after its refusal is the one
/// question, and its cancel reports the refusal. Before, the prompter was asked at every
/// prompt the server sent, up to 16 times, and that cancel read as the user's.
#[tokio::test(flavor = "current_thread")]
async fn a_password_prompt_again_in_one_exchange_is_not_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    let server = TestServer { methods: methods(&[MethodKind::KeyboardInteractive]), kbd_password: true, kbd_again: 3, ..TestServer::default() };
    for (case, remembered, answer, sent) in [
        ("asked", None, Some("wrong"), &["kbd wrong"][..]),
        ("remembered, then asked", Some("stale-secret"), Some("wrong"), &["kbd stale", "kbd wrong"][..]),
        ("remembered, then cancelled", Some("stale-secret"), None, &["kbd stale"][..]),
    ] {
        let server = TestServer { tries: Arc::default(), ..server.clone() };
        let tries = server.tries.clone();
        let answers = Answers::keyboard_or_cancel(answer);
        let auth = SshAuth::Password { password: remembered.map(Secret::from) };
        let e = connect_to(server, &env, &test_hop(auth), answers.clone()).await.err().unwrap();
        assert_eq!(e.stage(), crate::Stage::Auth, "{case}: {e}");
        assert_eq!(answers.asked(), ["keyboard-interactive"], "{case}");
        assert_eq!(*tries.lock().unwrap(), sent, "{case}");
        if answer.is_none() {
            assert!(e.to_string().contains(STORED_PASSWORD_REFUSED), "{case}: {e}");
        }
    }
}

/// B26: a server with `AuthenticationMethods publickey,password` answers the key with a
/// partial success; the login goes on with the password, asked for. The same with a
/// one-time code by keyboard-interactive after the key.
#[tokio::test(flavor = "current_thread")]
async fn a_partial_success_goes_on_with_the_remaining_methods() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("id_test");
    let public = write_key(&key, 3);
    let auth = SshAuth::KeyFile { path: key.clone(), passphrase: None };
    let server = |after: &[MethodKind], otp: bool| TestServer {
        methods: methods(&[MethodKind::PublicKey]),
        keys: vec![public.clone()],
        after_key: methods(after),
        otp,
        ..TestServer::default()
    };
    let env = test_env(dir.path());

    let answers = Answers::new(Some("right"), None);
    let r = connect_to(server(&[MethodKind::Password], false), &env, &test_hop(auth.clone()), answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["password"]);

    let answers = Answers::keyboard("123456");
    let r = connect_to(server(&[MethodKind::KeyboardInteractive], true), &env, &test_hop(auth.clone()), answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["keyboard-interactive"]);

    // A wrong password after the key still fails, and says the key was taken.
    let answers = Answers::new(Some("wrong"), None);
    let e = connect_to(server(&[MethodKind::Password], false), &env, &test_hop(auth), answers.clone()).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
    assert!(text.contains("(accepted, more required)") && text.contains("password"), "{text}");
    assert!(!text.contains("wrong"), "{text}");
    assert_eq!(answers.asked(), ["password"]);
}

/// B27: `SshAuth::Default` for `Host bastion\n HostName bastion.example`, which names no
/// IdentityFile, tries ssh's default key files in the test's own `~/.ssh`; a server that
/// takes only a password, or only keyboard-interactive, gets it through the prompter.
#[tokio::test(flavor = "current_thread")]
async fn default_auth_tries_the_default_keys_then_asks() {
    let home = tempfile::tempdir().unwrap();
    let ssh_dir = home.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    let config = ssh_dir.join("config");
    std::fs::write(&config, "Host bastion\n HostName bastion.example\n").unwrap();
    let mut env = test_env(home.path());
    env.ssh_config = Some(config.clone());
    let cfg = crate::config::SshConfig::load(&config, &env).unwrap();
    let profile = crate::SshProfile::new("b", "bastion", SshAuth::Default);
    let hop = crate::profile::resolve(&cfg, &env, &profile).unwrap();
    let expected: Vec<_> = DEFAULT_IDENTITY_FILES.iter().map(|f| ssh_dir.join(f)).collect();
    assert_eq!(hop.identity_files, expected);

    let public = write_key(&ssh_dir.join("id_ed25519"), 5);
    let only_key = TestServer { methods: methods(&[MethodKind::PublicKey]), keys: vec![public], ..TestServer::default() };
    let answers = Answers::new(None, None);
    let r = connect_to(only_key, &env, &hop, answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert!(answers.asked().is_empty());

    // A server that takes only a password: before, "Tried: nothing".
    let only_password = TestServer { methods: methods(&[MethodKind::Password]), ..TestServer::default() };
    let answers = Answers::new(Some("right"), None);
    let r = connect_to(only_password, &env, &hop, answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["password"]);

    let only_kbd = TestServer { methods: methods(&[MethodKind::KeyboardInteractive]), otp: true, ..TestServer::default() };
    let answers = Answers::keyboard("123456");
    let r = connect_to(only_kbd, &env, &hop, answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["keyboard-interactive"]);

    // Without an ssh_config there is no folder to take default keys from.
    env.ssh_config = None;
    let hop = crate::profile::resolve(&cfg, &env, &profile).unwrap();
    assert!(hop.identity_files.is_empty());
}

/// B39: Default auth passes over a key file it cannot read and one whose passphrase
/// question was cancelled, and logs in with the next one. The server takes both keys, so
/// the encrypted one's passphrase is asked for.
#[tokio::test(flavor = "current_thread")]
async fn default_auth_goes_past_keys_it_cannot_use() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("id_broken");
    std::fs::write(&broken, "-----BEGIN OPENSSH PRIVATE KEY-----\nnot a key\n").unwrap();
    let encrypted = dir.path().join("id_encrypted");
    let enc_public = write_encrypted_key(&encrypted, 8, "unknown");
    let good = dir.path().join("id_good");
    let public = write_key(&good, 4);
    let mut hop = test_hop(SshAuth::Default);
    hop.identity_files = vec![broken.clone(), encrypted.clone(), good];
    let server = TestServer { methods: methods(&[MethodKind::PublicKey]), keys: vec![enc_public, public], ..TestServer::default() };
    let answers = Answers::new(None, None);
    let r = connect_to(server.clone(), &test_env(dir.path()), &hop, answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.asked(), ["passphrase"]);

    // Nothing left that works: the error names the keys passed over and why.
    hop.identity_files.pop();
    let e = connect_to(server, &test_env(dir.path()), &hop, Answers::new(None, None)).await.err().unwrap();
    let text = e.to_string();
    assert_eq!(e.stage(), crate::Stage::Auth, "{text}");
    assert!(text.contains("id_broken") && text.contains("its passphrase was not given"), "{text}");
}

/// Q2: a password or passphrase question says whether it is the profile's own (the secret
/// its `SshAuth` takes, which the application may keep and hand back), and every login
/// says where it starts and how it ended, so a kept secret goes in only once it worked.
#[tokio::test(flavor = "current_thread")]
async fn questions_say_whose_secret_they_ask_for_and_logins_how_they_ended() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());

    // The profile's own password, and one asked as `ssh` would for a profile without one.
    let password_only = TestServer { methods: methods(&[MethodKind::Password]), ..TestServer::default() };
    for (auth, own) in [(SshAuth::Password { password: None }, true), (SshAuth::Default, false)] {
        let answers = Answers::new(Some("right"), None);
        let r = connect_to(password_only.clone(), &env, &test_hop(auth), answers.clone()).await;
        assert!(r.is_ok(), "{:?}", r.err());
        assert_eq!(answers.own(), [("password", own)]);
        assert_eq!(answers.logins(), ["started test", "ended test ok"]);
    }
    let answers = Answers::new(Some("wrong"), None);
    let r = connect_to(password_only, &env, &test_hop(SshAuth::Password { password: None }), answers.clone()).await;
    assert!(r.is_err());
    assert_eq!(answers.logins(), ["started test", "ended test refused"]);

    // The profile's own key file, then one ssh_config names, which a partial success
    // asks for: only the first passphrase is the profile's own.
    let own_key = dir.path().join("id_own");
    write_encrypted_key(&own_key, 8, "unlock");
    let other_key = dir.path().join("id_other");
    write_encrypted_key(&other_key, 9, "unlock");
    let mut hop = test_hop(SshAuth::KeyFile { path: own_key, passphrase: None });
    hop.identity_files = vec![other_key];
    let two_keys = TestServer { methods: methods(&[MethodKind::PublicKey]), after_key: methods(&[MethodKind::PublicKey]), ..TestServer::default() };
    let answers = Answers::new(None, Some("unlock"));
    let r = connect_to(two_keys, &env, &hop, answers.clone()).await;
    assert!(r.is_ok(), "{:?}", r.err());
    assert_eq!(answers.own(), [("passphrase", true), ("passphrase", false)]);
    assert_eq!(answers.logins(), ["started test", "ended test ok"]);
}
