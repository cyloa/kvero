//! Session restore (PLAN section 10): the open tabs in their order with their text, connection,
//! the name the user gave them, whether they are pinned, caret and file, a Query Store's page
//! ([`SavedPage`]),
//! (with the file's modification time and size and the hash of its bytes as the tab last knew
//! them, so a file changed on disk meanwhile is noticed), the kind of chart picked for their
//! results and, on Azure Monitor Logs, their time range as chosen, the active tab, the sizes of the
//! sidebar and the editor, the sidebar's folded headers, the view the activity bar shows in it
//! and whether it is folded away, the choices of the last export
//! ([`ExportChoices`]), the files opened or saved last, and the closed tabs kept to be reopened ([`ClosedTab`]), kept in
//! `session` in the state directory. It is written on exit and a few seconds after an edit, and read on start; the
//! tabs come back without connecting until one is used.
//!
//! The file holds what the editors held, which can be customer data, so it is private to the
//! user (`kvero_platform::paths`). Its format is plain lines of `key value`; each tab's text is
//! stored with its length in bytes, so any text comes back as it was. A closed tab's lines start
//! with `closed-`, and its text is escaped onto its one line: a build from before closed tabs
//! were kept skips every one of them, where lines of text would read as keys of an open tab.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use kvero_core::driver::TimeRange;
use kvero_core::query_store::page::{Measure, Window};
use kvero_core::query_store::{Span, Unit};
use kvero_core::result::chart::{Choice, Combine, Kind};
use kvero_platform::paths::NewFile;

use crate::export::ExportChoices;
use crate::sidebar::View;
use crate::store_page::{Pane, measure_key, parse_measure};

/// The first line, naming the format.
const MAGIC: &str = "kvero session 1";

/// The session is saved this long after the last edit.
const SAVE_DELAY: Duration = Duration::from_secs(3);

/// The session file as the state keeps it: where it is, if a session is kept, and when it is
/// next to be saved. It stands apart from the state so that what the delay after an edit is,
/// and that nothing is due once it was saved, is said once, whichever front end edits
/// (PLAN-TUI section 3).
pub struct SessionFile {
    /// None when no session is kept.
    path: Option<PathBuf>,
    /// When the session is to be saved: a few seconds after the last edit.
    due: Option<Instant>,
}

impl SessionFile {
    /// The session kept at `path`; `None` keeps none.
    pub fn new(path: Option<PathBuf>) -> SessionFile {
        SessionFile { path, due: None }
    }

    /// The session as it was last saved; `None` when none is kept, there is none yet, or it
    /// cannot be read.
    pub fn load(&self) -> Option<Session> {
        Session::load(self.path.as_deref()?)
    }

    /// Something the session keeps changed at `now`: it is saved a few seconds later, unless
    /// another change comes first and puts it off again. Nothing is due when no session is
    /// kept.
    pub fn touched(&mut self, now: Instant) {
        if self.path.is_some() {
            self.due = Some(now + SAVE_DELAY);
        }
    }

    /// When the session is to be saved, if a change waits for it.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// The session is saved now (the delay is over, or the app quits): nothing is due after it.
    /// Where to write it, if a session is kept.
    pub fn saving(&mut self) -> Option<PathBuf> {
        self.due = None;
        self.path.clone()
    }
}

/// One tab as it is saved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedTab {
    pub connection: String,
    /// The name the user gave the tab, on one line.
    pub name: Option<String>,
    pub text: String,
    /// The caret as line and byte index in the line.
    pub caret: (usize, usize),
    pub file: Option<PathBuf>,
    /// The text differs from the file's.
    pub modified: bool,
    /// The file's modification time and size when the tab last read or wrote it, and below the
    /// hash of the bytes it read or wrote ([`crate::files::Seen`]): on restore, a file that
    /// changed since under unsaved changes in the tab is said to have changed, and Ctrl+S asks
    /// before replacing it.
    pub stamp: Option<crate::files::Stamp>,
    /// [`crate::files::digest`] of those bytes, in hex in the file.
    pub digest: Option<u64>,
    /// The kind of chart last picked for the tab's results ([`crate::results::chart::TabChart`]),
    /// by the name KQL's `render` gives it.
    pub chart: Option<Kind>,
    /// The chart's columns, combining and running total last picked in the chart setup
    /// ([`crate::results::chart::TabChart::columns`]), a line each: `chart-x`, `chart-y` and
    /// `chart-series` (once per column), `chart-no-series`, `chart-combine`, `chart-accumulate`.
    pub chart_columns: Choice,
    /// The tab's time range as chosen (Azure Monitor Logs), by its key ([`TimeRange::key`]): a
    /// tab restored without one, or with one that cannot be read, takes its profile's.
    pub range: Option<TimeRange>,
    /// Kept at the left of the strip.
    pub pinned: bool,
    /// The tab is a Query Store's page.
    pub page: Option<SavedPage>,
}

