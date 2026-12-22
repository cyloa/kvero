//! The questions asked before something is done: which button has the focus first, what the
//! run key and a click outside do, and the safety question before a write on production.

use super::*;

/// A confirmation starts on Cancel, so a stray Enter does nothing: Delete, Drop, Run them
/// again and Replace (saving and exporting). Tab goes to the button that goes ahead. Two start
/// on what loses nothing: "Load the rest" on what was asked for (`results.rs`), and the question
/// about changes not saved on "Save and close". The run key, pressed out of habit, answers
/// nothing; a click outside cancels.
#[test]
fn confirmations_start_on_cancel() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    let d = r.dir.path().to_path_buf();
    // Enter cancels: the question goes, and the form it was asked from (saving, exporting)
    // stays under it, closed with Esc.
    let starts_on_cancel = |r: &mut Rig, what: &str| {
        assert_eq!(r.confirm_dialog().focused_button(), Some("Cancel"), "{what}");
        r.key(NamedKey::Enter, NONE);
        assert!(r.top::<Confirm>().is_none(), "Enter cancels {what}");
        if !r.no_modal() {
            r.key(NamedKey::Escape, NONE);
        }
        assert!(r.no_modal(), "{what}");
    };
    r.sidebar_select(kvero::sidebar::Row::Conn { id: "a".into(), grouped: false });
    r.key(NamedKey::Delete, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::DeleteConnection(_))));
    starts_on_cancel(&mut r, "Delete");
    assert!(r.conns().get("a").is_some(), "the connection stays");

    let pin = |name: &str, sql: &str| kvero_engine::PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: sql.into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    r.event(Event::Pins(vec![pin("gone", "SELECT 1"), pin("queue", "DELETE FROM queue RETURNING *")]));
    r.sidebar_select(kvero::sidebar::Row::Pin("gone".into()));
    r.key(NamedKey::Delete, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::DropPin(_))));
    starts_on_cancel(&mut r, "Drop");
    assert!(commands(&rec, "DropPin").is_empty());
    r.sidebar_select(kvero::sidebar::Row::Pin("queue".into()));
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::RefreshPins { .. })));
    starts_on_cancel(&mut r, "Run them again");
    assert!(commands(&rec, "RefreshPins").is_empty());

    // Saving over a file that is there, and exporting over one.
    std::fs::write(d.join("taken.sql"), "SELECT 'old';").unwrap();
    std::fs::write(d.join("taken.csv"), "old\n").unwrap();
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.chord("S", M::CONTROL | M::SHIFT);
    set_path(&mut r, &format!("{}/taken.sql", d.display()));
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })));
    starts_on_cancel(&mut r, "Replace on saving");
    assert_eq!(std::fs::read_to_string(d.join("taken.sql")).unwrap(), "SELECT 'old';");
    let tab = r.tab_id();
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.start(tab).one_row(&mut r, false);
    r.chord("e", M::CONTROL);
    r.modal_mut::<ExportForm>().set_path_text("taken.csv");
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::ExportOverwrite(_))));
    starts_on_cancel(&mut r, "Replace on exporting");
    assert!(!r.export_running());

    // Sorting the paused result asks to load the rest first; Esc and the run key load nothing.
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::LoadRest { .. })));
    assert_eq!(r.confirm_dialog().focused_button(), Some("Load the rest"));
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::LoadRest { .. })), "the run key answers nothing");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert!(!r.tab().loading_rest());

    // Closing a tab with changes not saved to its file: Shift+Tab goes to Close without saving.
    // The run key answers nothing, and a click outside cancels.
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("DELETE FROM t");
    r.chord("s", M::CONTROL);
    set_path(&mut r, &format!("{}/t.sql", d.display()));
    r.key(NamedKey::Enter, NONE);
    r.type_text("-- changed\n");
    let text = r.tabs()[0].editor().text();
    assert!(r.tabs()[0].modified(), "{text:?}");
    r.chord("w", M::CONTROL);
    assert!(asks_to_close(&r));
    assert_eq!(r.confirm_dialog().title, "Close t.sql without saving?");
    assert_eq!(r.confirm_dialog().focused_button(), Some("Save and close"));
    r.key(NamedKey::Tab, M::SHIFT);
    assert_eq!(r.confirm_dialog().focused_button(), Some("Close without saving"));
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(asks_to_close(&r), "the run key answers nothing");
    r.click(4, 4, MouseButton::Left);
    assert!(r.no_modal(), "a click outside cancels");
    assert_eq!(r.tabs()[0].editor().text(), text, "the tab stays");
    r.chord("w", M::CONTROL);
    r.confirm_with("Close without saving");
    assert_eq!(r.tabs()[0].editor().text(), "", "closed: a fresh tab in its place");
}

