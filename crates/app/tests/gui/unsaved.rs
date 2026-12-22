//! Changes that are not in the tab's file: the dot the tab shows for them, also while it is the
//! active one, and the question on closing, which saves them first when told to. What cannot be
//! saved keeps its tab, with its text, and nothing is written over what another program saved.

use std::path::PathBuf;

use kvero_ui::canvas::Rect;

use super::*;

/// The file `name` in the rig's folder, holding `text`.
fn file(r: &Rig, name: &str, text: &str) -> PathBuf {
    let p = r.dir.path().join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn read(path: &PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// Opens `path` with Ctrl+O and types a line before its text.
fn open_and_change(r: &mut Rig, path: &std::path::Path) {
    r.chord("o", M::CONTROL);
    set_path(r, &path.display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    r.focus(Focus::Editor);
    r.type_text("-- changed\n");
    assert!(r.tab().modified());
}

/// A rig with the files `names` open, each changed and not saved, the last one showing.
fn changed(names: &[&str]) -> Option<(Rig, Vec<PathBuf>)> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    let paths: Vec<PathBuf> = names.iter().map(|n| file(&r, n, "SELECT 1;\n")).collect();
    for p in &paths {
        open_and_change(&mut r, p);
    }
    assert_eq!(r.tabs().len(), names.len());
    Some((r, paths))
}

const CHANGED: &str = "-- changed\nSELECT 1;\n";

fn files(r: &Rig) -> Vec<String> {
    r.tabs().iter().map(|t| t.file().map_or_else(String::new, |f| f.file_name().unwrap().to_string_lossy().into_owned())).collect()
}

/// The pixels of the last frame in `at`.
fn pixels(r: &Rig, at: Rect) -> Vec<u32> {
    (at.y..at.bottom()).flat_map(|y| (at.x..at.right()).map(move |x| (x, y))).map(|(x, y)| r.buf[(y as u32 * r.w + x as u32) as usize]).collect()
}

/// The active tab shows the unsaved dot in place of its × until the pointer is on it, and its ×
/// closes it then; once saved it shows the × again without the pointer.
#[test]
fn the_active_tab_shows_that_it_is_not_saved() {
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    let tab = r.strip_tab(0);
    let end = Rect::new(tab.right() - 26, tab.y + 3, 24, tab.h - 4);
    let dot = pixels(&r, end);
    r.send(Input::PointerMove { x: f64::from(tab.x + 10), y: f64::from(tab.y + 10) });
    let close = pixels(&r, end);
    assert_ne!(dot, close, "the × under the pointer");
    r.send(Input::PointerMove { x: f64::from(tab.x + 10), y: f64::from(tab.bottom() + 200) });
    assert_eq!(pixels(&r, end), dot, "the dot again");
    r.chord("s", M::CONTROL);
    assert_eq!(read(&paths[0]), CHANGED);
    assert_ne!(pixels(&r, end), dot, "saved: no dot");

    r.type_text("x");
    r.click(tab.right() - 14, tab.y + tab.h / 2, MouseButton::Left);
    assert!(asks_to_close(&r), "the × still closes, asking first");
}

/// The question on closing offers Cancel, "Close without saving" and "Save and close", its main
/// button, which writes the file and closes the tab. Ctrl+S in it does the same. It does not
/// speak of Ctrl+S, which saved nothing here before.
#[test]
fn save_and_close() {
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    r.chord("w", M::CONTROL);
    let d = r.confirm_dialog();
    assert_eq!(d.title, "Close t.sql without saving?");
    assert_eq!(d.body.plain(), "Its changes are not in the file. If it closes without saving, Ctrl+Shift+T brings the tab back with them.");
    let choices: Vec<_> = (0..).map_while(|i| d.form.button(i)).collect();
    assert_eq!(choices, [Choice::Cancel, Choice::Go, Choice::Save]);
    assert_eq!((d.form.primary_button(), d.focused_button()), (Some(2), Some("Save and close")));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(read(&paths[0]), CHANGED);
    assert_eq!(files(&r), [""], "closed: a fresh tab in its place");
    assert!(r.notice().unwrap().starts_with("Saved ") && r.notice().unwrap().ends_with("t.sql"), "{:?}", r.notice());

    // With Ctrl+S, from whichever button; held down from before the question it answers nothing.
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    r.chord("w", M::CONTROL);
    r.key(NamedKey::Tab, NONE);
    let Input::Key(mut held) = Input::chord("s", M::CONTROL) else { unreachable!() };
    held.repeat = true;
    r.send(Input::Key(held));
    assert!(asks_to_close(&r) && read(&paths[0]) == "SELECT 1;\n");
    r.chord("s", M::CONTROL);
    assert!(r.no_modal());
    assert_eq!((read(&paths[0]).as_str(), files(&r)), (CHANGED, vec![String::new()]));

    // Cancel and Close without saving leave the file alone.
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    r.chord("w", M::CONTROL);
    r.confirm_with("Cancel");
    assert!(r.no_modal() && r.tab().modified());
    r.chord("w", M::CONTROL);
    r.confirm_with("Close without saving");
    assert_eq!((read(&paths[0]).as_str(), files(&r)), ("SELECT 1;\n", vec![String::new()]));
}

/// Ctrl+S answers no other question: not Delete, and not the one on replacing a file.
#[test]
fn ctrl_s_answers_only_the_question_that_offers_it() {
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    std::fs::write(&paths[0], "theirs").unwrap();
    r.chord("s", M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })));
    r.chord("s", M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })));
    assert_eq!(read(&paths[0]), "theirs");
}

