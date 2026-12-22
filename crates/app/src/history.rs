//! The history search (PLAN section 10): Ctrl+R lists this connection's past runs, Ctrl+Shift+R
//! every connection's, in a palette ranked fuzzily as the query is typed, each with its age, row
//! count and, for Azure Monitor Logs, the time range it ran with. The engine records every run in `history.db`; the palette reads the same file
//! through a handle of its own, opened when it is asked for.
//!
//! The palette holds each statement as its line only, cut to what a row shows, and a statement
//! is read whole when it is chosen. A long statement is still found by text past its line: as
//! the query changes, a thread of the palette's own looks through the whole statements of the
//! items whose line is cut, in the file, and the items it finds join the results when it is
//! done (B71). A history at its 64 MB limit held 128 MB while the palette was open, as whole
//! statements and folded copies of them.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use kvero_core::driver::{RunRange, TimeRange};
use kvero_engine::{History, HistoryLimits, HistoryRun};
use kvero_ui::fuzzy::Matcher;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::palette::{Palette, PaletteItem};

use crate::connections::Connections;
use crate::fmt::{ago, duration, thousands};
use crate::latest::{Latest, Threads};

/// Entries read for one search; the palette ranks among them.
const ENTRIES: usize = 2000;
/// A statement shows at most this many characters in its line.
const SHOWN_CHARS: usize = 240;

/// A statement in one line: runs of white space as one space, cut to what a row shows.
pub fn one_line(sql: &str) -> String {
    line(sql).0
}

/// [`one_line`], and whether the statement had to be cut.
fn line(sql: &str) -> (String, bool) {
    let mut out = String::new();
    for (i, word) in sql.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() > SHOWN_CHARS {
            let cut: String = out.chars().take(SHOWN_CHARS).collect();
            return (format!("{cut}…"), true);
        }
    }
    (out, false)
}

/// What the tooltip of a statement in the sidebar holds of it at most: enough to tell two that
/// start alike apart, and still a tooltip.
const TIP_LINES: usize = 12;
const TIP_CHARS: usize = 600;

/// What the tooltip of a run of the history says: how it went, how long it took and how long
/// ago that was, then its statement `sql` line by line, whose end is left out where it is long.
pub fn run_tip(run: &HistoryRun, sql: &str, now: SystemTime) -> String {
    // That it failed comes first: it is what tells this run from one that went well.
    let failed = run.failed.then(|| "Failed".to_string());
    let mut out: Vec<String> = failed.into_iter().chain(source_word(run.source).map(str::to_string)).collect();
    if !run.failed {
        out.extend(outcome(run));
    }
    if run.source != kvero_engine::HistorySource::McpRejected {
        out.push(duration(run.duration));
    }
    out.push(ago(run.time, now));
    let mut tip = out.join(" · ");
    let mut left = TIP_CHARS;
    for (i, line) in sql.lines().map(str::trim_end).filter(|l| !l.is_empty()).enumerate() {
        tip.push('\n');
        if i == TIP_LINES || left == 0 {
            tip.push('…');
            break;
        }
        let line = line.replace('\t', "    ");
        let shown: String = line.chars().take(left).collect();
        left -= shown.chars().count();
        tip.push_str(&shown);
        if shown.len() < line.len() {
            tip.push('…');
            break;
        }
    }
    tip
}

/// Whose SQL a run's was where it was not the user's own: run from an MCP client's card, edited,
/// under a grant, or rejected.
fn source_word(source: kvero_engine::HistorySource) -> Option<&'static str> {
    match source {
        kvero_engine::HistorySource::User => None,
        kvero_engine::HistorySource::McpApproved => Some("MCP"),
        kvero_engine::HistorySource::McpEdited => Some("MCP, edited"),
        kvero_engine::HistorySource::McpGranted => Some("MCP, granted"),
        kvero_engine::HistorySource::McpRejected => Some("MCP, rejected"),
    }
}

