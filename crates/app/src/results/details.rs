//! What an open row of a result shows, the grid's lines of a name and a value
//! ([`DetailLine`]): a line per column, its value as its cell shows it; and under a column that
//! holds JSON (an Azure Monitor dynamic such as `customDimensions`, PostgreSQL's json and jsonb,
//! MySQL's JSON) a line per member, deeper at each level. A string in it that holds an object or
//! an array opens as what it holds, as the portal shows it: App Insights keeps an object inside
//! customDimensions as a string of JSON. So does a text column's value that is one: SQL Server
//! keeps JSON in nvarchar, MariaDB's JSON is text, SQLite's TEXT and computed columns are. Each line knows where its value is
//! ([`At`]), which the line's menu writes into the query from (`state::menu`).
//!
//! JSON is read when the row opens, and again when a line's menu opens; a value too large to
//! read at once on the window's thread, members past the first [`MAX_MEMBERS`], and levels past
//! [`MAX_DEPTH`] are left out, a line saying how many members were.

use std::io;

use kvero_core::driver::ColumnKind;
pub use kvero_core::query::refine::value_at;
use kvero_core::query::refine::{Step, held};
use kvero_core::result::ResultSet;
use kvero_ui::widgets::grid::{CELL_BYTES, CellKind, DetailLine};

use crate::fmt::thousands;

/// JSON longer than this is not looked into: reading it would hold the window up.
pub const MAX_JSON: usize = 256 * 1024;
/// Levels inside a JSON value shown; deeper ones show as their value only.
pub const MAX_DEPTH: u16 = 8;
/// Members of one object or array shown.
pub const MAX_MEMBERS: usize = 200;
/// Lines of one row: its JSON's members stop where they would pass it.
const MAX_LINES: usize = 3000;

/// Where an open row's line has its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    /// The column's own value: the cell.
    Column,
    /// A value inside the column's JSON, at this path.
    Inner(Vec<Step>),
    /// Members left out after the first [`MAX_MEMBERS`]: none to act on.
    More,
}

/// A line of an open row, and where its value is.
pub struct Node {
    pub line: DetailLine,
    pub at: At,
}

/// The lines of result row `row` (of the result's own order) open: a line per column, then
/// the members of the JSON one holds, if any.
pub fn nodes(set: &ResultSet, row: u64) -> Vec<Node> {
    let mut out = Vec::new();
    for (col, column) in set.columns().iter().enumerate() {
        let mut value = String::new();
        let kind = super::cell_text(set, row, col, &mut value);
        out.push(Node { line: DetailLine { depth: 0, name: column.name.clone(), value, kind, col }, at: At::Column });
        if let Some(json) = json_of(set, row, col) {
            if json.is_object() || json.is_array() {
                members(&json, col, 1, &mut Vec::new(), &mut out);
            } else if let Some(held) = held(&json) {
                members(&held, col, 1, &mut vec![Step::Parse], &mut out);
            }
        }
    }
    out
}

/// The JSON in column `col` of result row `row`: a JSON column's value read, a text column's
/// value that starts as an object or an array does as the string of JSON it is (its members are
/// reached through a [`Step::Parse`], as those of a string of JSON inside a dynamic). None for
/// a column of another kind, a NULL, a value that is no JSON or one too long to read here
/// ([`MAX_JSON`]).
pub fn json_of(set: &ResultSet, row: u64, col: usize) -> Option<serde_json::Value> {
    let kind = set.columns().get(col)?.kind;
    let kvero_core::value::Cell::Text(t) = set.cell(row, col)? else { return None };
    if t.len() > MAX_JSON {
        return None;
    }
    match kind {
        ColumnKind::Json => serde_json::from_str(t).ok(),
        // A computed column of SQLite's has no type.
        ColumnKind::Text | ColumnKind::Other if t.trim_start().starts_with(['{', '[']) => Some(serde_json::Value::String(t.to_string())),
        _ => None,
    }
}

