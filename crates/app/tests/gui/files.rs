//! Files opened, edited and saved, and the session that brings the tabs back.

use super::*;

/// The tabs, their text, connection, caret and file, and the divider sizes come back in the
/// next run of the state without connecting; an edit schedules a save a few seconds later.
#[test]
fn session_restore() {
    let conns = format!("{}{}", sqlite_conn("a", "Orders DB", "a.sqlite", ""), sqlite_conn("b", "CRM", "b.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    let file = r.dir.path().join("saved.sql");
    std::fs::write(&file, "SELECT 'from the file'").unwrap();
    r.type_text("SELECT 1;");
    let due = r.session_due().expect("an edit schedules a save");
    assert!(due > Instant::now() + Duration::from_secs(1));
    let session_file = r.dir.path().join("state").join("session");
    assert!(!session_file.exists());
    r.wake(due);
    assert!(session_file.exists(), "saved when the delay is over");
    if let Some(m) = kvero_platform::paths::mode(&session_file) {
        assert_eq!(m, 0o600);
    }

    r.chord("p", M::CONTROL);
    r.type_text("crm");
    r.key(NamedKey::Enter, M::CONTROL);
    r.chord("o", M::CONTROL);
    r.type_text("saved.sql");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT 'from the file'");
    let end = r.tab().editor().field().end();
    r.editor_mut(1).field_mut().set_cursor(end);
    r.type_text(" -- edited");
    r.editor_mut(1).field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(0, 7));
    // The divider dragged: 60 pixels further right.
    let line = r.layout().sidebar.right();
    let y = r.layout().sidebar.y + 200;
    r.send(Input::PointerMove { x: line as f64, y: y as f64 });
    r.send(Input::Press { x: line as f64, y: y as f64, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: (line + 60) as f64, y: y as f64 });
    r.send(Input::Release { x: (line + 60) as f64, y: y as f64, button: MouseButton::Left });
    let sidebar_w = r.session().sidebar.unwrap();
    assert!((sidebar_w - 316.0).abs() < 2.0, "{sidebar_w}");
    // The connections folded with a click on their header, the schema pane with one on its own.
    let head = r.sidebar().row_rect(&kvero::sidebar::Row::Section(kvero::sidebar::Section::Connections)).unwrap();
    r.click(head.x + head.w / 2, head.y + head.h / 2, MouseButton::Left);
    let head = r.sidebar().schema_header();
    r.click(head.x + head.w / 2, head.y + head.h / 2, MouseButton::Left);
    assert_eq!(r.session().folded, ["connections", "schema"]);
    assert!(!r.sidebar().rows.iter().any(|x| matches!(x, kvero::sidebar::Row::Conn { .. })));
    r.chord("1", M::CONTROL);
    r.save_session();

    // The next run, on a recorder: the tabs come back and nothing connects.
    let app = r.next_run();
    let rec = app.rec.clone();
    assert_eq!(app.tabs().len(), 2);
    assert_eq!(app.tabs().active_index(), 0);
    assert_eq!((app.tabs()[0].connection().id.as_str(), app.tabs()[0].editor().text().as_str()), ("a", "SELECT 1;"));
    assert_eq!(app.tabs()[1].connection().id, "b");
    assert_eq!(app.tabs()[1].editor().text(), "SELECT 'from the file' -- edited");
    assert_eq!(app.tabs()[1].editor().field().cursor(), kvero_ui::widgets::textfield::Pos::new(0, 7));
    assert_eq!(app.tabs()[1].file(), Some(file.as_path()));
    assert!(app.tabs()[1].modified(), "the unsaved edit is still unsaved");
    assert!(!app.tabs()[0].modified());
    assert!((app.session().sidebar.unwrap() - sidebar_w).abs() < 0.01);
    assert_eq!(app.session().folded, ["connections", "schema"]);
    assert!(!app.sidebar().rows.iter().any(|x| matches!(x, kvero::sidebar::Row::Conn { .. })), "still folded");
    let cmds: Vec<String> = rec.0.lock().unwrap().iter().map(|c| format!("{c:?}")).collect();
    assert!(cmds.iter().all(|c| c.starts_with("SetConfig") || (c.starts_with("Open") && c.contains("connect: false"))), "{cmds:?}");
    assert_eq!(cmds.iter().filter(|c| c.starts_with("Open")).count(), 2);
}

/// Ctrl+O with Tab completion opens a file into the tab, which shows a modified mark once
/// edited; closing it asks; Ctrl+S saves; Ctrl+Shift+S saves elsewhere and asks before
/// replacing a file.
#[test]
fn files_and_the_modified_mark() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    let d = r.dir.path().to_path_buf();
    std::fs::write(d.join("report_2026.sql"), "SELECT 2026;\n").unwrap();
    std::fs::write(d.join("report_2025.sql"), "SELECT 2025;\n").unwrap();
    r.chord("o", M::CONTROL);
    let p = r.modal::<PathPrompt>();
    assert_eq!(p.text(), format!("{}/", kvero::files::display(&d)));
    r.type_text("rep");
    r.key(NamedKey::Tab, NONE);
    let p = r.modal::<PathPrompt>();
    assert_eq!(p.text(), format!("{}/report_202", kvero::files::display(&d)));
    assert!(p.notes()[0].text.contains("report_2025.sql") && p.notes()[0].text.contains("report_2026.sql"));
    r.type_text("6");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.tabs().len(), 1, "the empty tab takes the file");
    assert_eq!(r.tab().editor().text(), "SELECT 2026;\n");
    assert_eq!(r.tab().title(), "report_2026.sql · Orders DB");
    assert!(!r.tab().modified());
    assert_eq!(r.tab().editor().field().cursor(), kvero_ui::widgets::textfield::Pos::new(0, 0), "a file opens at its start");

    r.type_text("x");
    assert!(r.tab().modified());
    r.chord("w", M::CONTROL);
    assert!(r.top::<Confirm>().is_some(), "closing a modified tab asks");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.tabs().len(), 1);
    r.chord("s", M::CONTROL);
    assert!(r.no_modal(), "a tab with a file saves without asking");
    assert!(!r.tab().modified());
    assert_eq!(std::fs::read_to_string(d.join("report_2026.sql")).unwrap(), "xSELECT 2026;\n");

    // Save as: a new name gets .sql; an existing file is replaced only when confirmed.
    r.chord("S", M::CONTROL | M::SHIFT);
    assert!(r.top::<PathPrompt>().is_some());
    set_path(&mut r, &format!("{}/copy", d.display()));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(std::fs::read_to_string(d.join("copy.sql")).unwrap(), "xSELECT 2026;\n");
    assert!(r.tab().title().starts_with("copy.sql"));
    r.chord("S", M::CONTROL | M::SHIFT);
    set_path(&mut r, &format!("{}/report_2025.sql", d.display()));
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<Confirm>().is_some());
    r.confirm_with("Replace");
    assert!(r.no_modal());
    assert_eq!(std::fs::read_to_string(d.join("report_2025.sql")).unwrap(), "xSELECT 2026;\n");
    r.chord("w", M::CONTROL);
    assert!(r.no_modal(), "saved: closes without asking");
}

