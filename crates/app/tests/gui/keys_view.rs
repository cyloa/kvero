//! Every key at a glance (Shift+F1): opened from every part of the window, by its key, by the
//! status bar and from the palette; what it lists is what the palette has a key for; typing
//! finds a key; and it leaves the keyboard where it was.

use kvero::state::CommandList;
use kvero_ui::theme::LATTE;
use kvero_ui::widgets::key_sheet::KeySheet;

use super::query_store::{SHOP, recording};
use super::store_page::open_by_key;
use super::*;

fn open(r: &mut Rig) {
    r.key(NamedKey::F1, M::SHIFT);
    assert!(r.top::<KeySheet>().is_some(), "Shift+F1 opens the sheet");
}

/// The rows that show: the group, the text, and the keys.
fn rows(r: &Rig) -> Vec<(String, String, Vec<String>)> {
    r.modal::<KeySheet>().rows().map(|(g, row)| (g.to_string(), row.text.clone(), row.keys.clone())).collect()
}

/// The keys of the row `text`, which has to show.
fn keys(r: &Rig, text: &str) -> Vec<String> {
    let all = rows(r);
    all.iter().find(|(_, t, _)| t == text).unwrap_or_else(|| panic!("no row {text:?} in {all:?}")).2.clone()
}

fn titles(r: &Rig) -> Vec<String> {
    let mut t: Vec<String> = rows(r).into_iter().map(|(g, ..)| g).collect();
    t.dedup();
    t
}

/// Its key opens it from every part of the window; the key again, Esc, the close button and a
/// click outside close it, and the keyboard is where it was.
#[test]
fn opens_from_every_part_and_goes_back() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("SELECT 1 AS n, 'x' AS word");
    r.key(NamedKey::F3, NONE);
    r.chord("f", M::CONTROL);
    assert_eq!(r.focused(), Focus::Find);
    open(&mut r);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.focused(), Focus::Find, "the find bar is still open");
    r.key(NamedKey::Escape, NONE);
    for part in [Focus::Editor, Focus::Results, Focus::Viewer, Focus::Sidebar] {
        match part {
            // F6 passes the viewer by: a click gives it the keys.
            Focus::Viewer => {
                let v = r.layout().viewer;
                r.click(v.x + v.w / 2, v.y + v.h / 2, MouseButton::Left);
            }
            part => r.focus(part),
        }
        assert_eq!(r.focused(), part);
        open(&mut r);
        r.key(NamedKey::F1, M::SHIFT);
        assert!(r.no_modal(), "its key closes it");
        assert_eq!(r.focused(), part);
    }
    open(&mut r);
    let c = r.modal::<KeySheet>().close_rect();
    r.click(c.x + c.w / 2, c.y + c.h / 2, MouseButton::Left);
    assert!(r.no_modal());
    open(&mut r);
    r.click(3, 3, MouseButton::Left);
    assert!(r.no_modal());
}

/// Whatever the palette has a key for is in the sheet with that key, in the same group and in
/// the same words, but for the few the sheet words its own way.
#[test]
fn it_lists_what_the_palette_has_a_key_for() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).scripted() else { return };
    r.key(NamedKey::F1, NONE);
    let told: Vec<(String, String)> = r.modal::<CommandList>().told().map(|(text, key, ..)| (text.to_string(), key.to_string())).collect();
    r.key(NamedKey::Escape, NONE);
    open(&mut r);
    let listed = rows(&r);
    let mut found = 0;
    for (text, key) in told.iter().filter(|(_, key)| !key.is_empty() && key != "colors.toml") {
        let text = match text.trim_end_matches('…') {
            "Every action and its key: this list" => "Search all actions",
            text => text,
        };
        let row = listed.iter().find(|(_, t, _)| t == text).unwrap_or_else(|| panic!("{text:?} is not in the sheet"));
        // Typing in the palette finds a table: its key opens it.
        assert!(row.2.contains(key) || (text, key.as_str()) == ("Go to a table or a view", "Type"), "{text}: {:?}, not {key}", row.2);
        found += 1;
    }
    assert!(found > 60, "{found}");
    assert!(listed.iter().all(|(_, text, keys)| !text.is_empty() && keys.iter().all(|k| !k.is_empty() && !k.ends_with(".toml"))), "{listed:?}");
    // Two keys do these.
    for (text, two) in [
        ("Switch the connection", ["Ctrl+P", "Ctrl+K"]),
        ("Redo", ["Ctrl+Shift+Z", "Ctrl+Y"]),
        ("Open the editor's menu", ["Shift+F10", "Menu"]),
        ("Open the tab's menu", ["Shift+F10", "Menu"]),
    ] {
        assert_eq!(keys(&r, text), two, "{text}");
    }
    assert_eq!(keys(&r, "Go to a table or a view"), ["F1"]);
    assert_eq!(keys(&r, "Insert a starter query (Azure Monitor Logs)"), ["Alt+1 …"]);
    assert_eq!(keys(&r, "Settings"), ["Ctrl+,"]);
    assert_eq!(keys(&r, "Keyboard shortcuts"), ["Shift+F1"]);
}