/// A value inside JSON as text to copy: a string itself, anything else as compact JSON.
pub fn copy_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// The lines of the members of `v` (an object or an array) of column `col`, at `depth`, its
/// path `path`, into `out`; each member that holds others followed by theirs.
fn members(v: &serde_json::Value, col: usize, depth: u16, path: &mut Vec<Step>, out: &mut Vec<Node>) {
    let entries: Box<dyn Iterator<Item = (Step, &serde_json::Value)>> = match v {
        serde_json::Value::Object(m) => Box::new(m.iter().map(|(k, v)| (Step::Key(k.clone()), v))),
        serde_json::Value::Array(a) => Box::new(a.iter().enumerate().map(|(i, v)| (Step::Index(i), v))),
        _ => return,
    };
    let count = match v {
        serde_json::Value::Object(m) => m.len(),
        serde_json::Value::Array(a) => a.len(),
        _ => 0,
    };
    for (n, (step, child)) in entries.enumerate() {
        if n == MAX_MEMBERS || out.len() >= MAX_LINES {
            let left = count - n;
            let value = format!("{} more", thousands(left as u64));
            out.push(Node { line: DetailLine { depth, name: "…".into(), value, kind: CellKind::Null, col }, at: At::More });
            return;
        }
        let name = match &step {
            Step::Key(k) => k.clone(),
            Step::Index(i) => format!("[{i}]"),
            Step::Parse => String::new(),
        };
        let (value, kind) = shown(child);
        path.push(step);
        out.push(Node { line: DetailLine { depth, name, value, kind, col }, at: At::Inner(path.clone()) });
        if depth < MAX_DEPTH {
            match held(child) {
                Some(held) => {
                    path.push(Step::Parse);
                    members(&held, col, depth + 1, path, out);
                    path.pop();
                }
                None => members(child, col, depth + 1, path, out),
            }
        }
        path.pop();
    }
}

/// A member's value as its line shows it, and its kind: a string without its quotes, a number
/// and a bool as written, null as NULL, an object or an array as compact JSON, cut where a cell
/// would be.
fn shown(v: &serde_json::Value) -> (String, CellKind) {
    match v {
        serde_json::Value::Null => (String::new(), CellKind::Null),
        serde_json::Value::Bool(b) => (b.to_string(), CellKind::Text),
        serde_json::Value::Number(n) => (n.to_string(), CellKind::Number),
        serde_json::Value::String(s) => (cut(s), CellKind::Text),
        v => {
            let mut w = Limited { out: Vec::new(), left: CELL_BYTES };
            let _ = serde_json::to_writer(&mut w, v);
            // The cut may fall inside a character: up to the last whole one.
            let mut out = w.out;
            if let Err(e) = std::str::from_utf8(&out) {
                out.truncate(e.valid_up_to());
            }
            (String::from_utf8(out).unwrap_or_default(), CellKind::Text)
        }
    }
}