/// M15: a file changed on disk since the session was saved is read again (no unsaved changes)
/// or Ctrl+S asks before replacing it (unsaved changes); a byte order mark is not read in.
#[test]
fn files_changed_on_disk_are_not_overwritten() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let d = r.dir.path().to_path_buf();
    std::fs::write(d.join("clean.sql"), "\u{feff}SELECT 'clean';").unwrap();
    std::fs::write(d.join("edited.sql"), "SELECT 'edited';").unwrap();
    for (name, edit) in [("clean.sql", false), ("edited.sql", true)] {
        r.chord("o", M::CONTROL);
        if let Some(p) = r.top_mut::<PathPrompt>() {
            p.set_text(&format!("{}/{name}", d.display()));
        }
        r.key(NamedKey::Enter, NONE);
        if edit {
            r.type_text("-- mine\n");
        }
    }
    assert_eq!(r.tabs()[0].editor().text(), "SELECT 'clean';", "no byte order mark");
    r.save_session();
    // Changed meanwhile, as by `git pull`.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(d.join("clean.sql"), "SELECT 'pulled';").unwrap();
    std::fs::write(d.join("edited.sql"), "SELECT 'pulled too';").unwrap();

    let mut app = r.next_run();
    assert_eq!(app.tabs()[0].editor().text(), "SELECT 'pulled';", "read again");
    assert!(!app.tabs()[0].modified());
    assert_eq!(app.tabs()[1].editor().text(), "-- mine\nSELECT 'edited';", "the unsaved text stays");
    assert!(app.notice().unwrap().contains("edited.sql"), "{:?}", app.notice());
    app.chord("2", M::CONTROL);
    app.send(Input::chord("s", M::CONTROL));
    assert!(matches!(app.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "Ctrl+S asks");
    app.send(Input::named(NamedKey::Escape, NONE));
    assert_eq!(std::fs::read_to_string(d.join("edited.sql")).unwrap(), "SELECT 'pulled too';");
    app.send(Input::chord("s", M::CONTROL));
    app.confirm_with("Replace");
    assert_eq!(std::fs::read_to_string(d.join("edited.sql")).unwrap(), "-- mine\nSELECT 'edited';");
    // Saved now: the next Ctrl+S does not ask.
    app.send(Input::chord("s", M::CONTROL));
    assert!(app.no_modal());
}

/// Writes `text` over the file at `path` and sets its modification time back to the one it had,
/// as an edit of the same size within the file system's timestamp resolution leaves it (or a
/// tool that keeps the time, `touch -r`, a restore): the file's stamp is the old one.
fn edit_keeping_the_stamp(path: &std::path::Path, text: &str) {
    let before = kvero::files::stamp(path).unwrap();
    assert_eq!(before.1, text.len() as u64, "an edit of the same size");
    std::fs::write(path, text).unwrap();
    std::fs::File::options().write(true).open(path).unwrap().set_modified(before.0).unwrap();
    assert_eq!(kvero::files::stamp(path), Some(before), "the stamp says nothing changed");
}

