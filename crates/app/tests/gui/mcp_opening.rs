//! A `connections.toml` changed outside Kvero that would let an MCP client do more: what it
//! opens is held back until one question about it is answered, also when the change came while
//! Kvero was closed. A change made in Kvero's own forms and menus asks nothing.

use kvero::mcp_hub::GrantFor;
use kvero::sidebar::{Group, Section};
use kvero_core::config::{ConnectionsFile, Env, McpAccess};
use kvero_ui::widgets::palette::Palette;

use super::*;

/// Three profiles: one open to the schema, one on prod open to runs, one closed.
const SHOP: &str = "[[connection]]\nid = \"look\"\nname = \"Shop look\"\nengine = \"sqlite\"\ndatabase = \"$DIR/a.sqlite\"\nmcp = \"schema\"\n\n\
     [[connection]]\nid = \"prod\"\nname = \"Shop prod\"\nengine = \"sqlite\"\ngroup = \"Live\"\ndatabase = \"$DIR/b.sqlite\"\nenv = \"prod\"\nmcp = \"run\"\n\n\
     [[connection]]\nid = \"shut\"\nname = \"ACME secret\"\nengine = \"sqlite\"\ngroup = \"Live\"\ndatabase = \"$DIR/c.sqlite\"\n";

/// `SHOP` as an MCP client that can write the file would have it: the first open to runs, the
/// second no longer prod, and a connection of its own.
fn opened() -> String {
    let new = "\n[[connection]]\nid = \"new\"\nname = \"Mine\"\nengine = \"sqlite\"\ndatabase = \"$DIR/d.sqlite\"\nenv = \"dev\"\nmcp = \"run\"\n";
    format!("{}{new}", SHOP.replace("mcp = \"schema\"", "mcp = \"run\"").replace("env = \"prod\"", "env = \"dev\""))
}

fn shop() -> Option<Rig> {
    Rig::builder().connections(SHOP).mcp("/home/me/shop-backend").scripted()
}

/// How far connection `id` is open now, for the hub, the engine and the tabs.
fn open(r: &Rig, id: &str) -> (McpAccess, Option<Env>) {
    let c = r.conns().get(id).unwrap();
    let sent = r.rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
        Command::SetConfig { connections, .. } => Some(connections.iter().find(|c| c.id == id).cloned().unwrap()),
        _ => None,
    });
    let sent = sent.expect("a SetConfig was sent");
    assert_eq!((sent.mcp, sent.env), (c.mcp, c.env), "the engine has what the app has");
    (c.mcp, c.env)
}

/// Nothing is asked; a failure says what is.
#[track_caller]
fn nothing_asked(r: &Rig) {
    assert!(r.no_modal(), "asked: {}", r.top::<Confirm>().map(|_| r.confirm_dialog().body.plain()).unwrap_or_default());
}

/// Whether the question is on top.
fn asked(r: &Rig) -> bool {
    matches!(r.top::<Confirm>(), Some(Confirm::OpenToMcp { .. }))
}

/// The question's text, its paragraphs in lines.
fn question(r: &Rig) -> String {
    assert!(asked(r), "the question is on top");
    r.confirm_dialog().body.plain()
}

fn answer(r: &mut Rig, button: &str) {
    r.wait_armed();
    r.confirm_with(button);
    assert!(!asked(r));
}

fn access_of(v: &Value, name: &str) -> Option<String> {
    v["connections"].as_array().unwrap().iter().find(|c| c["name"] == name).map(|c| c["access"].as_str().unwrap().to_string())
}

const HELD: [(&str, (McpAccess, Option<Env>)); 4] = [
    ("look", (McpAccess::Schema, None)),
    ("prod", (McpAccess::Run, Some(Env::Prod))),
    ("shut", (McpAccess::Off, None)),
    ("new", (McpAccess::Off, Some(Env::Dev))),
];

/// What the file opens is held back while the question is open and after "Keep as before",
/// for the client's requests and for grants, and the question names each connection. It is not
/// asked again for the same file, also not at the next start.
#[test]
fn what_the_file_opens_waits_for_the_user() {
    let Some(mut r) = shop() else { return };
    r.rewrite_config(&opened());
    let text = question(&r);
    for line in ["Shop look: MCP from schema to run", "Shop prod: dev instead of prod", "Mine: MCP from off to run"] {
        assert!(text.contains(line), "{line:?} is not in {text}");
    }
    assert!(!text.contains("ACME secret"), "nothing changed for it: {text}");
    assert!(text.find("Shop prod") < text.find("Shop look"), "a lost production mark comes first: {text}");
    let holds = |r: &mut Rig| {
        for (id, want) in HELD {
            assert_eq!(open(r, id), want, "{id}");
        }
        let c = r.request(Request::ListConnections);
        let v = r.answer(c);
        assert_eq!((access_of(&v, "Shop look").as_deref(), access_of(&v, "Mine")), (Some("schema"), None), "{v}");
        let c = r.request(Request::Run { connection: "Shop look".into(), sql: "SELECT 1".into(), note: String::new(), timespan: None });
        assert!(r.answer(c)["refused"].is_string(), "the schema is all it may read");
        let prod = r.conns().get("prod").unwrap();
        assert!(!r.grant(&prod, GrantFor::Session), "no grants on prod");
    };
    holds(&mut r);

    // The button to keep it has the keyboard, and neither answers at once.
    assert_eq!(r.confirm_dialog().focused_button(), Some("Keep as before"));
    r.key(NamedKey::Enter, NONE);
    r.click(5, 5, MouseButton::Left);
    assert!(asked(&r), "a key or click on its way as the window came back answers nothing");
    r.wait_armed();
    r.key(NamedKey::Enter, NONE);
    assert!(!asked(&r));
    holds(&mut r);
    r.refocus();
    assert!(!asked(&r), "the user has answered for this file");
    let on_disk = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    assert!(on_disk.contains("name = \"Mine\""), "the file stays as it is: {on_disk}");
    let mut next = r.next_run();
    next.refocus();
    assert!(!asked(&next) && open(&next, "look") == HELD[0].1, "answered, also at the next start");
}

