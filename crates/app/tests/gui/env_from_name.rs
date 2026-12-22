//! The connection form sets the environment to prod by itself while the name, group or host says
//! production, until the user chooses one: everything that protects production hangs on it.

use super::*;

/// The environment the form shows, and the note under it.
fn env(r: &Rig) -> (String, Option<String>) {
    let (value, note) = r.modal::<ConnForm>().field("Environment").expect("every connection has one");
    (value, note.map(str::to_string))
}

const PROD: &str = "prod: confirm writes";

fn says(what: &str, word: &str) -> (String, Option<String>) {
    (PROD.into(), Some(format!("Set because the {what} says \"{word}\"")))
}

fn none() -> (String, Option<String>) {
    ("None".into(), None)
}

/// Tabs to the field labelled `label`.
fn to_field(r: &mut Rig, label: &str) {
    for _ in 0..40 {
        if r.modal::<ConnForm>().focused_field() == Some(label) {
            return;
        }
        r.key(NamedKey::Tab, NONE);
    }
    panic!("Tab never reaches {label}");
}

/// Types `text` into the field labelled `label` in place of what it held (Tab selects it).
fn retype(r: &mut Rig, label: &str, text: &str) {
    if r.modal::<ConnForm>().focused_field() == Some(label) {
        r.chord("a", M::CONTROL);
    }
    to_field(r, label);
    r.key(NamedKey::Backspace, NONE);
    r.type_text(text);
}

fn new_connection(r: &mut Rig) {
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    assert_eq!(env(r), none(), "nothing says production yet");
}

/// Typing a word for production in the name, the group or the host sets the environment, which
/// shows with the reason; it goes back to None once no field says so. What is saved is what
/// shows.
#[test]
fn a_name_that_says_production_sets_the_environment() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    new_connection(&mut r);
    retype(&mut r, "Name", "ERP prod");
    assert_eq!(env(&r), says("name", "prod"));
    // Typed on, it is another word.
    r.type_text("ucts");
    assert_eq!(env(&r), none());
    retype(&mut r, "Host and port", "db.live.example.com");
    assert_eq!(env(&r), says("host", "live"));
    retype(&mut r, "Group", "PRODUCTION");
    assert_eq!(env(&r), says("group", "PRODUCTION"), "the first of them is the reason");
    retype(&mut r, "Group", "ACME");
    assert_eq!(env(&r), says("host", "live"), "the host still says so");
    // The host field of an engine without one says nothing any more, and it does again with it.
    to_field(&mut r, "Engine");
    for _ in 0..3 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    assert_eq!(r.modal::<ConnForm>().draft.engine, kvero_core::driver::Engine::Sqlite);
    assert_eq!(env(&r), none());
    retype(&mut r, "Name", "Shop erpprod01");
    assert_eq!(env(&r), says("name", "erpprod01"));
    retype(&mut r, "File", "shop.sqlite");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "saved");
    let saved = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    assert!(saved.contains("env = \"prod\""), "{saved}");
}

/// What the user chose stays, whatever the names say: with the arrow keys, from the list, and
/// "None" picked from it though it was set already.
#[test]
fn a_choice_by_the_user_stays() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    // The automatic prod changed to staging.
    new_connection(&mut r);
    retype(&mut r, "Name", "ERP prod");
    to_field(&mut r, "Environment");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(env(&r), ("staging".into(), None), "the note goes with it");
    retype(&mut r, "Name", "ERP live");
    assert_eq!(env(&r), ("staging".into(), None));
    // Prod taken over as the user's own: it stays without the word.
    r.key(NamedKey::Escape, NONE);
    new_connection(&mut r);
    retype(&mut r, "Name", "ERP prod");
    to_field(&mut r, "Environment");
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(env(&r), (PROD.into(), None), "picked again from the list");
    retype(&mut r, "Name", "ERP");
    assert_eq!(env(&r), (PROD.into(), None));
    // "None" picked from the list, before any name.
    r.key(NamedKey::Escape, NONE);
    new_connection(&mut r);
    to_field(&mut r, "Environment");
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Enter, NONE);
    retype(&mut r, "Name", "ERP prod");
    assert_eq!(env(&r), none(), "None is a choice too");
    // Laid out again for another engine, it is still the user's.
    to_field(&mut r, "Engine");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(env(&r), none());
    // Opening the list and closing it chooses nothing.
    r.key(NamedKey::Escape, NONE);
    new_connection(&mut r);
    to_field(&mut r, "Environment");
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Escape, NONE);
    assert!(r.top::<ConnForm>().is_some(), "Esc closed the list only");
    retype(&mut r, "Name", "ERP prod");
    assert_eq!(env(&r), says("name", "prod"));
}

