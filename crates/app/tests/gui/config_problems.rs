//! Problems in the files a person edits by hand, `connections.toml`, `settings.toml` and
//! `colors.toml`: the notice names the file and the first of them, and the messages have each.

use super::*;
use kvero::gui::{settings_from, theme_from};

const TWO: &str = "colour = 1\n\n[[connection]]\nid = \"a\"\nname = \"Shop\"\nengine = \"sqlite\"\ndatabase = \"$DIR/shop.db\"\nprot = 5432\n";
const GOOD: &str = "[[connection]]\nid = \"a\"\nname = \"Shop\"\nengine = \"sqlite\"\ndatabase = \"$DIR/shop.db\"\n";

fn messages(r: &Rig) -> Vec<String> {
    r.messages(r.tab_id())
}

/// A file with the text `text`, in a folder of its own that goes with the test.
fn file(name: &str, text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

/// Each file's problems are lines of the messages from the start, the notice has the first and
/// says how many more there are, and they stay when the notice has gone.
#[test]
fn problems_are_shown_at_the_start() {
    let (_s, settings) = file("settings.toml", "[results]\nrow_page = \"many\"\n\n[editor]\nfoo = 1\n");
    let (_c, colors) = file("colors.toml", "accent = \"blue\"\nbackground = \"#1e1e2e\" # as the terminal\n");
    let (settings, a) = settings_from(&settings);
    let (theme, b) = theme_from(&[colors]);
    let Some(mut r) = Rig::builder().connections(TWO).settings(settings).theme(theme, 1.0).problems(vec![a, b]).scripted() else { return };
    let m = messages(&r);
    assert_eq!(m.iter().filter(|l| l.starts_with("connections.toml: ")).count(), 2, "{m:?}");
    assert_eq!(m.iter().filter(|l| l.starts_with("settings.toml: ")).count(), 2, "{m:?}");
    assert_eq!(m.last().unwrap(), "colors.toml: line 1, \"accent\": must be a color as \"#89b4fa\"", "{m:?}");
    assert_eq!(m.len(), 5, "{m:?}");
    assert_eq!(r.notice(), Some(format!("{} (4 more in Messages)", m[0]).as_str()));
    assert!(r.tab().view() == View::Messages && r.layout().results.h > 100, "the messages show at once: {:?}", r.layout().results);
    r.pass(Duration::from_secs(10));
    let now = r.now();
    r.wake(now);
    r.draw();
    assert_eq!((r.notice(), messages(&r).len()), (None, 5));
}

/// A query run right after the start does not take the problems away unread: they stay under
/// its messages, and go with the next one.
#[test]
fn problems_stay_through_the_first_run() {
    let Some(mut r) = Rig::builder().connections(TWO).scripted() else { return };
    let told = messages(&r);
    assert_eq!(told.len(), 2, "{told:?}");
    let tab = r.tab_id();
    let run = |r: &mut Rig, sql: &str| {
        r.set_sql(sql);
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        r.start(tab).failed(r, DbError::new(Stage::Query, format!("no such table: {sql}")));
        messages(r)
    };
    let m = run(&mut r, "one");
    assert!(m[0].contains("no such table: one"), "{m:?}");
    assert_eq!(m[1..], told[..]);
    let m = run(&mut r, "two");
    assert!(m.len() == 1 && m[0].contains("no such table: two"), "{m:?}");
}

/// A file with nothing wrong in it says nothing.
#[test]
fn good_files_say_nothing() {
    let (_s, settings) = file("settings.toml", "[results]\nrow_page = 500\n");
    let (_c, colors) = file("colors.toml", "# mine\n[colors]\naccent = '#89b4fa'\ncursor = \"none\"\n");
    let (_, a) = settings_from(&settings);
    let (_, b) = theme_from(&[colors]);
    let (_, missing) = settings_from(std::path::Path::new("/nonexistent/settings.toml"));
    let Some(r) = Rig::builder().connections(GOOD).problems(vec![a, b, missing]).scripted() else { return };
    assert_eq!((r.notice(), messages(&r)), (None, Vec::new()));
}

/// A file that cannot be read at all is said with the place it goes wrong at, but its line is
/// not quoted: it could hold a password.
#[test]
fn a_file_that_cannot_be_read_does_not_show_its_text() {
    let secret = "hunter2";
    let broken = format!("[results]\npassword = {secret}\"\n");
    let (_s, path) = file("settings.toml", &broken);
    let (_, a) = settings_from(&path);
    let folder = tempfile::tempdir().unwrap();
    // A folder in the file's place.
    let (_, b) = theme_from(&[folder.path().to_path_buf()]);
    let Some(r) = Rig::builder().connections(&broken).problems(vec![a, b]).scripted() else { return };
    let m = messages(&r);
    assert!(m[0].starts_with("connections.toml cannot be read: line 2, column "), "{m:?}");
    assert!(m[1].starts_with("settings.toml cannot be read: line 2, column ") && m[1].ends_with("; the default settings are used"), "{m:?}");
    assert!(m[2].starts_with("colors.toml cannot be read: "), "{m:?}");
    let all = format!("{m:?}{:?}{:?}", r.notice(), r.status());
    assert!(!all.contains(secret), "a value of the file is shown");
}

/// `connections.toml` read again says what is wrong in it now: new problems in the notice and
/// the messages, beside what the notice said of the reading; the same ones are not said twice,
/// but for a file that still cannot be read.
#[test]
fn a_file_read_again_says_its_new_problems() {
    let Some(mut r) = Rig::builder().connections(GOOD).scripted() else { return };
    r.rewrite_config(TWO);
    let m = messages(&r);
    assert_eq!(m.len(), 3, "{m:?}");
    assert!(m[0].starts_with("connections.toml was read again"), "{m:?}");
    assert_eq!(r.notice(), Some(format!("{} (1 more in Messages)", m[1]).as_str()));

    r.rewrite_config(&TWO.replace("prot = 5432", "prot = 5433"));
    assert_eq!(messages(&r).len(), 3, "nothing new to say");
    assert_eq!(r.notice(), Some("connections.toml was read again"));

    for n in [1, 2] {
        r.rewrite_config(&format!("{}[[connection", "#\n".repeat(n)));
        assert!(r.notice().unwrap().starts_with(&format!("connections.toml cannot be read: line {}, ", n + 1)), "{:?}", r.notice());
    }
    r.rewrite_config(GOOD);
    assert_eq!(r.notice(), Some("connections.toml was read again"));
}
