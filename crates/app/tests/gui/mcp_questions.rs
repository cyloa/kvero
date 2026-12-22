//! The engine's questions (a password, a host key, outdated TLS, a script) that a request of the
//! MCP client raised: `describe` and `check_sql` may have to connect, and the question then says
//! first that the client caused it and not the user.

use super::*;

const SHOP: &str = "[[connection]]\nid = \"shop\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\nmcp = \"run\"\n\n[[connection]]\nid = \"logs\"\nname = \"Logs\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\nmcp = \"run\"\n";
const WHO: &str = "claude-code via MCP · shop-backend";
const SAID: &str = "Raised by a request of an MCP client, not by you: claude-code via MCP · shop-backend";

fn rig() -> Option<Rig> {
    Rig::builder().connections(SHOP).mcp("shop-backend").mcp_client("claude-code").scripted()
}

/// Every command a client's request sends to a connection's schema session names the client as
/// the request card does, so a connect it needs asks in its name: `describe`, `check_sql`, the
/// tables of its KQL and the estimate of a run the user approved. What the user loads names none.
#[test]
fn the_schema_session_learns_whose_request_it_works_for() {
    let Some(mut r) = rig() else { return };
    let sent = |r: &mut Rig, request: Option<Request>| {
        let before = r.rec.0.lock().unwrap().len();
        match request {
            Some(request) => _ = r.request(request),
            None => r.open_card(),
        }
        let cmds = r.rec.0.lock().unwrap();
        cmds[before..]
            .iter()
            .filter_map(|c| match c {
                Command::ForClient { client, command } => Some((client.clone(), format!("{command:?}").split([' ', '{']).next().unwrap().to_string())),
                Command::LoadSchema { .. } | Command::Check { .. } | Command::Estimate { .. } | Command::Describe { .. } => panic!("in nobody's name: {c:?}"),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let named = |what: &str| (WHO.to_string(), what.to_string());
    let shop = || "Shop".to_string();

    let describe = Request::Describe { connection: shop(), filter: None, page: 0 };
    assert_eq!(sent(&mut r, Some(describe)), [named("Describe")]);
    let check = Request::CheckSql { connection: shop(), sql: "SELECT 1".into() };
    assert_eq!(sent(&mut r, Some(check)), [named("Check")]);
    let kql = Request::CheckSql { connection: "Logs".into(), sql: "AppRequests | take 1".into() };
    let loads = sent(&mut r, Some(kql));
    assert!(!loads.is_empty() && loads.iter().all(|c| *c == named("LoadSchema")), "{loads:?}");

    let run = Request::Run { connection: shop(), sql: "SELECT 1".into(), note: "Looks".into(), timespan: None };
    assert_eq!(sent(&mut r, Some(run)), []);
    assert_eq!(sent(&mut r, None), [], "nothing is planned for the card");
    let before = r.rec.0.lock().unwrap().len();
    r.wait_armed();
    r.press("Run");
    let tab = r.mcp_tab("shop");
    let run = r.start(tab);
    run.statement(&mut r, 0, 0..8);
    let cmds = r.rec.0.lock().unwrap();
    let asked: Vec<_> =
        cmds[before..].iter().filter_map(|c| if let Command::ForClient { client, command } = c { Some((client.as_str(), &**command)) } else { None }).collect();
    assert!(matches!(asked[..], [(WHO, Command::Estimate { .. })]), "{asked:?}");
}

/// Whatever is asked, a question of the client's connect says so before anything else, and is
/// answered as any other. One of a connect the user made says nothing of it.
#[test]
fn a_question_raised_by_the_client_says_so_first() {
    let Some(mut r) = rig() else { return };
    let target = LoginTarget { profile: "jump".into(), user: "deploy".into(), host: "jump.example".into(), port: 22, chain: Default::default() };
    let key = UnknownHostKey {
        host: "jump.example".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:abc".into(),
        other_known_types: Vec::new(),
        certificate_set_aside: None,
        chain: Default::default(),
    };
    let (connection, name) = (Some("shop".to_string()), "Shop".to_string());
    let kinds = [
        PromptKind::HostKey(key),
        PromptKind::SshPassword { target: target.clone(), can_remember: true },
        PromptKind::KeyPassphrase { target, key: "id_ed25519".into(), can_remember: false },
        PromptKind::DatabasePassword { connection: connection.clone(), name: name.clone(), user: "app".into(), retry: false, place: Box::default() },
        PromptKind::EntraToken { connection: connection.clone(), name: name.clone(), again: false, place: Box::default() },
        PromptKind::LegacyTls { connection, name: name.clone(), host: "db".into(), reason: "refused".into() },
        PromptKind::RunScript { name, profile: None, scope: None, script: "fw".into(), command: "fw --allow".into(), kept: true },
    ];
    for (i, kind) in kinds.into_iter().enumerate() {
        let prompt = i as u64 + 1;
        r.event(Event::ClientPrompt { client: WHO.into(), prompt, kind: kind.clone() });
        assert_eq!(r.modal::<PromptDialog>().message().lines().next(), Some(SAID), "{kind:?}");
        r.key(NamedKey::Escape, NONE);
        assert!(r.no_modal());
        assert!(matches!(r.rec.0.lock().unwrap().last(), Some(Command::Answer { prompt: p, .. }) if *p == prompt), "{kind:?}: answered");

        r.event(Event::Prompt { prompt: 100 + prompt, kind: kind.clone() });
        let d = r.modal::<PromptDialog>();
        assert!(!d.message().contains("MCP") && !d.body_text().contains("MCP"), "{kind:?}");
        r.key(NamedKey::Escape, NONE);
    }
}

/// A client that names itself, or its project, with a long text does not push the question out
/// of view.
#[test]
fn a_long_name_is_cut_in_the_question() {
    let long = "long name ".repeat(50);
    let Some(mut r) = Rig::builder().connections(SHOP).mcp(&long).mcp_client(&long).scripted() else { return };
    r.request(Request::Describe { connection: "Shop".into(), filter: None, page: 0 });
    let cmds = r.rec.0.lock().unwrap();
    let client = cmds.iter().find_map(|c| if let Command::ForClient { client, .. } = c { Some(client.clone()) } else { None }).expect("a describe was sent");
    assert!(client.chars().count() <= 100, "{client}");
}