/// A Query Store's page as it is saved: its store, and what it shows, not its numbers. After a
/// restart it asks once it first shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedPage {
    /// The database, as statements name it, and as the tree's level names it (`None`: the
    /// profile's).
    pub name: String,
    pub database: Option<String>,
    pub span: Option<Span>,
    pub measure: Option<Measure>,
    pub window: Option<Window>,
    /// The query chosen, by its number, and its tab.
    pub query: Option<i64>,
    pub pane: Option<Pane>,
}

/// A closed tab kept to be reopened (Ctrl+Shift+T): the tab as it is saved, the place it was
/// at, the close it went with (tabs closed at once come back at once), and whether it was the
/// one that showed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClosedTab {
    pub tab: SavedTab,
    pub at: usize,
    pub batch: u64,
    pub shown: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    /// The sidebar's width and the editor's height, logical pixels.
    pub sidebar: Option<f32>,
    pub editor: Option<f32>,
    /// The sidebar's headers folded shut, by key.
    pub folded: Vec<String>,
    /// The view the sidebar's upper zone shows; `None` in a file from before views.
    pub view: Option<View>,
    /// The sidebar is folded away.
    pub side_folded: bool,
    /// The Azure view's headers that are open, by key: they start folded.
    pub azure_open: Vec<String>,
    /// How the Azure view groups and which kinds it shows; `None` in a file from before.
    pub azure_show: Option<crate::azure_tree::AzShow>,
    /// What the next export dialog starts from; `None` in a file from before they were kept.
    pub export: Option<ExportChoices>,
    /// The closed tabs kept to be reopened, the latest last.
    pub closed: Vec<ClosedTab>,
    /// The files opened or saved last, the latest first.
    pub recent_files: Vec<PathBuf>,
}

impl Session {
    pub fn encode(&self) -> String {
        let mut s = format!("{MAGIC}\nactive {}\n", self.active);
        if let Some(w) = self.sidebar {
            s.push_str(&format!("sidebar {w}\n"));
        }
        if let Some(h) = self.editor {
            s.push_str(&format!("editor {h}\n"));
        }
        for key in &self.folded {
            s.push_str(&format!("fold {}\n", key.replace('\n', " ")));
        }
        if let Some(v) = self.view {
            s.push_str(&format!("view {}\n", v.key()));
        }
        if self.side_folded {
            s.push_str("side-folded\n");
        }
        for key in &self.azure_open {
            s.push_str(&format!("azure-open {}\n", key.replace('\n', " ")));
        }
        if let Some(show) = &self.azure_show {
            s.push_str(&format!("azure-show {}\n", show.encode()));
        }
        for (key, value) in self.export.iter().flat_map(ExportChoices::encode) {
            s.push_str(&format!("{key} {value}\n"));
        }
        // A name that is not valid Unicode, or has a line break in it, would read back as
        // another file: it is not kept.
        for f in self.recent_files.iter().filter_map(|f| f.to_str()).filter(|f| !f.contains('\n')) {
            s.push_str(&format!("recent-file {f}\n"));
        }
        for t in &self.tabs {
            encode_tab(&mut s, "", t);
            s.push_str(&format!("text {}\n{}\n", t.text.len(), t.text));
        }
        for c in &self.closed {
            encode_tab(&mut s, CLOSED, &c.tab);
            s.push_str(&format!("{CLOSED}at {}\n{CLOSED}batch {}\n", c.at, c.batch));
            if c.shown {
                s.push_str(&format!("{CLOSED}shown\n"));
            }
            s.push_str(&format!("{CLOSED}text {}\n", escape(&c.tab.text)));
        }
        s
    }