/// "Allow" lets it all hold, and is kept for the next start.
#[test]
fn allowed_the_file_holds_as_it_is() {
    let Some(mut r) = shop() else { return };
    r.rewrite_config(&opened());
    answer(&mut r, "Allow");
    let all = [("look", (McpAccess::Run, None)), ("prod", (McpAccess::Run, Some(Env::Dev))), ("new", (McpAccess::Run, Some(Env::Dev)))];
    for (id, want) in all {
        assert_eq!(open(&r, id), want, "{id}");
    }
    let mut next = r.next_run();
    next.refocus();
    assert!(!asked(&next));
    assert_eq!(open(&next, "look"), all[0].1);
}

/// A question is about the file it names. Changed again meanwhile, the file is asked about
/// anew, so the answer covers nothing it did not say; put back, there is nothing to ask.
#[test]
fn a_question_is_about_the_file_as_it_is() {
    let Some(mut r) = shop() else { return };
    let run = SHOP.replace("mcp = \"schema\"", "mcp = \"run\"");
    r.rewrite_config(&run);
    assert!(question(&r).contains("Shop look") && !question(&r).contains("Mine"));
    r.rewrite_config(&opened());
    assert!(question(&r).contains("Mine"), "{}", question(&r));
    r.rewrite_config(SHOP);
    assert!(r.no_modal(), "one question, and nothing is opened any more");
    // What closes something holds at once, and up again it is a change like any other.
    r.rewrite_config(&SHOP.replace("mcp = \"run\"", "mcp = \"off\""));
    assert!(!asked(&r));
    assert_eq!(open(&r, "prod"), (McpAccess::Off, Some(Env::Prod)));
    r.rewrite_config(SHOP);
    assert!(question(&r).contains("Shop prod: MCP from off to run"));
    assert_eq!(open(&r, "prod"), (McpAccess::Off, Some(Env::Prod)));
}

/// A change made while Kvero was closed is found at the next start. The first start of a
/// version that keeps the record takes the file as it is, and the record is the user's alone.
#[test]
fn a_change_made_while_closed_is_found_at_the_start() {
    let Some(mut r) = shop() else { return };
    r.refocus();
    assert!(!asked(&r), "the first start asks nothing");
    assert_eq!(open(&r, "prod"), HELD[1].1);
    let record = agreed_path(r.dir.path());
    let text = std::fs::read_to_string(&record).unwrap();
    assert!(!text.contains("Shop") && !text.contains("sqlite"), "no name and no place of a database: {text}");
    assert_ne!(kvero_platform::paths::is_private(&record), Some(false));

    std::fs::write(connections_path(r.dir.path()), opened()).unwrap();
    let mut next = r.next_run();
    assert_eq!(open(&next, "look"), HELD[0].1, "held before anything is asked");
    next.refocus();
    assert!(question(&next).contains("Shop prod: dev instead of prod"));
    // Not answered, it is asked again.
    let mut again = next.next_run();
    again.refocus();
    assert!(asked(&again));
    answer(&mut again, "Allow");
    // A record that cannot be read says nothing was agreed to.
    std::fs::write(&record, "[[connection").unwrap();
    let mut damaged = again.next_run();
    damaged.refocus();
    assert!(question(&damaged).contains("Shop look: MCP from off to run"));
}

/// A file that is not there for a while (its synced folder is not mounted) takes nothing back:
/// what was agreed holds again when it is.
#[test]
fn a_file_that_was_away_is_not_asked_about() {
    let Some(mut r) = shop() else { return };
    let (path, away) = (connections_path(r.dir.path()), r.dir.path().join("away"));
    std::fs::rename(&path, &away).unwrap();
    r.refocus();
    assert!(r.conns().get("prod").is_none(), "read again without it");
    std::fs::rename(&away, &path).unwrap();
    r.refocus();
    nothing_asked(&r);
    assert_eq!(open(&r, "prod"), HELD[1].1);
}