/// The file changed on disk since the tab read it: "Save and close" asks before it writes over
/// that. Cancel leaves the file and the tab as they are; Replace writes it and closes the tab.
#[test]
fn a_file_changed_on_disk_is_asked_about_first() {
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    std::fs::write(&paths[0], "SELECT 'theirs';\n").unwrap();
    let ask = |r: &mut Rig| {
        r.chord("w", M::CONTROL);
        r.confirm_with("Save and close");
        assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "{:?}", r.notice());
        assert_eq!(r.confirm_dialog().focused_button(), Some("Cancel"));
        assert!(r.confirm_dialog().body.plain().contains("changed on disk"));
    };
    ask(&mut r);
    r.confirm_with("Cancel");
    assert!(r.no_modal() && r.tab().modified());
    assert_eq!((r.tab().editor().text().as_str(), read(&paths[0]).as_str()), (CHANGED, "SELECT 'theirs';\n"));
    ask(&mut r);
    r.confirm_with("Replace");
    assert!(r.no_modal());
    assert_eq!((read(&paths[0]).as_str(), files(&r)), (CHANGED, vec![String::new()]));
}

/// What cannot be written keeps its tab open, with its text, and the tab shows with the reason
/// in the status bar: a file whose folder is gone, which is asked about first, and one the
/// system will not let be written.
#[test]
fn a_save_that_fails_keeps_the_tab() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    std::fs::create_dir(r.dir.path().join("sub")).unwrap();
    let gone = file(&r, "sub/t.sql", "SELECT 1;\n");
    open_and_change(&mut r, &gone);
    std::fs::remove_dir_all(gone.parent().unwrap()).unwrap();
    r.chord("t", M::CONTROL);
    // Closed from its × while another tab shows.
    let tab = r.strip_tab(0);
    r.click(tab.x + tab.w / 2, tab.y + tab.h / 2, MouseButton::Middle);
    r.confirm_with("Save and close");
    assert!(r.confirm_dialog().body.plain().contains("no longer there"), "{}", r.confirm_dialog().body.plain());
    r.confirm_with("Replace");
    assert!(r.no_modal());
    assert_eq!((files(&r)[0].as_str(), r.strip_active()), ("t.sql", 0), "open, and it shows");
    assert!(r.tab().modified() && r.tab().editor().text() == CHANGED);
    let why = r.notice().unwrap_or_default().to_string();
    assert!(why.contains("sub/t.sql: "), "{why}");

    // The temporary file a save goes through has a longer name than the file: with this one it
    // cannot be made, while the file itself is there.
    let name = format!("{}.sql", "x".repeat(240));
    let Some((mut r, paths)) = changed(&[&name]) else { return };
    r.chord("w", M::CONTROL);
    r.confirm_with("Save and close");
    assert!(r.no_modal());
    assert!(r.tab().modified() && r.tab().editor().text() == CHANGED);
    assert_eq!(read(&paths[0]), "SELECT 1;\n");
    assert!(r.notice().unwrap_or_default().contains(&name), "{:?}", r.notice());
}

/// A transaction that opened while the question was up is asked about once the file is saved:
/// closing the tab would roll it back.
#[test]
fn a_transaction_opened_meanwhile_is_asked_about() {
    let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
    r.key(NamedKey::Enter, M::CONTROL);
    let tab = r.tab_id();
    r.start(tab).one_row(&mut r, true);
    r.chord("w", M::CONTROL);
    assert!(asks_to_close(&r));
    r.tab_event(tab, TabEvent::Transaction(TxState::Open));
    r.confirm_with("Save and close");
    assert_eq!(read(&paths[0]), CHANGED);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Transaction(AfterTx::Close(t))) if *t == tab), "{:?}", r.notice());
    assert!(r.has_tab(tab));
}

