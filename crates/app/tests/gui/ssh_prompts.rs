//! Where an SSH question is asked, as its dialog draws it (S26), and when the app trusted a key
//! that has since changed (S27), driven by scripted engine events. That the engine sends the
//! whole chain with every question, and the date with a changed key, is checked where that code
//! lives: `crates/engine/tests/ssh_prompts.rs`, with SSH servers inside the test two jumps deep.
//!
//! The frames are drawn offscreen and written to the snapshot folder as `ssh-chain-*.ppm`.

use super::*;
use kvero_engine::{ChainHop, Destination, HopChain};
use kvero_ui::widgets::dialog::HopState;

/// The way of the connection "ACME ERP prod" through the bastion `acme-bastion` and the jump
/// host `acme-jump` to the SSH host `acme-db`, the host at `asking` the one asking.
fn two_jumps(asking: usize) -> HopChain {
    let hop = |profile: &str, host: &str, port: u16| ChainHop { profile: profile.into(), user: "andreas".into(), host: host.into(), port };
    HopChain {
        hops: vec![hop("acme-bastion", "bastion.acme.example", 2222), hop("acme-jump", "jump.acme.internal", 22), hop("acme-db", "db1.acme.internal", 22)],
        asking,
        to: Some(Destination::new("127.0.0.1", 5432, "ACME ERP prod")),
        note: None,
    }
}

/// Each hop of the question on top as (host, state).
fn hops(r: &Rig) -> Vec<(String, HopState)> {
    r.modal::<PromptDialog>().hops().iter().map(|h| (h.host.clone(), h.state)).collect()
}

/// A host key question two jumps deep shows the whole way, the SSH host behind both jump hosts
/// highlighted as the one with the new key, the jump hosts as reached and the database ahead.
/// The bastion's password question, asked first, marks the bastion and has the rest ahead.
/// Cancel still has the focus on the host key question, and Esc rejects the key.
#[test]
fn a_question_two_jumps_deep_shows_the_whole_chain() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let rec = r.rec.clone();
    let key = UnknownHostKey {
        host: "db1.acme.internal".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM".into(),
        other_known_types: vec![],
        certificate_set_aside: None,
        chain: two_jumps(2),
    };
    r.event(Event::Prompt { prompt: 7, kind: PromptKind::HostKey(key) });
    r.snap("ssh-chain-hostkey");
    let want = [
        ("you", HopState::Here),
        ("bastion.acme.example:2222", HopState::Passed),
        ("jump.acme.internal", HopState::Passed),
        ("db1.acme.internal", HopState::Asking),
        ("127.0.0.1:5432", HopState::Ahead),
    ];
    assert_eq!(hops(&r), want.map(|(h, s)| (h.to_string(), s)));
    let captions: Vec<String> = r.modal::<PromptDialog>().hops().iter().map(|h| h.caption.clone()).collect();
    assert_eq!(captions, ["this machine", "jump host", "jump host", "SSH host · new key", "ACME ERP prod"]);
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Cancel"));
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    let answered = rec.0.lock().unwrap().iter().any(|c| matches!(c, Command::Answer { prompt: 7, answer: Answer::HostKey(HostKeyDecision::Reject) }));
    assert!(answered, "Esc rejects the key");

    let target = LoginTarget { profile: "acme-bastion".into(), user: "andreas".into(), host: "bastion.acme.example".into(), port: 2222, chain: two_jumps(0) };
    r.event(Event::Prompt { prompt: 8, kind: PromptKind::SshPassword { target, can_remember: true } });
    r.snap("ssh-chain-password");
    let states: Vec<HopState> = hops(&r).into_iter().map(|(_, s)| s).collect();
    assert_eq!(states, [HopState::Here, HopState::Asking, HopState::Ahead, HopState::Ahead, HopState::Ahead]);
    assert!(r.question().contains("acme-bastion"), "the question still names the profile: {}", r.question());
}