/// How a run went: that it failed, or its rows. A rejected request never ran: it has none to
/// tell.
fn outcome(run: &HistoryRun) -> Option<String> {
    if run.failed {
        Some("failed".to_string())
    } else if run.source != kvero_engine::HistorySource::McpRejected {
        Some(format!("{} row{}", thousands(run.rows), if run.rows == 1 { "" } else { "s" }))
    } else {
        None
    }
}

/// An entry of the history chosen to go into the editor: its whole statement, the connection
/// it ran on, and the time range it ran with (Azure Monitor Logs), which becomes the tab's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub sql: String,
    pub connection: String,
    pub range: Option<RunRange>,
}

/// The palette over the history, and the runs its items stand for.
pub struct HistoryView {
    pub palette: Palette,
    /// The run of each item.
    runs: Vec<HistoryRun>,
    /// The file, shared with the search's thread, which holds it while it looks.
    file: Arc<Mutex<History>>,
    search: Search,
}

/// The items whose line is cut, which the search looks through: each one's item, its entry,
/// and its extra words, matched after the statement as the palette matches them after the line.
struct Cut {
    items: Vec<usize>,
    ids: Vec<i64>,
    extra: Vec<String>,
}

/// A query to look for: the query, and the cut items to look through (their places in
/// [`Cut`]), those whose line does not match it.
type Job = (String, Vec<usize>);
/// What a query found: the query, and the items found past their line.
type Found = (String, Vec<usize>);

/// The search past the lines.
struct Search {
    cut: Arc<Cut>,
    /// The query last looked for, or being looked for.
    asked: String,
    /// The thread, made when it is first needed, which looks for the newest query asked for
    /// while it is still waited for, and gives up one that no longer is; it ends with the
    /// palette.
    thread: Latest<Job, Found>,
}

impl Search {
    /// The search through `cut`, whose statements are read from `file`.
    fn new(cut: Cut, file: &Arc<Mutex<History>>) -> Search {
        let cut = Arc::new(cut);
        let (file, items) = (file.clone(), cut.clone());
        let thread = Latest::new("kvero-history", Threads::Kept, move |(query, which): Job, still_wanted: &dyn Fn() -> bool| {
            look(&file, &items, &which, &query, still_wanted).map(|found| (query, found))
        });
        Search { cut, asked: String::new(), thread }
    }
}

/// The items of `which` (places in `cut`) whose whole statement, with their extra words, holds
/// the characters of `query` in order, as the palette matches a line; `None` when `wanted`
/// said stop, or the file could not be read. The statements are read from the file one at a
/// time and not kept: 64 MB of them take about 15 ms to read and a few to match.
fn look(file: &Mutex<History>, cut: &Cut, which: &[usize], query: &str, wanted: impl Fn() -> bool) -> Option<Vec<usize>> {
    let m = Matcher::new(query);
    let ids: Vec<i64> = which.iter().map(|&k| cut.ids[k]).collect();
    let mut found = Vec::new();
    let mut whole = true;
    let h = hold(file);
    h.statements(&ids, |k, sql| {
        if !wanted() {
            whole = false;
            return false;
        }
        let k = which[k];
        if m.in_order(&[sql, &cut.extra[k]]) {
            found.push(cut.items[k]);
        }
        true
    })
    .ok()?;
    whole.then_some(found)
}