/// The question waits while another dialog is open, and comes when it closes; what the file
/// opens is held back all the while.
#[test]
fn the_question_waits_for_other_dialogs() {
    let Some(mut r) = shop() else { return };
    r.chord("p", M::CONTROL);
    assert!(r.top::<Palette>().is_some());
    r.rewrite_config(&opened());
    assert!(r.top::<Palette>().is_some(), "the switcher stays on top");
    assert_eq!(open(&r, "look"), HELD[0].1);
    r.key(NamedKey::Escape, NONE);
    assert!(asked(&r));
}

/// What the user sets in Kvero is not asked about: in the form, which shows a connection as
/// it is held, and in a group's menu, which leaves the environment held. A copy is open as far
/// as its original.
#[test]
fn what_is_set_in_kvero_asks_nothing() {
    let Some(mut r) = shop() else { return };
    r.rewrite_config(&opened());
    answer(&mut r, "Keep as before");

    // The form of a held connection: saved untouched, it writes what it shows.
    let saved = |r: &mut Rig, id: &str, level: Option<McpAccess>| {
        r.sidebar_select(Row::Conn { id: id.into(), grouped: id == "prod" });
        r.key(NamedKey::F2, NONE);
        assert_eq!(r.modal::<ConnForm>().draft.mcp, r.conns().get(id).unwrap().mcp, "the form shows what holds");
        if let Some(level) = level {
            while r.modal::<ConnForm>().focused_field() != Some("MCP") {
                r.key(NamedKey::Tab, NONE);
            }
            while r.modal_mut::<ConnForm>().read().mcp != level {
                r.key(NamedKey::ArrowRight, NONE);
            }
        }
        r.tab_to::<ConnForm>("Save");
        r.key(NamedKey::Enter, NONE);
        nothing_asked(r);
    };
    saved(&mut r, "look", None);
    assert_eq!(open(&r, "look"), HELD[0].1);
    let file = |r: &Rig| ConnectionsFile::load(&connections_path(r.dir.path())).unwrap();
    assert_eq!(file(&r).connection("look").unwrap().mcp, McpAccess::Schema, "written as it was shown");
    saved(&mut r, "look", Some(McpAccess::Run));
    assert_eq!(open(&r, "look"), (McpAccess::Run, None));

    // The group's menu sets the level, not the environment, which the file says is dev.
    r.rewrite_config(&(SHOP.replace("env = \"prod\"", "env = \"dev\"").replace("mcp = \"run\"", "mcp = \"schema\"")));
    answer(&mut r, "Keep as before");
    let group = Row::Group(Group::Named("Live".into()));
    let at = r.sidebar().row_rect(&group).unwrap();
    r.click(at.x + 40, at.y + at.h / 2, MouseButton::Right);
    r.menu_pick("MCP for the group: run");
    assert_eq!(open(&r, "prod"), (McpAccess::Run, Some(Env::Prod)), "the level is the user's, the mark is still held");
    assert_eq!(open(&r, "shut"), (McpAccess::Run, None));
    assert_eq!(file(&r).connection("prod").unwrap().env, Some(Env::Dev), "the menu writes the level alone");
}

/// The Azure view's tables open connections too: set from outside, they are held back for what
/// is listed now and later, and a level chosen in the view's own menu is not asked about.
#[test]
fn azure_tables_changed_from_outside_wait_as_well() {
    use azure_view::{APP_CONN, SET_UP, SUB, answer as list_all};
    let Some(mut r) = Rig::builder().connections(SET_UP).scripted() else { return };
    // Before anything is listed there is nothing to name, and nothing is agreed to either.
    r.rewrite_config("[azure.global]\nmcp = \"run\"\n");
    nothing_asked(&r);
    r.chord("m", M::CONTROL | M::SHIFT);
    list_all(&mut r);
    assert_eq!(r.conns().get(APP_CONN).unwrap().mcp, McpAccess::Off);
    assert!(!r.conns().built(APP_CONN).unwrap().open_to_mcp);
    assert!(question(&r).contains("shop-ai: MCP from off to run"), "{}", question(&r));
    answer(&mut r, "Allow");
    assert_eq!(r.conns().get(APP_CONN).unwrap().mcp, McpAccess::Run);

    // Closed by hand for the subscription, then chosen again in the view's menu.
    r.rewrite_config(&format!("[azure.global]\nmcp = \"run\"\n\n[azure.global.subscription.{SUB}]\nmcp = \"off\"\n"));
    nothing_asked(&r);
    assert_eq!(r.conns().get(APP_CONN).unwrap().mcp, McpAccess::Off);
    r.rewrite_config("[azure.global]\nmcp = \"run\"\n");
    answer(&mut r, "Keep as before");
    assert_eq!(r.conns().get(APP_CONN).unwrap().mcp, McpAccess::Off, "the table that closed it is gone");
    let header = r.sidebar().row_rect(&Row::Section(Section::Azure)).unwrap();
    r.click(header.x + 30, header.y + header.h / 2, MouseButton::Right);
    r.menu_pick("MCP for the whole account ▸");
    r.menu_pick("schema");
    nothing_asked(&r);
    assert_eq!(r.conns().get(APP_CONN).unwrap().mcp, McpAccess::Off, "the subscription is still held");
}