/// B42: a tab's file changed on disk without a change to its stamp (modification time and
/// size) is still told changed, by its bytes. Ctrl+S asks before replacing it; in the next run
/// a file the tab had not changed is read again, and one with unsaved changes is said to have
/// changed and asked about before Ctrl+S replaces it. Before, the save replaced the edit and
/// the next run kept the old text.
#[test]
fn an_edit_that_keeps_the_stamp_is_noticed() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let d = r.dir.path().to_path_buf();
    std::fs::write(d.join("clean.sql"), "SELECT 'a';").unwrap();
    std::fs::write(d.join("edited.sql"), "SELECT 'b';").unwrap();
    for (name, edit) in [("clean.sql", false), ("edited.sql", true)] {
        r.chord("o", M::CONTROL);
        if let Some(p) = r.top_mut::<PathPrompt>() {
            p.set_text(&format!("{}/{name}", d.display()));
        }
        r.key(NamedKey::Enter, NONE);
        if edit {
            r.type_text("-- mine\n");
        }
    }
    edit_keeping_the_stamp(&d.join("edited.sql"), "SELECT 'B';");
    r.chord("s", M::CONTROL);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "Ctrl+S asks");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(std::fs::read_to_string(d.join("edited.sql")).unwrap(), "SELECT 'B';", "nothing replaced");
    r.save_session();
    edit_keeping_the_stamp(&d.join("clean.sql"), "SELECT 'c';");

    let mut app = r.next_run();
    assert_eq!(app.tabs()[0].editor().text(), "SELECT 'c';", "read again");
    assert!(!app.tabs()[0].modified());
    assert_eq!(app.tabs()[1].editor().text(), "-- mine\nSELECT 'b';", "the unsaved text stays");
    assert!(app.notice().is_some_and(|n| n.contains("edited.sql")), "{:?}", app.notice());
    app.chord("2", M::CONTROL);
    app.chord("s", M::CONTROL);
    assert!(matches!(app.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "Ctrl+S asks");
    app.key(NamedKey::Escape, NONE);
    assert_eq!(std::fs::read_to_string(d.join("edited.sql")).unwrap(), "SELECT 'B';");
}

/// B57: a file with a byte order mark and CRLF line breaks, edited by one character and saved,
/// keeps both: only that character changes on disk.
#[test]
fn saving_keeps_the_files_mark_and_line_breaks() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let d = r.dir.path().to_path_buf();
    let path = d.join("ssms.sql");
    std::fs::write(&path, b"\xef\xbb\xbfSELECT 1\r\nFROM t;\r\n").unwrap();
    r.chord("o", M::CONTROL);
    if let Some(p) = r.top_mut::<PathPrompt>() {
        p.set_text(&path.display().to_string());
    }
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT 1\nFROM t;\n");
    r.focus(Focus::Editor);
    r.key(NamedKey::End, M::CONTROL);
    r.type_text("x");
    r.chord("s", M::CONTROL);
    assert!(r.notice().unwrap().starts_with("Saved"), "{:?}", r.notice());
    assert_eq!(std::fs::read(&path).unwrap(), b"\xef\xbb\xbfSELECT 1\r\nFROM t;\r\nx");
}

/// A tab on Azure Monitor Logs holds KQL: saved under a name without an extension it gets
/// `.kql`, and the prompt says so. `.kql` files and Kusto's own `.csl` open as `.sql` files do,
/// on the tab's connection; a SQL tab still saves as `.sql`.
#[test]
fn a_kql_tab_saves_as_kql() {
    let logs = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";
    let conns = format!("{logs}{}", sqlite("a", "Orders DB"));
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    let d = r.dir.path().to_path_buf();
    std::fs::write(d.join("failures.kql"), "AppRequests\n| where Success == false\n").unwrap();
    std::fs::write(d.join("traces.csl"), "AppTraces\n| take 5\n").unwrap();
    for (file, text) in [("failures.kql", "AppRequests\n| where Success == false\n"), ("traces.csl", "AppTraces\n| take 5\n")] {
        r.chord("o", M::CONTROL);
        set_path(&mut r, &d.join(file).display().to_string());
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal(), "{:?}", r.notice());
        assert_eq!((r.tab().editor().text(), r.tab().title()), (text.to_string(), format!("{file} · Shop telemetry")));
    }

    r.chord("S", M::CONTROL | M::SHIFT);
    let p = r.modal::<PathPrompt>();
    assert!(p.message().contains(".kql is added"), "{}", p.message());
    set_path(&mut r, &d.join("copy").display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(std::fs::read_to_string(d.join("copy.kql")).unwrap(), "AppTraces\n| take 5\n");
    assert!(r.tab().title().starts_with("copy.kql"));

    r.chord("t", M::CONTROL);
    r.switch_to("Orders DB");
    r.set_sql("SELECT 1");
    r.chord("s", M::CONTROL);
    assert!(r.modal::<PathPrompt>().message().contains(".sql is added"));
    set_path(&mut r, &d.join("one").display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(std::fs::read_to_string(d.join("one.sql")).unwrap(), "SELECT 1");
}