    /// Reads a session back; `None` for a file in another format. What it does not know it
    /// skips, so a damaged file loses at most a tab.
    pub fn decode(src: &str) -> Option<Session> {
        let rest = src.strip_prefix(MAGIC)?.strip_prefix('\n')?;
        let mut s = Session::default();
        let mut at = 0;
        while at < rest.len() {
            let end = rest[at..].find('\n').map_or(rest.len(), |i| at + i);
            let line = &rest[at..end];
            at = (end + 1).min(rest.len());
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            // A closed tab's lines are an open tab's with `closed-` before them.
            let (closed, key) = match key.strip_prefix(CLOSED) {
                Some(k) => (true, k),
                None => (false, key),
            };
            match key {
                "tab" if closed => s.closed.push(ClosedTab { tab: SavedTab { connection: value.to_string(), ..SavedTab::default() }, ..ClosedTab::default() }),
                "at" | "batch" | "shown" | "text" if closed => {
                    if let Some(c) = s.closed.last_mut() {
                        match key {
                            "at" => c.at = value.parse().unwrap_or(0),
                            "batch" => c.batch = value.parse().unwrap_or(0),
                            "shown" => c.shown = true,
                            _ => c.tab.text = unescape(value),
                        }
                    }
                }
                _ if closed && !TAB_KEYS.contains(&key) => {}
                "active" => s.active = value.parse().unwrap_or(0),
                "sidebar" => s.sidebar = value.parse().ok().filter(|v: &f32| v.is_finite()),
                "editor" => s.editor = value.parse().ok().filter(|v: &f32| v.is_finite()),
                "fold" => s.folded.push(value.to_string()),
                "view" => s.view = View::parse(value),
                "side-folded" => s.side_folded = true,
                "azure-open" => s.azure_open.push(value.to_string()),
                "azure-show" => s.azure_show = Some(crate::azure_tree::AzShow::decode(value)),
                "recent-file" => s.recent_files.push(PathBuf::from(value)),
                k if k.starts_with("export-") => {
                    s.export.get_or_insert_with(ExportChoices::default).decode(k, value);
                }
                "tab" => s.tabs.push(SavedTab { connection: value.to_string(), ..SavedTab::default() }),
                "name" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.name = Some(value.to_string()).filter(|n| !n.trim().is_empty());
                    }
                }
                "pinned" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.pinned = true;
                    }
                }
                "caret" => {
                    let mut it = value.split(' ').map(|v| v.parse::<usize>().unwrap_or(0));
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.caret = (it.next().unwrap_or(0), it.next().unwrap_or(0));
                    }
                }
                "file" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.file = Some(PathBuf::from(value));
                    }
                }
                "modified" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.modified = true;
                    }
                }
                "stamp" => {
                    let v: Vec<u64> = value.split(' ').filter_map(|v| v.parse().ok()).collect();
                    if let (Some(t), [secs, nanos, len]) = (tab_of(&mut s, closed), v.as_slice())
                        && let Some(time) = SystemTime::UNIX_EPOCH.checked_add(Duration::new(*secs, (*nanos).min(999_999_999) as u32))
                    {
                        t.stamp = Some((time, *len));
                    }
                }
                "digest" => {
                    if let (Some(t), Ok(d)) = (tab_of(&mut s, closed), u64::from_str_radix(value, 16)) {
                        t.digest = Some(d);
                    }
                }
                "chart" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.chart = Kind::parse(value).filter(|k| *k != Kind::Table);
                    }
                }
                "chart-x" | "chart-y" | "chart-series" | "chart-no-series" | "chart-combine" | "chart-accumulate" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        decode_column(&mut t.chart_columns, key, value);
                    }
                }
                "range" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.range = TimeRange::parse(value);
                    }
                }
                "page" => {
                    if let Some(t) = tab_of(&mut s, closed) {
                        t.page = Some(SavedPage { name: value.to_string(), ..SavedPage::default() });
                    }
                }
                k if k.starts_with("page-") => {
                    if let Some(p) = tab_of(&mut s, closed).and_then(|t| t.page.as_mut()) {
                        decode_page(p, k, value);
                    }
                }
                "text" => {
                    // The text's length in bytes, then the text and a line break. One cut short,
                    // or not ending where its length says (a damaged file), loses its tab and
                    // ends the file. `get` takes only whole characters, so `at` stays on one.
                    let text = value
                        .parse::<usize>()
                        .ok()
                        .and_then(|len| rest.get(at..at.checked_add(len)?))
                        .filter(|text| matches!(rest[at + text.len()..].chars().next(), None | Some('\n')));
                    let Some(text) = text else {
                        s.tabs.pop();
                        break;
                    };
                    if let Some(t) = s.tabs.last_mut() {
                        t.text = text.to_string();
                    }
                    at = (at + text.len() + 1).min(rest.len());
                }
                _ => {}
            }
        }
        s.active = s.active.min(s.tabs.len().saturating_sub(1));
        Some(s)
    }

    /// Reads the session file; `None` when there is none or it cannot be read.
    pub fn load(path: &Path) -> Option<Session> {
        let text = std::fs::read_to_string(path).ok()?;
        Session::decode(&text)
    }

    /// Writes the session file, private to the user, through a temporary file so a crash
    /// leaves the old one whole. Each save has a temporary file of its own
    /// (`.session.<process>-<n>.kvero-tmp`, see [`kvero_platform::paths::replace`]): two
    /// windows saving at once never write into one file, and the save that completes last is
    /// the session. A session file that is a symbolic link stays one; the file it points to is
    /// written.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent() {
            kvero_platform::paths::create_private_dir(dir).map_err(fail)?;
        }
        kvero_platform::paths::replace(path, self.encode().as_bytes(), NewFile::Private).map_err(fail)
    }
}