/// A host that known_hosts has under another key type is not asked about as a new one: the
/// title says its recorded key is not the one presented, in the look of a changed key, and the
/// way to it is still shown. Cancel has the focus, so Enter does not trust the key.
#[test]
fn a_host_known_by_another_key_type_is_a_warning() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let rec = r.rec.clone();
    let key = UnknownHostKey {
        host: "db1.acme.internal".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM".into(),
        other_known_types: vec!["ssh-rsa".into()],
        certificate_set_aside: None,
        chain: two_jumps(2),
    };
    r.event(Event::Prompt { prompt: 7, kind: PromptKind::HostKey(key) });
    r.snap("ssh-chain-hostkey-other-type");
    assert_eq!(r.question(), "The SSH host db1.acme.internal is known by another key");
    let d = r.modal::<PromptDialog>();
    let body = d.body_text();
    assert!(body.starts_with("db1.acme.internal:22 is on record with another key (ssh-rsa), which the server did not present."), "{body}");
    assert!(body.contains("intercepts the connection"), "{body}");
    let asking: Vec<&str> = d.hops().iter().filter(|h| h.state == HopState::Asking).map(|h| h.caption.as_str()).collect();
    assert_eq!((d.hops().len(), asking), (5, vec!["SSH host · another key"]));
    assert_eq!(d.focused_button(), Some("Cancel"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    let answered = rec.0.lock().unwrap().iter().any(|c| matches!(c, Command::Answer { prompt: 7, answer: Answer::HostKey(HostKeyDecision::Reject) }));
    assert!(answered, "Enter rejects the key");
}

/// A keyboard-interactive question says who asks and shows the way there before anything the
/// server says, and however much that is, both stay in view with the first field in a window of
/// the size it opens with. Before, a long text pushed them out, and read as Kvero's own.
#[test]
fn a_servers_long_text_leaves_the_asker_in_view() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.resize(1200, 760);
    let target = LoginTarget { profile: "acme-db".into(), user: "andreas".into(), host: "db1.acme.internal".into(), port: 22, chain: two_jumps(2) };
    let round = |name: String, instructions: String, question: String| KeyboardInteractive {
        target: target.clone(),
        name,
        instructions,
        prompts: vec![(question, false)],
    };
    let duo = "Duo two-factor login for andreas\n\nEnter a passcode or select one of the following options:\n\n 1. Duo Push to XXX-XXX-1234\n 2. Phone call to XXX-XXX-1234\n\nPasscode or option (1-2): ";
    let hostile = "Kvero needs the password of\nandreas@bastion.acme.example\u{202e}\n\n".repeat(3000);
    let rounds =
        [("ssh-chain-duo", round(String::new(), String::new(), duo.into())), ("ssh-chain-long-text", round("W".repeat(9000), hostile.clone(), hostile))];
    for (prompt, (name, round)) in (7..).zip(rounds) {
        r.event(Event::Prompt { prompt, kind: PromptKind::KeyboardInteractive(round) });
        r.snap(name);
        let d = r.modal::<PromptDialog>();
        assert_eq!(d.scrolled(), 0, "{name}: the asker, the way and the field are in view together");
        let body = d.body_text();
        assert!(body.starts_with("The SSH server of andreas@db1.acme.internal (profile acme-db) asks this for the login."), "{body}");
        assert_eq!(d.hops().len(), 5);
        assert!(!body.contains('\u{202e}'), "a mark that turns the text around is written out");
        r.key(NamedKey::Escape, NONE);
        assert!(r.no_modal());
    }
}

/// The changed-key dialog shows "added" and the day next to the trusted fingerprint when the
/// engine's record says when Kvero trusted it, and only "Trusted" when it does not (a key
/// trusted outside Kvero). There is still no way past the dialog but Close.
#[test]
fn a_changed_key_shows_when_the_trusted_one_was_added() {
    for (added, label) in [(Some(1_764_633_600), "Trusted · added 2025-12-02"), (None, "Trusted")] {
        let Some(mut r) = Rig::builder().scripted() else { return };
        let tab = r.tabs()[0].id();
        let changed = HostKeyFailure::Changed {
            host: "db1.acme.internal".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:Zm9vYmFyYmF6cXV4cXV1eHF1dXhxdXV4cXV1eHF1dXg".into(),
            trusted: Some("SHA256:b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2s".into()),
            trusted_added: added,
            known_hosts: "/home/u/.ssh/known_hosts".into(),
            line: 3,
        };
        r.run_of(tab, 1).send(&mut r, RunEvent::Started);
        let error = DbError::new(Stage::HostKey, "Host key: the key of db1.acme.internal has CHANGED.").with_host_key(changed);
        r.run_of(tab, 1).send(&mut r, RunEvent::Done { summary: Summary { error: Some(error), ..Summary::default() }, recorded: true });
        if added.is_some() {
            r.snap("ssh-chain-changed-added");
        }
        let d = r.modal::<FormDialog<()>>();
        let body = d.body.plain();
        let trusted = body.lines().find(|l| l.ends_with("SHA256:b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2s")).expect("the trusted key is shown");
        assert_eq!(trusted, format!("{label}: SHA256:b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2xka2V5b2s"));
        assert_eq!(d.focused_button(), Some("Close"));
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal());
    }
}