/// `s` cut to about what a cell shows, at a character's boundary.
fn cut(s: &str) -> String {
    if s.len() <= CELL_BYTES {
        return s.to_string();
    }
    let mut end = CELL_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// A writer that takes `left` bytes more and then fails, which stops a serializer: a value's
/// summary needs no more than a cell shows.
struct Limited {
    out: Vec<u8>,
    left: usize,
}

impl io::Write for Limited {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(io::Error::other("enough"));
        }
        let n = buf.len().min(self.left);
        self.out.extend_from_slice(&buf[..n]);
        self.left -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::Column;
    use kvero_core::result::{ChunkBuilder, ResultSet};

    /// A result of one row: a name and a dynamic.
    fn result(json: &str) -> ResultSet {
        let cols = vec![Column::new("name", "string", ColumnKind::Text), Column::new("customDimensions", "dynamic", ColumnKind::Json)];
        let mut set = ResultSet::new(cols);
        let mut b = ChunkBuilder::new(2);
        b.push_text("GET /");
        b.push_text(json);
        b.end_row();
        set.push(b.take().unwrap());
        set
    }

    #[test]
    fn a_json_column_shows_its_members_deeper() {
        let set = result(r#"{"Region":"west","Count":3,"items":[{"a":true},null],"empty":{}}"#);
        let lines: Vec<(u16, String, String, CellKind)> = nodes(&set, 0).into_iter().map(|n| (n.line.depth, n.line.name, n.line.value, n.line.kind)).collect();
        let want = [
            (0, "name", "GET /", CellKind::Text),
            (0, "customDimensions", r#"{"Region":"west","Count":3,"items":[{"a":true},null],"empty":{}}"#, CellKind::Text),
            (1, "Count", "3", CellKind::Number),
            (1, "Region", "west", CellKind::Text),
            (1, "empty", "{}", CellKind::Text),
            (1, "items", r#"[{"a":true},null]"#, CellKind::Text),
            (2, "[0]", r#"{"a":true}"#, CellKind::Text),
            (3, "a", "true", CellKind::Text),
            (2, "[1]", "", CellKind::Null),
        ];
        let want: Vec<(u16, String, String, CellKind)> = want.iter().map(|(d, n, v, k)| (*d, n.to_string(), v.to_string(), *k)).collect();
        assert_eq!(lines, want);
        let n = nodes(&set, 0);
        assert_eq!(n[7].at, At::Inner(vec![Step::Key("items".into()), Step::Index(0), Step::Key("a".into())]));
        assert!(n.iter().all(|n| n.line.col == if n.line.name == "name" { 0 } else { 1 }));
        let root = json_of(&set, 0, 1).unwrap();
        let At::Inner(path) = &n[7].at else { unreachable!() };
        assert_eq!(value_at(&root, path), Some(serde_json::json!(true)));
    }

    /// A summary of an object cut where a cell would be ends on a whole character.
    #[test]
    fn a_cut_summary_ends_on_a_whole_character() {
        for key in ["b", "bb"] {
            let json = format!("{{\"a\":{{\"{key}\":\"{}\"}}}}", "ü".repeat(CELL_BYTES));
            let n = nodes(&result(&json), 0);
            let summary = &n[2].line.value;
            assert_eq!(n[2].line.name, "a");
            let end: String = summary.chars().rev().take(4).collect();
            assert!(!summary.contains('\u{FFFD}') && summary.len() >= CELL_BYTES - 1, "{key}: ends {end:?} reversed");
        }
    }

    /// App Insights keeps a member of customDimensions that is an object as a string of JSON:
    /// it opens as the object it holds, as the portal shows it.
    #[test]
    fn a_string_of_json_inside_opens_as_what_it_holds() {
        let set = result(r#"{"customer":"c-37","cart":"{\"items\": 2, \"skus\": \"[\\\"A-1\\\"]\"}","note":"{not json","n":"5"}"#);
        let lines: Vec<(u16, String, String)> = nodes(&set, 0).into_iter().map(|n| (n.line.depth, n.line.name, n.line.value)).collect();
        let want = [
            (1, "cart", r#"{"items": 2, "skus": "[\"A-1\"]"}"#),
            (2, "items", "2"),
            (2, "skus", r#"["A-1"]"#),
            (3, "[0]", "A-1"),
            (1, "customer", "c-37"),
            (1, "n", "5"),
            (1, "note", "{not json"),
        ];
        let want: Vec<(u16, String, String)> = want.iter().map(|(d, n, v)| (*d, n.to_string(), v.to_string())).collect();
        assert_eq!(lines[2..], want[..], "a string of a scalar or of no JSON stays a string");
        let n = nodes(&set, 0);
        let sku = [Step::Key("cart".into()), Step::Parse, Step::Key("skus".into()), Step::Parse, Step::Index(0)];
        assert_eq!(n[5].at, At::Inner(sku.to_vec()));
        let root = json_of(&set, 0, 1).unwrap();
        assert_eq!(value_at(&root, &sku), Some(serde_json::json!("A-1")));
        assert_eq!(value_at(&root, &[Step::Key("customer".into()), Step::Parse]), None);
    }

    /// A text column's value that is an object or an array of JSON opens as one, its path
    /// starting with the text's own JSON.
    #[test]
    fn json_in_a_text_column_opens_too() {
        let set = |text: &str| {
            let mut set = ResultSet::new(vec![Column::new("doc", "nvarchar", ColumnKind::Text)]);
            let mut b = ChunkBuilder::new(1);
            b.push_text(text);
            b.end_row();
            set.push(b.take().unwrap());
            set
        };
        let doc = set(r#" {"a":{"b":1}}"#);
        let n = nodes(&doc, 0);
        let lines: Vec<(u16, &str)> = n.iter().map(|n| (n.line.depth, n.line.name.as_str())).collect();
        assert_eq!(lines, [(0, "doc"), (1, "a"), (2, "b")]);
        let b = [Step::Parse, Step::Key("a".into()), Step::Key("b".into())];
        assert_eq!(n[2].at, At::Inner(b.to_vec()));
        assert_eq!(value_at(&json_of(&doc, 0, 0).unwrap(), &b), Some(serde_json::json!(1)));
        assert_eq!(nodes(&set("{not json"), 0).len(), 1);
        assert_eq!(nodes(&set("plain text"), 0).len(), 1);
    }

    #[test]
    fn what_is_too_much_to_show_is_left_out_saying_so() {
        let many = format!("[{}]", (0..MAX_MEMBERS + 5).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
        let n = nodes(&result(&many), 0);
        assert_eq!(n.len(), 2 + MAX_MEMBERS + 1);
        let last = n.last().unwrap();
        assert_eq!((last.line.name.as_str(), last.line.value.as_str(), &last.at), ("…", "5 more", &At::More));
        assert_eq!(nodes(&result("not json"), 0).len(), 2, "text that is no JSON is the column's value only");
        let big = format!("{{\"a\":\"{}\"}}", "x".repeat(MAX_JSON));
        assert_eq!(nodes(&result(&big), 0).len(), 2, "too long to read here");
        let long = format!("{{\"a\":\"{}\"}}", "y".repeat(2 * CELL_BYTES));
        assert_eq!(nodes(&result(&long), 0)[2].line.value.len(), CELL_BYTES, "a long string cut as a cell's");
    }
}
