//! The files opened or saved last, listed under the field of Open while nothing is typed.

use std::path::Path;

use super::*;

/// What the prompt on top lists: each file's name and folder.
fn listed(r: &Rig) -> Vec<(String, String)> {
    r.modal::<PathPrompt>().dialog().picks().iter().map(|p| (p.text.clone(), p.detail.clone())).collect()
}

fn names(r: &Rig) -> Vec<String> {
    listed(r).into_iter().map(|(name, _)| name).collect()
}

/// Opens `path` through the prompt, typed.
fn open(r: &mut Rig, path: &Path) {
    r.chord("o", M::CONTROL);
    set_path(r, &path.display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
}

/// Writes `names` into `dir`, each with its name as text.
fn write(dir: &Path, names: &[&str]) {
    for n in names {
        std::fs::write(dir.join(n), format!("SELECT '{n}'")).unwrap();
    }
}

/// The files opened and saved come under the field, the latest first and each once, for as long
/// as nothing is typed; one that is gone is not shown. Down goes into them, Enter opens the
/// one it is on, and a click opens another. The other prompts list none.
#[test]
fn open_lists_the_files_used_last() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    write(&dir, &["a.sql", "b.sql", "c.sql", "gone.sql"]);
    r.chord("o", M::CONTROL);
    assert!(listed(&r).is_empty(), "none used yet");
    r.key(NamedKey::Escape, NONE);
    for n in ["a.sql", "b.sql", "gone.sql", "c.sql", "a.sql"] {
        open(&mut r, &dir.join(n));
    }
    r.chord("S", M::CONTROL | M::SHIFT);
    assert!(listed(&r).is_empty(), "saving lists none");
    set_path(&mut r, &dir.join("saved").display().to_string());
    r.key(NamedKey::Enter, NONE);
    std::fs::remove_file(dir.join("gone.sql")).unwrap();

    r.chord("o", M::CONTROL);
    assert_eq!(names(&r), ["saved.sql", "a.sql", "c.sql", "b.sql"]);
    assert_eq!(listed(&r)[0].1, kvero::files::display(&dir));
    r.type_text("b");
    assert!(listed(&r).is_empty(), "what is typed is looked for instead");
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(names(&r).len(), 4);
    r.chord("a", M::CONTROL);
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(names(&r).len(), 4, "an emptied field too");

    for _ in 0..3 {
        r.key(NamedKey::ArrowDown, NONE);
    }
    assert_eq!(r.modal::<PathPrompt>().dialog().lit_pick(), Some(2));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.tab().file(), Some(dir.join("c.sql").as_path()));

    r.chord("o", M::CONTROL);
    assert_eq!(names(&r)[0], "c.sql", "used last now");
    let at = r.modal::<PathPrompt>().dialog().pick_rect(3).unwrap();
    r.click(at.x + 20, at.y + at.h / 2, MouseButton::Left);
    assert_eq!(r.tab().file(), Some(dir.join("b.sql").as_path()));
}

/// Enter with nothing chosen is the field's, as it was: the files are only offered.
#[test]
fn enter_in_the_field_stays_the_fields() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    write(&dir, &["a.sql"]);
    open(&mut r, &dir.join("a.sql"));
    r.chord("o", M::CONTROL);
    r.key(NamedKey::Enter, NONE);
    let p = r.modal::<PathPrompt>();
    assert!(p.notes()[0].text.contains("That is a folder"), "{:?}", p.notes());
    // One that went since the prompt opened says so, and the prompt stays with its path.
    r.key(NamedKey::Escape, NONE);
    r.chord("w", M::CONTROL);
    r.chord("o", M::CONTROL);
    r.key(NamedKey::ArrowDown, NONE);
    std::fs::remove_file(dir.join("a.sql")).unwrap();
    r.key(NamedKey::Enter, NONE);
    let p = r.modal::<PathPrompt>();
    assert!(p.text().ends_with("a.sql") && p.notes()[0].text.contains("a.sql"), "{:?}", p.notes());
}

/// Eight show; the list comes back in the next run, also without a tab, from the session file,
/// which only the user can read.
#[test]
fn the_files_used_last_are_kept() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    let files: Vec<String> = (1..=11).map(|i| format!("q{i}.sql")).collect();
    write(&dir, &files.iter().map(String::as_str).collect::<Vec<_>>());
    for f in &files {
        open(&mut r, &dir.join(f));
    }
    assert!(r.session_due().is_some());
    r.save_session();
    let session = dir.join("state").join("session");
    if let Some(m) = kvero_platform::paths::mode(&session) {
        assert_eq!(m, 0o600);
    }
    // A file that is gone makes room for the next one.
    std::fs::remove_file(dir.join("q10.sql")).unwrap();
    let mut next = r.next_run();
    next.chord("o", M::CONTROL);
    assert_eq!(names(&next), ["q11.sql", "q9.sql", "q8.sql", "q7.sql", "q6.sql", "q5.sql", "q4.sql", "q3.sql"]);

    // A session with no tabs in it keeps them all the same.
    let kept = kvero::session::Session { recent_files: vec![dir.join("q1.sql")], ..Default::default() };
    kept.save(&session).unwrap();
    let mut next = r.next_run();
    next.chord("o", M::CONTROL);
    assert_eq!(names(&next), ["q1.sql"]);
}