/// The tab the lines read last opened: the last closed one's or the last open one's.
fn tab_of(s: &mut Session, closed: bool) -> Option<&mut SavedTab> {
    if closed { s.closed.last_mut().map(|c| &mut c.tab) } else { s.tabs.last_mut() }
}

/// What a closed tab's lines start with.
const CLOSED: &str = "closed-";

/// The keys of a tab's lines but its text, which a closed tab's lines have too.
const TAB_KEYS: [&str; 23] = [
    "tab", "name", "pinned", "caret", "file", "modified", "stamp", "digest", "chart", "chart-x", "chart-y", "chart-series", "chart-no-series", "chart-combine",
    "chart-accumulate", "range", "page", "page-db", "page-range", "page-measure", "page-window", "page-query", "page-pane",
];

/// Writes tab `t` but its text, each key with `pre` before it.
fn encode_tab(s: &mut String, pre: &str, t: &SavedTab) {
    s.push_str(&format!("{pre}tab {}\n", t.connection.replace('\n', " ")));
    if let Some(name) = &t.name {
        s.push_str(&format!("{pre}name {}\n", name.replace('\n', " ")));
    }
    if t.pinned {
        s.push_str(&format!("{pre}pinned\n"));
    }
    s.push_str(&format!("{pre}caret {} {}\n", t.caret.0, t.caret.1));
    // A name this file cannot hold is left out, as among the recent files: the tab comes back with
    // its text and no file, and saving asks where, instead of naming another file.
    if let Some(f) = t.file.as_ref().and_then(|f| f.to_str()).filter(|f| !f.contains('\n')) {
        s.push_str(&format!("{pre}file {f}\n"));
    }
    if t.modified {
        s.push_str(&format!("{pre}modified\n"));
    }
    if let Some((time, len)) = t.stamp
        && let Ok(d) = time.duration_since(SystemTime::UNIX_EPOCH)
    {
        s.push_str(&format!("{pre}stamp {} {} {len}\n", d.as_secs(), d.subsec_nanos()));
    }
    if let Some(digest) = t.digest {
        s.push_str(&format!("{pre}digest {digest:016x}\n"));
    }
    if let Some(kind) = t.chart {
        s.push_str(&format!("{pre}chart {}\n", kind.key()));
    }
    encode_columns(s, pre, &t.chart_columns);
    if let Some(range) = t.range {
        s.push_str(&format!("{pre}range {}\n", range.key()));
    }
    if let Some(p) = &t.page {
        s.push_str(&format!("{pre}page {}\n", p.name.replace('\n', " ")));
        if let Some(db) = &p.database {
            s.push_str(&format!("{pre}page-db {}\n", db.replace('\n', " ")));
        }
        if let Some(span) = p.span {
            s.push_str(&format!("{pre}page-range {}\n", span.kql()));
        }
        if let Some(m) = p.measure {
            s.push_str(&format!("{pre}page-measure {}\n", measure_key(m)));
        }
        if let Some(w) = p.window {
            s.push_str(&format!("{pre}page-window {} {}\n", w.from, w.to));
        }
        if let Some(q) = p.query {
            s.push_str(&format!("{pre}page-query {q}\n"));
        }
        if let Some(pane) = p.pane {
            s.push_str(&format!("{pre}page-pane {}\n", pane.key()));
        }
    }
}