/// A saved connection keeps the environment it was saved with, "None" too, when it is opened and
/// when its name is typed anew. A copy keeps what it copied; one without an environment gets it
/// from the name it is given, unless the name it was copied from said production already.
#[test]
fn saved_connections_and_copies() {
    let conns = format!(
        "{}{}{}",
        sqlite_conn("a", "ERP prod", "a.sqlite", ""),
        sqlite_conn("b", "ERP test", "b.sqlite", ""),
        sqlite_conn("c", "Shop", "c.sqlite", "env = \"dev\"")
    );
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    let select = |r: &mut Rig, id: &str| r.sidebar_select(Row::Conn { id: id.into(), grouped: false });
    select(&mut r, "a");
    r.key(NamedKey::F2, NONE);
    assert_eq!(env(&r), none(), "saved without one");
    retype(&mut r, "Name", "ERP live");
    assert_eq!(env(&r), none());
    r.key(NamedKey::Escape, NONE);

    for (id, name, want) in [("a", "ERP live", none()), ("b", "ERP live", says("name", "live")), ("c", "Shop live", ("dev".into(), None))] {
        let before = r.conns().file.connections().len();
        select(&mut r, id);
        r.chord("d", M::CONTROL);
        assert_eq!(r.conns().file.connections().len(), before + 1, "the copy is saved first");
        assert_ne!(env(&r).0, PROD, "{id}: the copy opens as it was saved");
        assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Name"));
        retype(&mut r, "Name", name);
        assert_eq!(env(&r), want, "a copy of {id}");
        r.key(NamedKey::Escape, NONE);
    }
}

/// "as seen from the SSH host" is the hint of the host field only while there is an SSH host.
#[test]
fn the_host_hint_follows_the_ssh_choice() {
    let conns = "[ssh.jump]\nhost = \"gw\"\nuser = \"root\"\n";
    let Some(mut r) = Rig::builder().connections(conns).scripted() else { return };
    new_connection(&mut r);
    let hint = |r: &mut Rig| r.modal_mut::<ConnForm>().hint("Host and port").unwrap();
    assert_eq!(hint(&mut r), "a name or an IP address");
    to_field(&mut r, "SSH");
    r.key(NamedKey::ArrowRight, NONE);
    assert!(r.modal_mut::<ConnForm>().read().ssh.is_some());
    assert_eq!(hint(&mut r), "as seen from the SSH host");
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(hint(&mut r), "a name or an IP address");
    // SQL Server's says how to name an instance, SSH or not.
    to_field(&mut r, "Engine");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(hint(&mut r), "host or host\\INSTANCE");
}

/// The note is drawn under the choice at the smallest window too, in its muted colour.
#[test]
fn the_note_shows_in_a_small_window() {
    let Some(mut r) = Rig::builder().window(480, 300).scripted() else { return };
    new_connection(&mut r);
    retype(&mut r, "Name", "ERP");
    let before = r.buf.clone();
    r.type_text(" prod");
    assert_eq!(env(&r), says("name", "prod"));
    // Over the name, right under the environment.
    let view = r.modal::<ConnForm>().dialog().view();
    let changed = (view.y..view.bottom()).filter(|y| (view.x..view.right()).any(|x| r.buf[(y * 480 + x) as usize] != before[(y * 480 + x) as usize])).count();
    assert!(changed > 20, "{changed} rows of pixels changed");
}
