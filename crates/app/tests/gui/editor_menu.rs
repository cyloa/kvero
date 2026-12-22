//! The editor's menu: a right click, Shift+F10 or the Menu key; run, the clipboard, and the way
//! on to the tab's own menu. On Azure Monitor Logs it holds the starter queries too
//! (`starters`).

use kvero_ui::widgets::textfield::Pos;

use super::*;

const TEXT: &str = "SELECT 1 AS one;\nSELECT 2 AS two;";

fn editor(text: &str) -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite("a", "Orders")).scripted()?;
    r.focus(Focus::Editor);
    r.set_sql(text);
    r.draw();
    Some(r)
}

/// The items of the open menu, each with whether it can be chosen.
fn items(r: &Rig) -> Vec<(String, bool)> {
    r.menu_entries().into_iter().map(|it| (it.label, it.enabled)).collect()
}

/// Where the editor drew the caret.
fn caret_at(r: &mut Rig) -> (i32, i32) {
    let i = r.tabs().active_index();
    let mut text = std::mem::replace(r.text(), kvero_ui::text::Text::for_test(14.0).expect("the fonts"));
    let c = r.editor_mut(i).field_mut().caret_rect(&mut text);
    *r.text() = text;
    (c.x, c.y + c.h / 2)
}

/// It lists what there is to do with the text, with its keys, greyed where that is nothing now.
#[test]
fn what_it_lists() {
    let Some(mut r) = editor("") else { return };
    let e = r.layout().editor;
    r.click(e.x + e.w / 2, e.y + e.h / 2, MouseButton::Right);
    let off = |label: &str| (label.to_string(), false);
    let on = |label: &str| (label.to_string(), true);
    assert_eq!(items(&r), [off("Run"), off("Run all"), off("Cut"), off("Copy"), on("Paste"), off("Select all"), on("This tab ▸")]);
    let keys: Vec<String> = r.menu_entries().into_iter().map(|it| it.hint).collect();
    assert_eq!(keys, ["Ctrl+Enter", "Ctrl+Shift+Enter", "Ctrl+X", "Ctrl+C", "Ctrl+V", "Ctrl+A", ""]);
    r.key(NamedKey::Escape, NONE);

    r.set_sql(TEXT);
    r.click(e.x + e.w / 2, e.y + e.h / 2, MouseButton::Right);
    assert_eq!(items(&r)[..4], [on("Run"), on("Run all"), off("Cut"), off("Copy")]);
    r.menu_pick("Run all");
    let tab = r.tab_id();
    assert_eq!(r.sent_runs(tab), [TEXT]);
    let run = r.start(tab);
    run.started(&mut r);
    let e = r.layout().editor;
    r.click(e.x + e.w / 2, e.y + e.h / 2, MouseButton::Right);
    assert_eq!(items(&r)[..2], [off("Run"), off("Run all")], "while one runs");
}

/// A right click moves the caret to the place clicked, and a click inside the selection keeps
/// it, for Run, Cut and Copy.
#[test]
fn a_right_click_and_the_selection() {
    let Some(mut r) = editor(TEXT) else { return };
    let tab = r.tab_id();
    // Where line 1 (the second) is, seven characters in.
    r.active_editor_mut().field_mut().set_cursor(Pos::new(1, 7));
    r.draw();
    let second = caret_at(&mut r);
    r.active_editor_mut().field_mut().select(Pos::new(0, 0), Pos::new(0, 6));
    r.draw();
    r.focus(Focus::Sidebar);
    r.click(second.0, second.1, MouseButton::Right);
    assert_eq!(r.focused(), Focus::Editor);
    let f = r.tab().editor().field();
    assert_eq!((f.cursor(), f.selection()), (Pos::new(1, 7), None), "outside the selection the caret goes there");
    r.menu_pick("Run");
    assert_eq!(r.sent_runs(tab), ["SELECT 2 AS two"], "the statement clicked on");
    let run = r.start(tab);
    run.done(&mut r);

    r.focus(Focus::Editor);
    r.active_editor_mut().field_mut().select(Pos::new(1, 0), Pos::new(1, 15));
    r.draw();
    r.click(second.0, second.1, MouseButton::Right);
    assert!(r.tab().editor().field().selection().is_some(), "a click inside keeps it");
    assert_eq!(items(&r)[0], ("Run the selection".to_string(), true));
    r.menu_pick("Cut");
    assert_eq!(r.host.clipboard.as_deref(), Some("SELECT 2 AS two"));
    assert_eq!(r.tab().editor().text(), "SELECT 1 AS one;\n;");
    // Paste and Select all, as their keys do.
    r.click(second.0, second.1, MouseButton::Right);
    r.menu_pick("Select all");
    r.key(NamedKey::ContextMenu, NONE);
    r.menu_pick("Paste");
    assert_eq!(r.tab().editor().text(), "SELECT 2 AS two");
    assert_eq!(r.focused(), Focus::Editor);
}

/// Shift+F10 and the Menu key open it at the caret, its first item lit; its last item leads to
/// the tab's menu, as does Right on it. Outside the editor the key opens the tab's menu itself.
#[test]
fn from_the_keyboard_and_on_to_the_tabs_menu() {
    let Some(mut r) = editor(TEXT) else { return };
    for (key, mods) in [(NamedKey::F10, M::SHIFT), (NamedKey::ContextMenu, NONE)] {
        r.active_editor_mut().field_mut().set_cursor(Pos::new(1, 7));
        r.draw();
        r.key(key, mods);
        assert_eq!(r.menu_lit().as_deref(), Some("Run"));
        let (at, menu) = (caret_at(&mut r), r.menu_rect().expect("drawn"));
        assert!(menu.y >= at.1 && (menu.x - at.0).abs() <= 4, "under the caret at {at:?}: {menu:?}");
        // Up from the first is the last.
        r.key(NamedKey::ArrowUp, NONE);
        assert_eq!(r.menu_lit().as_deref(), Some("This tab ▸"));
        r.key(if mods.is_empty() { NamedKey::ArrowRight } else { NamedKey::Enter }, NONE);
        assert_eq!(r.menu_lit().as_deref(), Some("Rename…"));
        r.key(NamedKey::Escape, NONE);
        assert!(r.menu_entries().is_empty());
    }
    // A result to have the keys.
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.select(&mut r, "one", &[1]);
    run.done(&mut r);
    r.focus(Focus::Results);
    r.key(NamedKey::F10, M::SHIFT);
    assert_eq!(r.menu_lit().as_deref(), Some("Rename…"), "the tab's");
}

/// With the caret scrolled out of sight the menu still opens inside the editor.
#[test]
fn with_the_caret_out_of_sight() {
    let Some(mut r) = editor(&"SELECT 1;\n".repeat(300)) else { return };
    r.active_editor_mut().field_mut().set_cursor(Pos::new(0, 0));
    r.draw();
    let e = r.layout().editor;
    r.send(Input::PointerMove { x: f64::from(e.x + e.w / 2), y: f64::from(e.y + 40) });
    for _ in 0..40 {
        r.send(Input::WheelLines { x: 0.0, y: -5.0, mods: NONE });
    }
    r.key(NamedKey::F10, M::SHIFT);
    let menu = r.menu_rect().expect("it opened");
    assert!(menu.x >= e.x && menu.y >= e.y - menu.h && menu.h > 0, "{menu:?} by {e:?}");
}