/// "Roll back and close" is not asked again after the question on the file, nor after the one on a
/// file that changed on disk: the tab closes, and no COMMIT is one Enter away.
#[test]
fn a_transaction_given_up_is_not_asked_about_again() {
    for on_disk in [false, true] {
        let Some((mut r, paths)) = changed(&["t.sql"]) else { return };
        let tab = r.tab_id();
        r.tab_event(tab, TabEvent::Transaction(TxState::Open));
        if on_disk {
            // Longer, so that it differs whatever the clock says.
            std::fs::write(&paths[0], "SELECT 1, 2, 3;\n").unwrap();
        }
        r.chord("w", M::CONTROL);
        r.confirm_with("Roll back and close");
        assert!(asks_to_close(&r), "the file is asked about");
        r.confirm_with("Save and close");
        if on_disk {
            assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "{:?}", r.notice());
            r.confirm_with("Replace");
        }
        assert!(r.no_modal() && !r.has_tab(tab), "closed, {on_disk}: {:?}", r.notice());
        assert_eq!(read(&paths[0]), CHANGED);
        assert!(!r.sent_runs(tab).iter().any(|s| s == "COMMIT"), "{:?}", r.sent_runs(tab));
    }
}

fn close_others(r: &mut Rig) {
    let tab = r.strip_tab(r.tabs().len() - 1);
    r.click(tab.x + tab.w / 2, tab.y + tab.h / 2, MouseButton::Right);
    r.menu_pick("Close others");
}

/// Several tabs closed at once ask with the same three buttons: "Save and close" writes every
/// file. One that changed on disk since stays open, unwritten, and the status bar says so.
#[test]
fn several_are_saved_and_closed() {
    let names = ["a.sql", "b.sql", "c.sql"];
    let Some((mut r, paths)) = changed(&names) else { return };
    close_others(&mut r);
    assert_eq!(r.confirm_dialog().title, "Close 2 tabs?");
    assert_eq!(r.confirm_dialog().focused_button(), Some("Save and close"));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(files(&r), ["c.sql"]);
    assert_eq!(paths.iter().map(read).collect::<Vec<_>>(), [CHANGED, CHANGED, "SELECT 1;\n"]);
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings the 2 closed tabs back"));

    let Some((mut r, paths)) = changed(&names) else { return };
    std::fs::write(&paths[1], "theirs").unwrap();
    close_others(&mut r);
    r.chord("s", M::CONTROL);
    assert!(r.no_modal());
    assert_eq!(files(&r), ["b.sql", "c.sql"]);
    assert_eq!(paths.iter().map(read).collect::<Vec<_>>(), [CHANGED, "theirs", "SELECT 1;\n"]);
    assert_eq!(r.tabs()[0].editor().text(), CHANGED);
    let said = r.notice().unwrap_or_default().to_string();
    assert_eq!(said, "Kept b.sql (A) open, not saved: its file changed on disk since this tab read or saved it. Ctrl+Shift+T brings the closed tab back");

    // All of them at once: the one that stays shows.
    let Some((mut r, paths)) = changed(&names) else { return };
    std::fs::remove_file(&paths[0]).unwrap();
    let tab = r.strip_tab(2);
    r.click(tab.x + tab.w / 2, tab.y + tab.h / 2, MouseButton::Right);
    r.menu_pick("Close all");
    r.confirm_with("Save and close");
    assert_eq!((files(&r), r.tab().modified()), (vec!["a.sql".to_string()], true));
    assert!(r.notice().unwrap().starts_with("Kept a.sql (A) open, not saved: its file is no longer there."), "{:?}", r.notice());
}

/// Images of the active tab with its dot, and of the question for one tab and for several, for
/// a person to look at.
#[test]
#[ignore = "writes images to look at"]
fn unsaved_snapshots() {
    for (name, theme, scale, (w, h)) in
        [("dark", Theme::default(), 1.0, (1280, 800)), ("light", Theme::of(LATTE), 2.0, (1280, 800)), ("small", Theme::default(), 1.0, (480, 300))]
    {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).theme(theme, scale).window(w, h).scripted() else { return };
        for f in ["orders.sql", "customers.sql"] {
            let p = file(&r, f, "SELECT 1;\n");
            open_and_change(&mut r, &p);
        }
        r.snap(&format!("unsaved-tabs-{name}"));
        r.chord("w", M::CONTROL);
        r.snap(&format!("unsaved-question-{name}"));
        r.key(NamedKey::Escape, NONE);
        let tab = r.strip_tab(1);
        r.click(tab.x + 20, tab.y + tab.h / 2, MouseButton::Right);
        r.menu_pick("Close all");
        r.snap(&format!("unsaved-several-{name}"));
    }
}