/// The file, held for reading. A search that panicked while it held it (in debug builds and
/// tests; a release build aborts) left it as it was, as the search only reads: the history
/// stays open to the searches and the choices after it.
fn hold(file: &Mutex<History>) -> MutexGuard<'_, History> {
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HistoryView {
    /// The runs on `connection` (all with `None`), newest first. `name` is the connection's
    /// name for the placeholder.
    pub fn open(path: &Path, connection: Option<(&str, &str)>, conns: &Connections, theme: &Theme, now: SystemTime) -> Result<HistoryView, String> {
        let h = History::open(path, HistoryLimits::default())?;
        let lines = h.recent(connection.map(|(id, _)| id), ENTRIES, line)?;
        let all = connection.is_none();
        let mut cut = Cut { items: Vec::new(), ids: Vec::new(), extra: Vec::new() };
        let mut runs = Vec::with_capacity(lines.len());
        let mut items = Vec::with_capacity(lines.len());
        for (i, (e, (text, was_cut))) in lines.into_iter().enumerate() {
            let mut sec = Vec::new();
            if all {
                // Local's profile comes from there as the others' do.
                sec.push(conns.standing_for(&e.connection).map_or_else(|| e.connection.clone(), |c| c.name));
            }
            sec.extend(source_word(e.source).map(str::to_string));
            sec.extend(outcome(&e));
            // The time range it ran with, as chosen, which choosing it gives the tab again; "set
            // in query" where it was sent with none (its query filtered on its own time), which
            // leaves the tab's range as it is ([`AppState::range_from_history`]).
            if let Some(r) = &e.range {
                sec.push(if r.sent.is_none() { TimeRange::Query.label() } else { r.chosen.label() });
            }
            sec.push(ago(e.time, now));
            let mut it = PaletteItem::new(&text, &sec.join(" · "));
            if e.failed {
                it.color = Some(theme.error);
            }
            if all {
                it.extra = sec[0].clone();
            }
            if was_cut {
                cut.items.push(i);
                cut.ids.push(e.id);
                cut.extra.push(it.extra.clone());
            }
            items.push(it);
            runs.push(e);
        }
        let placeholder = match connection {
            Some((_, name)) => format!("Search the history of {name}…"),
            None => "Search the history of every connection…".to_string(),
        };
        let mut palette = Palette::new(items, &placeholder);
        palette.set_footer(&[("Enter", "insert"), ("Ctrl+Enter", "in a new tab"), ("Esc", "close")]);
        palette.set_empty_text(if runs.is_empty() { "Nothing has run here yet" } else { "Nothing matches" });
        let file = Arc::new(Mutex::new(h));
        let search = Search::new(cut, &file);
        Ok(HistoryView { palette, runs, file, search })
    }

    /// Looks past the lines for the palette's query, if it changed since it was last looked
    /// for: on the thread, or here when no thread could be made. Called after each input.
    pub fn ask(&mut self) {
        let q = self.palette.query();
        if q == self.search.asked {
            return;
        }
        self.search.asked = q.clone();
        self.search.thread.forget();
        // The cut items whose line does not match; none while the lines fill the results.
        let which: Vec<usize> = match self.palette.line_matches() {
            Some(lined) if !q.trim().is_empty() => {
                let lined: HashSet<usize> = lined.collect();
                (0..self.search.cut.items.len()).filter(|&k| !lined.contains(&self.search.cut.items[k])).collect()
            }
            _ => Vec::new(),
        };
        if which.is_empty() {
            return;
        }
        if !self.search.thread.ask((q.clone(), which.clone())) {
            let found = look(&self.file, &self.search.cut, &which, &q, || true).unwrap_or_default();
            self.palette.set_found_past(&q, found);
        }
    }

    /// Takes in what the thread found for the query waited for. Whether the palette changed.
    /// A query typed since it was last looked for is asked for first.
    pub fn poll(&mut self) -> bool {
        self.ask();
        let Some((query, found)) = self.search.thread.take() else { return false };
        self.palette.set_found_past(&query, found);
        true
    }

    /// Whether the results still wait for the search past the lines.
    pub fn searching(&self) -> bool {
        self.search.thread.waiting() || self.palette.query() != self.search.asked
    }

    /// The whole statement of item `index`, its connection and its time range, the statement
    /// read from the file as it is chosen; `None` when the file no longer has it.
    pub fn chosen(&self, index: usize) -> Option<Chosen> {
        let run = self.runs.get(index)?;
        // A search still looking lets go of the file.
        self.search.thread.forget();
        let sql = hold(&self.file).statement(run.id).ok()??;
        Some(Chosen { sql, connection: run.connection.clone(), range: run.range })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn lines_and_ages() {
        assert_eq!(one_line("SELECT *\n  FROM t\n\tWHERE x = 1"), "SELECT * FROM t WHERE x = 1");
        let long = "x ".repeat(400);
        assert!(one_line(&long).ends_with('…') && one_line(&long).chars().count() == SHOWN_CHARS + 1);
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(ago(t, t + Duration::from_secs(5)), "just now");
        assert_eq!(ago(t, t + Duration::from_secs(700)), "11 min ago");
        assert_eq!(ago(t, t + Duration::from_secs(90_000)), "1 d ago");
    }

    /// A tooltip says how a run went before its statement: "Failed" first, an MCP run by its
    /// word, a rejected one without the time it never took. A statement keeps its lines, but the
    /// empty ones, as far as [`TIP_LINES`] and [`TIP_CHARS`] go.
    #[test]
    fn the_tooltip_of_a_run() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let run = |failed, rows, source| HistoryRun {
            id: 1,
            time: now - Duration::from_secs(700),
            connection: "a".into(),
            duration: Duration::from_millis(38),
            rows,
            failed,
            source,
            range: None,
        };
        use kvero_engine::HistorySource::{McpApproved, McpRejected, User};
        assert_eq!(run_tip(&run(false, 1204, User), "SELECT 1\n\n\tFROM t  \n", now), "1,204 rows · 38 ms · 11 min ago\nSELECT 1\n    FROM t");
        assert_eq!(run_tip(&run(true, 0, User), "SELECT nope", now), "Failed · 38 ms · 11 min ago\nSELECT nope");
        assert_eq!(run_tip(&run(false, 1, McpApproved), "SELECT 1", now), "MCP · 1 row · 38 ms · 11 min ago\nSELECT 1");
        assert_eq!(run_tip(&run(false, 0, McpRejected), "SELECT 1", now), "MCP, rejected · 11 min ago\nSELECT 1");
        let lines = run_tip(&run(false, 1, User), &"SELECT 1;\n".repeat(40), now);
        assert_eq!(lines.lines().count(), 1 + TIP_LINES + 1, "{lines}");
        assert!(lines.ends_with("\n…"));
        let long = run_tip(&run(false, 1, User), &"ä".repeat(5000), now);
        assert_eq!(long.lines().nth(1).unwrap().chars().count(), TIP_CHARS + 1, "cut on a whole character");
        assert!(long.ends_with("ä…"));
    }

    /// A search that panics while it holds the file does not shut the history: the searches
    /// past the lines and the statements chosen after it still read it.
    #[test]
    fn a_panic_in_a_search_leaves_the_history_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let sql = format!("SELECT {} AS needle", "1 + ".repeat(SHOWN_CHARS));
        let mut h = History::open(&path, HistoryLimits::default()).unwrap();
        h.record(&kvero_engine::NewHistoryEntry {
            time: SystemTime::now(),
            connection: "a".into(),
            dialect: kvero_core::driver::Engine::Sqlite,
            sql: sql.clone(),
            duration: Duration::ZERO,
            rows: 1,
            error: None,
            source: kvero_engine::HistorySource::User,
            range: None,
        })
        .unwrap();
        drop(h);
        // No connections file: the test reads none of the user's.
        let conns = Connections::load(dir.path().join("connections.toml"), None, None);
        let view = HistoryView::open(&path, None, &conns, &Theme::default(), SystemTime::now()).unwrap();
        assert_eq!(view.search.cut.items, [0], "the statement is longer than its line");
        let panicked = std::thread::scope(|s| {
            s.spawn(|| {
                let _held = view.file.lock().unwrap();
                panic!("the search failed");
            })
            .join()
        });
        assert!(panicked.is_err() && view.file.is_poisoned());
        assert_eq!(look(&view.file, &view.search.cut, &[0], "needle", || true), Some(vec![0]));
        assert_eq!(view.chosen(0).map(|c| c.sql), Some(sql));
    }
}
