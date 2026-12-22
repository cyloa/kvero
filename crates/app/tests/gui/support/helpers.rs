//! What the feature modules share besides the rig: profiles for `connections.toml`, what the
//! sidebar and the editor show, the grid's headers, and the waits for an export and a run.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kvero::files::PathPrompt;
use kvero::keymap::Focus;
use kvero::schema::ConnSchema;
use kvero::state::Confirm;
use kvero_ui::window::{ModifiersState as M, MouseButton, NamedKey};

use super::{NONE, Reply, Rig, T};

/// An empty file is an empty SQLite database.
pub fn sqlite_file(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, b"").unwrap();
    p
}

/// A SQLite profile for `connections.toml`, on the file `file` in the rig's folder, with the
/// `extra` lines.
pub fn sqlite_conn(id: &str, name: &str, file: &str, extra: &str) -> String {
    format!("[[connection]]\nid = \"{id}\"\nname = \"{name}\"\nengine = \"sqlite\"\ndatabase = \"$DIR/{file}\"\n{extra}\n")
}

/// A SQLite profile on `$DIR/<id>.sqlite`.
pub fn sqlite(id: &str, name: &str) -> String {
    format!("[[connection]]\nid = \"{id}\"\nname = \"{name}\"\nengine = \"sqlite\"\ndatabase = \"$DIR/{id}.sqlite\"\n\n")
}

/// The schema of connection `conn`, as the sidebar holds it.
pub fn schema<'a>(r: &'a Rig, conn: &str) -> &'a ConnSchema {
    r.schema_of(conn).expect("the connection's schema")
}

/// The labels `conn`'s tree shows, indented two spaces a level.
pub fn shown(r: &Rig, conn: &str) -> Vec<String> {
    schema(r, conn).tree.shown().into_iter().map(|(d, l)| format!("{}{l}", "  ".repeat(d))).collect()
}

/// The keys into the sidebar's tree.
pub fn to_tree(r: &mut Rig) {
    r.focus(Focus::Sidebar);
    if !r.sidebar().tree_focused {
        r.key(NamedKey::Tab, NONE);
    }
    assert!(r.sidebar().tree_focused);
}

/// The labels of the completion popup, none while it is closed.
pub fn completion_labels(r: &Rig) -> Vec<String> {
    r.tab().editor().completion().map(|(items, _)| items.iter().map(|i| i.label.clone()).collect()).unwrap_or_default()
}

/// Whether closing a tab waits for the question about its text.
pub fn asks_to_close(r: &Rig) -> bool {
    matches!(r.top::<Confirm>(), Some(Confirm::CloseTab { .. }))
}

/// Puts `path` into the path prompt's field.
pub fn set_path(r: &mut Rig, path: &str) {
    if let Some(p) = r.top_mut::<PathPrompt>() {
        p.set_text(path);
    }
}

/// Clicks the middle of column `col`'s header.
pub fn click_header(r: &mut Rig, col: usize) {
    let g = r.layout().grid;
    let t = r.tab();
    let res = t.current_result().unwrap();
    let rn = res.grid.body().x - g.x;
    let widths = res.grid.column_widths().to_vec();
    let x = g.x + rn + widths[..col].iter().sum::<i32>() + widths[col] / 2 - res.grid.scroll().0 as i32;
    r.click(x, g.y + 6, MouseButton::Left);
}

/// Waits for the export to end, looking at it as the window's wake-ups would.
pub fn wait_export(r: &mut Rig) {
    let deadline = Instant::now() + T;
    while r.export_running() {
        assert!(Instant::now() < deadline, "the export did not end: {:?}", r.status());
        r.pump_now();
        let now = r.now();
        r.wake(now);
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the export under way has written `rows` rows, looking at it as
/// [`wait_export`] does.
pub fn wait_exported(r: &mut Rig, rows: u64) {
    let deadline = Instant::now() + T;
    while r.export_job().is_none_or(|j| j.rows() < rows) {
        assert!(Instant::now() < deadline, "the export did not reach {rows} rows: {:?}", r.status());
        r.pump_now();
        let now = r.now();
        r.wake(now);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `sql` in the active tab on the real engine to its end, answering its questions with
/// `replies`; fails on an error.
pub fn run_through(r: &mut Rig, replies: &[Reply<'_>], sql: &str) {
    let before = r.tab().run_id();
    r.set_sql(sql);
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_answering(replies, sql, Duration::from_secs(180), move |r| {
        let t = r.tab();
        t.run_id() != before && !t.busy() && t.summary().is_some()
    });
    let t = r.tab();
    assert!(t.summary().unwrap().error.is_none(), "{sql}: {:?}", t.messages().lines);
}