/// A line `key value` of a page's: what it does not know it skips.
fn decode_page(p: &mut SavedPage, key: &str, value: &str) {
    match key {
        "page-db" => p.database = Some(value.to_string()),
        "page-range" => p.span = parse_span(value),
        "page-measure" => p.measure = parse_measure(value),
        "page-window" => {
            let v: Vec<i64> = value.split(' ').filter_map(|v| v.parse().ok()).collect();
            if let [from, to] = v.as_slice() {
                p.window = Some(Window::new(*from, *to));
            }
        }
        "page-query" => p.query = value.parse().ok(),
        "page-pane" => p.pane = Pane::parse(value),
        _ => {}
    }
}

/// A span as KQL's `ago` writes it, `24h` or `7d`: one the page's box offers, as only those
/// are written. Anything else is not the page's, and it keeps its own.
fn parse_span(s: &str) -> Option<Span> {
    let (n, unit) = match (s.strip_suffix('h'), s.strip_suffix('d')) {
        (Some(n), _) => (n, Unit::Hour),
        (_, Some(n)) => (n, Unit::Day),
        _ => return None,
    };
    let span = Span { n: n.parse().ok()?, unit };
    kvero_core::query_store::OFFERED.contains(&span).then_some(span)
}

/// `text` on one line: a backslash, a line break and a carriage return written as `\\`, `\n`
/// and `\r`.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")
}