/// B26: on production a write asks first, Cancel focused. The run button waits until the
/// question has been up a moment, on every press: Enter or Space on it, a click, and the run
/// key. It is drawn as waiting until then, and the window wakes to draw it ready. When the
/// window comes back to the front it waits again, as the request card's buttons do. A click
/// outside cancels.
#[test]
fn the_production_question_waits_on_every_press() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("p", "ERP", "p.sqlite", "env = \"prod\"")).scripted() else { return };
    let rec = r.rec.clone();
    let ask = |r: &mut Rig| {
        r.focus(Focus::Editor);
        r.editor_mut(0).set_text("DELETE FROM orders");
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        assert!(matches!(r.top::<Confirm>(), Some(Confirm::Run { .. })), "a write on production asks first");
    };
    let not_run = |r: &Rig, what: &str| {
        assert!(r.top::<Confirm>().is_some(), "{what}: still asked");
        assert!(commands(&r.rec, "Run").is_empty(), "{what}: nothing ran");
    };
    ask(&mut r);
    assert_eq!(r.safety_card().focused_button(), Some("Cancel"));
    let run = r.safety_card().button_rect(1).expect("drawn");
    let pixels = |r: &Rig| {
        let at = |(x, y): (i32, i32)| r.buf[(y as u32 * r.w + x as u32) as usize];
        (run.y..run.bottom()).flat_map(|y| (run.x..run.right()).map(move |x| (x, y))).map(at).collect::<Vec<_>>()
    };
    let waiting = pixels(&r);
    r.key(NamedKey::Enter, M::CONTROL);
    not_run(&r, "the run key");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.safety_card().focused_button(), Some("Run on ERP"));
    let waiting_focused = pixels(&r);
    r.key(NamedKey::Enter, NONE);
    not_run(&r, "Enter on the run button");
    r.key(NamedKey::Space, NONE);
    not_run(&r, "Space on it");
    r.click(run.x + 4, run.y + 4, MouseButton::Left);
    not_run(&r, "a click on it");
    assert!(r.wake_deadline().is_some_and(|d| d <= r.now() + Duration::from_secs(1)), "the window wakes when it is armed");
    r.pass(Duration::from_secs(2));
    assert!(r.wake(r.now()), "and draws it then");
    r.draw();
    assert_ne!(pixels(&r), waiting_focused, "drawn as waiting until armed");
    // The window went away and came back: the question waits again.
    r.window_focus_at(false, r.now());
    r.window_focus_at(true, r.now());
    r.key(NamedKey::Enter, NONE);
    not_run(&r, "Enter after the window came back");
    assert_eq!(pixels(&r), waiting_focused, "drawn as waiting again");
    r.pass(Duration::from_secs(2));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(commands(&rec, "Run").len(), 1, "Enter on the run button, a moment later");

    ask(&mut r);
    assert_eq!(pixels(&r), waiting, "a new question waits again");
    r.pass(Duration::from_secs(2));
    r.click(run.x + 4, run.y + 4, MouseButton::Left);
    assert!(r.no_modal());
    assert_eq!(commands(&rec, "Run").len(), 2, "a click, a moment later");

    ask(&mut r);
    r.pass(Duration::from_secs(2));
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(r.no_modal());
    assert_eq!(commands(&rec, "Run").len(), 3, "the run key, a moment later");

    ask(&mut r);
    r.click(4, 4, MouseButton::Left);
    assert!(r.no_modal(), "a click outside cancels");
    assert_eq!(commands(&rec, "Run").len(), 3);
}