/// The keys of a Query Store page are in it wherever it is opened: after the others, and first
/// on such a page.
#[test]
fn the_pages_keys_come_first_on_a_page() {
    let Some(mut r) = Rig::builder().connections(SHOP).scripted() else { return };
    r.focus(Focus::Editor);
    open(&mut r);
    let elsewhere = titles(&r);
    assert_eq!((elsewhere[0].as_str(), elsewhere.last().unwrap().as_str()), ("Run", "Query Store page"), "{elsewhere:?}");
    r.key(NamedKey::Escape, NONE);
    open_by_key(&mut r, recording("shop"));
    open(&mut r);
    let on_page = titles(&r);
    assert_eq!((on_page[0].as_str(), on_page[1].as_str()), ("Query Store page", "Run"), "{on_page:?}");
    assert_eq!(on_page.len(), elsewhere.len());
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.focused(), Focus::Editor);
}

/// Typing finds by what a key does, in one's own words, and by the key itself; the keys typed
/// reach nothing behind the sheet.
#[test]
fn typing_finds_a_key() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).scripted() else { return };
    r.focus(Focus::Editor);
    for (typed, text) in
        [("abort", "Cancel the query"), ("ctrl+e", "Export the result"), ("preferences", "Settings"), ("next match", "Next match in the find bar")]
    {
        open(&mut r);
        r.type_text(typed);
        assert!(rows(&r).iter().any(|(_, t, _)| t == text), "{typed:?} finds {:?}", rows(&r));
        assert!(rows(&r).len() < 8, "{typed:?} finds {:?}", rows(&r));
        r.key(NamedKey::Escape, NONE);
    }
    assert_eq!(r.tab().editor().text(), "");
}

/// F1 in the sheet goes to the palette, which does what the sheet tells of, and Shift+F1 there
/// comes back; there is one of them at a time.
#[test]
fn the_palette_and_the_sheet_take_each_others_place() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).scripted() else { return };
    r.focus(Focus::Editor);
    open(&mut r);
    r.key(NamedKey::F1, NONE);
    assert!(r.top::<CommandList>().is_some());
    r.key(NamedKey::F1, M::SHIFT);
    assert!(r.top::<KeySheet>().is_some());
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal(), "nothing is left under it");
    assert_eq!(r.focused(), Focus::Editor);
    super::command_palette::choose(&mut r, "cheat", "Keyboard shortcuts");
    assert!(r.top::<KeySheet>().is_some());
}

/// "every key" in the status bar, after the grid's own keys, opens it by a click.
#[test]
fn the_status_bar_opens_it() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).window(1400, 700).scripted() else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.select(&mut r, "one", &[1, 2, 3]);
    run.done(&mut r);
    r.focus(Focus::Results);
    let at = r.status_rect("every key").expect("it shows");
    let (x, y) = (at.x + at.w / 2, at.y + at.h / 2);
    assert_eq!(r.rest_on(x, y).as_deref(), Some("Keyboard shortcuts (Shift+F1)"));
    r.click(x, y, MouseButton::Left);
    assert!(r.top::<KeySheet>().is_some());
}

/// The sheet and the ways to it, for a person to look at.
#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn keys_view_snapshots() {
    let sizes = [("dark", Theme::default(), 1.0, 1280, 800), ("light", Theme::of(LATTE), 1.0, 1600, 1000), ("dark-2x", Theme::default(), 2.0, 1280, 800)];
    for (variant, theme, scale, w, h) in sizes.into_iter().chain([("small", Theme::default(), 1.0, 480, 300)]) {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).theme(theme, scale).window(w, h).scripted() else { return };
        r.focus(Focus::Editor);
        r.snap(&format!("keys-0-window-{variant}"));
        open(&mut r);
        r.snap(&format!("keys-1-sheet-{variant}"));
        r.type_text("tab");
        r.snap(&format!("keys-2-typed-{variant}"));
    }
}