/// The text [`escape`] wrote; a backslash before anything else stays as it is.
fn unescape(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// Writes the chart setup's picks of a tab, a line each, each key with `pre` before it; a name
/// with a line break in it is left out, as no line holds it.
fn encode_columns(s: &mut String, pre: &str, c: &Choice) {
    let ok = |n: &&String| !n.contains('\n');
    if let Some(x) = c.x_column.as_ref().filter(ok) {
        s.push_str(&format!("{pre}chart-x {x}\n"));
    }
    for y in c.y_columns.iter().flatten().filter(ok) {
        s.push_str(&format!("{pre}chart-y {y}\n"));
    }
    match &c.series {
        Some(v) if v.is_empty() => s.push_str(&format!("{pre}chart-no-series\n")),
        Some(v) => v.iter().filter(ok).for_each(|n| s.push_str(&format!("{pre}chart-series {n}\n"))),
        None => {}
    }
    if let Some(how) = c.combine {
        s.push_str(&format!("{pre}chart-combine {}\n", how.key()));
    }
    if let Some(on) = c.accumulate {
        s.push_str(&format!("{pre}chart-accumulate {on}\n"));
    }
}

/// Reads a line [`encode_columns`] wrote back into `c`; one it cannot read is left out.
fn decode_column(c: &mut Choice, key: &str, value: &str) {
    match key {
        "chart-x" => c.x_column = Some(value.to_string()),
        "chart-y" => c.y_columns.get_or_insert_default().push(value.to_string()),
        "chart-series" => c.series.get_or_insert_default().push(value.to_string()),
        "chart-no-series" => c.series = Some(Vec::new()),
        "chart-combine" => c.combine = Combine::parse(value),
        "chart-accumulate" => c.accumulate = value.parse().ok(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page's range comes back only as the box offers it: a session edited by hand, or one
    /// with a character of more than a byte where the unit stands, gives the page its own.
    #[test]
    fn a_page_range_is_one_the_box_offers() {
        assert_eq!(parse_span("24h"), Some(Span { n: 24, unit: Unit::Hour }));
        assert_eq!(parse_span("7d"), Some(Span { n: 7, unit: Unit::Day }));
        for odd in ["", "h", "0h", "5h", "1000d", "7 d", "7dd", "24é", "é", "-7d"] {
            assert_eq!(parse_span(odd), None, "{odd:?}");
        }
    }

    /// A change puts the save a few seconds off, and each further change puts it off again;
    /// saving leaves nothing due. Without a session file nothing is ever due.
    #[test]
    fn a_save_is_due_a_few_seconds_after_the_last_change() {
        let now = Instant::now();
        let mut none = SessionFile::new(None);
        none.touched(now);
        assert_eq!(none.due(), None);
        assert_eq!(none.saving(), None);
        let path = PathBuf::from("/nowhere/session");
        let mut file = SessionFile::new(Some(path.clone()));
        assert_eq!(file.due(), None);
        file.touched(now);
        assert_eq!(file.due(), Some(now + SAVE_DELAY));
        file.touched(now + Duration::from_secs(2));
        assert_eq!(file.due(), Some(now + Duration::from_secs(2) + SAVE_DELAY));
        assert_eq!(file.saving(), Some(path));
        assert_eq!(file.due(), None);
    }

    /// What is saved where the session file says is what it loads.
    #[test]
    fn a_session_file_loads_what_was_saved_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = SessionFile::new(Some(dir.path().join("state").join("session")));
        assert_eq!(file.load(), None, "none saved yet");
        let s = Session { tabs: vec![SavedTab { connection: "a".into(), text: "select 1".into(), ..SavedTab::default() }], ..Session::default() };
        s.save(&file.saving().unwrap()).unwrap();
        assert_eq!(file.load(), Some(s));
        assert_eq!(SessionFile::new(None).load(), None);
    }

    /// A tab whose file's name the session file cannot hold comes back with its text and no file,
    /// not with the name of another one.
    #[test]
    fn a_file_name_that_does_not_fit_is_left_out() {
        let tab = |file: &str| SavedTab { connection: "a".into(), text: "SELECT 1;".into(), file: Some(file.into()), modified: true, ..Default::default() };
        let s = Session { tabs: vec![tab("/tmp/two\nlines.sql"), tab("/tmp/orders.sql")], ..Default::default() };
        let back = Session::decode(&s.encode()).expect("a session");
        let files: Vec<Option<&str>> = back.tabs.iter().map(|t| t.file.as_ref().and_then(|f| f.to_str())).collect();
        assert_eq!(files, [None, Some("/tmp/orders.sql")]);
        assert_eq!(back.tabs[0].text, "SELECT 1;");
    }

    #[test]
    fn round_trip() {
        let s = Session {
            tabs: vec![
                SavedTab {
                    connection: "a".into(),
                    name: Some("Monthly report: orders".into()),
                    text: "SELECT 1;\ntab\nmore\n".into(),
                    caret: (1, 2),
                    file: None,
                    modified: false,
                    stamp: None,
                    digest: None,
                    chart: Some(Kind::Pie),
                    chart_columns: Choice {
                        x_column: Some("day of week".into()),
                        y_columns: Some(vec!["n".into(), "total sum".into()]),
                        series: Some(Vec::new()),
                        combine: Some(Combine::Avg),
                        accumulate: Some(true),
                        ..Choice::default()
                    },
                    range: Some(TimeRange::default()),
                    pinned: true,
                    page: None,
                },
                SavedTab {
                    connection: "local".into(),
                    name: None,
                    text: "text 5\nnot a key\n\nä".into(),
                    caret: (0, 0),
                    file: Some("/tmp/x y.sql".into()),
                    modified: true,
                    stamp: Some((SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789), 42)),
                    digest: Some(0x00f0_0000_0000_beef),
                    chart: None,
                    chart_columns: Choice::default(),
                    range: TimeRange::parse("2026-12-01T00:00:00Z/2026-12-02T00:00:30Z"),
                    pinned: false,
                    page: None,
                },
                SavedTab {
                    connection: "b".into(),
                    name: None,
                    text: String::new(),
                    caret: (0, 0),
                    file: None,
                    modified: false,
                    stamp: None,
                    digest: None,
                    chart: Some(Kind::Time),
                    chart_columns: Choice { series: Some(vec!["host".into(), "region".into()]), ..Choice::default() },
                    range: Some(TimeRange::Query),
                    pinned: false,
                    page: None,
                },
                // A Query Store's page, with all it keeps.
                SavedTab {
                    connection: "b".into(),
                    page: Some(SavedPage {
                        name: "shop".into(),
                        database: Some("Shop".into()),
                        span: Some(Span { n: 7, unit: Unit::Day }),
                        measure: Some(Measure::Waits),
                        window: Some(Window::new(1_797_602_400, 1_797_606_000)),
                        query: Some(1187),
                        pane: Some(Pane::Who),
                    }),
                    ..SavedTab::default()
                },
                // One that keeps only its database.
                SavedTab { connection: "b".into(), page: Some(SavedPage { name: "Sales".into(), ..SavedPage::default() }), ..SavedTab::default() },
            ],
            active: 1,
            sidebar: Some(300.5),
            editor: Some(200.0),
            folded: vec!["connections".into(), "group ACME prod".into(), "schema".into()],
            view: Some(View::Azure),
            side_folded: true,
            azure_open: vec!["az sub 22222222-2222-4222-8222-222222222222".into()],
            azure_show: Some(crate::azure_tree::AzShow { by_group: true, apps: true, sql: false, workspaces: true }),
            export: Some(ExportChoices { format: crate::export::Format::Tsv, delimiter: '\t', header: false, bom: true, csv_null: "\\N", tsv_null: "" }),
            closed: vec![
                ClosedTab {
                    tab: SavedTab {
                        connection: "a".into(),
                        name: Some("orders".into()),
                        text: "SELECT '\\n' AS a;\r\n\ntab b\nactive 7\n\\".into(),
                        caret: (2, 1),
                        file: Some("/tmp/orders.sql".into()),
                        modified: true,
                        stamp: Some((SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 5), 9)),
                        digest: Some(7),
                        chart: Some(Kind::Bar),
                        chart_columns: Choice { x_column: Some("day".into()), ..Choice::default() },
                        range: Some(TimeRange::Query),
                        pinned: true,
                        page: None,
                    },
                    at: 3,
                    batch: 2,
                    shown: true,
                },
                ClosedTab { tab: SavedTab { connection: "b".into(), text: "x".into(), ..SavedTab::default() }, at: 0, batch: 2, shown: false },
            ],
            recent_files: vec!["/tmp/Umsätze 2026.sql".into(), "/tmp/orders.sql ".into()],
        };
        assert_eq!(Session::decode(&s.encode()), Some(s.clone()));
        // A closed tab's lines all start with `closed-`, its text on its one line, so a build
        // that does not know them skips each; what it reads is the session without them.
        let text = s.encode();
        let first = text.find("closed-").unwrap();
        assert!(text[first..].lines().all(|l| l.starts_with("closed-")), "{text}");
        let skipped: String = text.lines().filter(|l| !l.starts_with("closed-")).map(|l| format!("{l}\n")).collect();
        assert_eq!(Session::decode(&skipped), Some(Session { closed: Vec::new(), ..s }));
        // A closed tab's line that is not one of a tab's is not taken for the session's.
        let odd = Session::decode("kvero session 1\nactive 0\nclosed-tab a\nclosed-active 5\nclosed-fold x\nclosed-text y\n").unwrap();
        assert_eq!((odd.active, odd.folded.len(), odd.closed.len()), (0, 0, 1));
        assert_eq!(unescape("a\\qb\\"), "a\\qb\\", "a backslash before anything else stays");
        assert_eq!(Session::decode("something else"), None);
        // A chart kind is read in any case; a table, or a kind Kvero does not draw, is none.
        let kinds = Session::decode("kvero session 1\ntab a\nchart BarChart\ntext 0\n\ntab b\nchart table\ntext 0\n\ntab c\nchart card\ntext 0\n\n").unwrap();
        assert_eq!(kinds.tabs.iter().map(|t| t.chart).collect::<Vec<_>>(), [Some(Kind::Bar), None, None]);
        // A range is read by its key; one that cannot be read is none, and the tab takes its
        // profile's.
        let ranges = Session::decode("kvero session 1\ntab a\nrange PT30M\ntext 0\n\ntab b\nrange P1M\ntext 0\n\ntab c\ntext 0\n\n").unwrap();
        assert_eq!(ranges.tabs.iter().map(|t| t.range).collect::<Vec<_>>(), [TimeRange::parse("PT30M"), None, None]);
        // A name of blanks is none.
        let names = Session::decode("kvero session 1\ntab a\nname  \ntext 0\n\ntab b\nname x\ntext 0\n\n").unwrap();
        assert_eq!(names.tabs.iter().map(|t| t.name.as_deref()).collect::<Vec<_>>(), [None, Some("x")]);
        // Cut short: the damaged tab goes.
        let text = Session { tabs: vec![SavedTab { connection: "a".into(), text: "abc".into(), ..SavedTab::default() }], ..Session::default() }.encode();
        let cut = Session::decode(&text[..text.len() - 3]).unwrap();
        assert!(cut.tabs.is_empty());
        // Damaged in other ways: the tab goes, the ones before it stay, and nothing panics
        // (the app reads the file as it starts).
        let good = "kvero session 1\ntab a\ntext 1\nx\n";
        for damaged in [
            "tab local\ntext 1\naé\n",
            "tab local\ntext 2\naé\n",
            "tab local\ntext 1\nab\n",
            "tab local\ntext 18446744073709551615\nx\n",
            "tab local\ntext 99999999999999999999\nx\n",
            "tab local\ntext -1\nx\n",
        ] {
            let s = Session::decode(&format!("{good}{damaged}")).unwrap_or_else(|| panic!("{damaged:?}"));
            assert_eq!(s.tabs.iter().map(|t| (t.connection.as_str(), t.text.as_str())).collect::<Vec<_>>(), [("a", "x")], "{damaged:?}");
        }
        let s = Session::decode("kvero session 1\ntab local\ntext 3\naé\n").unwrap();
        assert_eq!(s.tabs[0].text, "aé", "a text with its length right");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("session");
        let s = Session { tabs: vec![SavedTab { connection: "a".into(), text: "x".into(), ..SavedTab::default() }], ..Session::default() };
        s.save(&path).unwrap();
        assert_eq!(Session::load(&path), Some(s));
        if let Some(m) = kvero_platform::paths::mode(&path) {
            assert_eq!(m, 0o600);
        }
    }

    /// Q13: a session file that is a symbolic link stays a link, and the file it points to is
    /// written, private: the first save creates it where the link points, the next replaces it.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn saving_through_a_symlink_keeps_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("kept").join("session");
        kvero_platform::paths::create_private_dir(real.parent().unwrap()).unwrap();
        let link = dir.path().join("state").join("session");
        kvero_platform::paths::create_private_dir(link.parent().unwrap()).unwrap();
        std::fs::soft_link("../kept/session", &link).unwrap();
        for text in ["first", "second"] {
            let s = Session { tabs: vec![SavedTab { connection: "a".into(), text: text.into(), ..SavedTab::default() }], ..Session::default() };
            s.save(&link).unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "{text}");
            assert_eq!(Session::load(&real), Some(s), "{text}");
            if let Some(m) = kvero_platform::paths::mode(&real) {
                assert_eq!(m, 0o600, "{text}");
            }
        }
    }

    /// Two windows saving the session at once: each save writes a temporary file of its own, so
    /// every save succeeds and the file is one of them whole.
    #[test]
    fn saves_at_once_do_not_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("session");
        let sessions: Vec<Session> = (0..2)
            .map(|k| Session {
                tabs: vec![SavedTab { connection: "a".into(), text: k.to_string().repeat(256 * 1024), ..SavedTab::default() }],
                ..Session::default()
            })
            .collect();
        std::thread::scope(|s| {
            for one in &sessions {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..40 {
                        one.save(path).unwrap();
                    }
                });
            }
        });
        assert!(sessions.contains(&Session::load(&path).unwrap()), "one save's session whole");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["session"]);
    }
}
