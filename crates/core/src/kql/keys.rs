//! The keys of `dynamic` columns seen in results, for completion after `customDimensions.`
//! (PLAN-APPINSIGHTS section 11): the server has no list of them, but the results already loaded
//! show which keys the objects in a column hold, and how many rows hold each.
//!
//! A result is read once, when it has loaded: the app reads the JSON of its first [`MAX_ROWS`]
//! rows as the row details read it, and counts each row's value into a [`KeySample`], on a
//! thread of its own. The sample then joins its connection's [`KeyIndex`], which ranks the keys
//! of each place there and then, so that a keystroke costs a lookup ([`KeyIndex::keys`]). What
//! is kept is capped, so a large result or a column of odd objects costs bounded time and
//! memory: at most [`MAX_KEYS`] keys at one place and [`MAX_ENTRIES`] in all, [`MAX_DEPTH`]
//! levels below the column. Objects are followed into their objects, never into arrays, nor into
//! a string that holds JSON: that is a string to KQL, whose keys a `.` does not reach.
//!
//! The keys are names out of the user's data: the app keeps them in memory for the session,
//! never writes them anywhere and never gives them to an MCP client.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::driver::Engine;

/// The rows of a result that are read.
pub const MAX_ROWS: u64 = 10_000;
/// The keys kept at one place (a column, or a key's object below it); later ones are left out.
pub const MAX_KEYS: usize = 2_000;
/// How deep keys are kept: the column's own keys are at depth 1, `customDimensions.a.`'s at 2.
pub const MAX_DEPTH: usize = 4;
/// The keys kept in a whole sample or index, every place counted.
pub const MAX_ENTRIES: usize = 100_000;

/// The keys counted in the values of one result's `dynamic` columns, by the column's name, not
/// yet ranked: what [`KeyIndex::merge`] takes.
#[derive(Clone, Debug, Default)]
pub struct KeySample {
    columns: HashMap<String, Node>,
    entries: usize,
}

/// The keys of `dynamic` columns by the column's name, ranked by the rows that hold them (see
/// the module).
#[derive(Clone, Debug, Default)]
pub struct KeyIndex {
    columns: HashMap<String, Node>,
    entries: usize,
}

/// The keys at one place.
#[derive(Clone, Debug, Default)]
struct Node {
    keys: HashMap<String, Entry>,
    /// The keys, most rows first and then by name, in an index: made when keys come in, so a
    /// lookup does not sort.
    ranked: Vec<String>,
}

/// One key: in how many rows, and the keys of the objects it holds.
#[derive(Clone, Debug, Default)]
struct Entry {
    rows: u64,
    below: Node,
}

impl KeySample {
    /// Counts the keys of `value`, one row's value of the `dynamic` column `column`, if it is
    /// an object; any other value has none.
    pub fn add(&mut self, column: &str, value: &Value) {
        let Value::Object(object) = value else { return };
        if !self.columns.contains_key(column) {
            self.columns.insert(column.to_string(), Node::default());
        }
        let node = self.columns.get_mut(column).expect("inserted above");
        count(node, object, 1, &mut self.entries);
    }

    /// Whether no key was counted.
    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }
}

impl KeyIndex {
    /// Adds what `sample` counted: the rows of a key add up, and a key the index does not have
    /// yet comes in while the caps leave room for it. The keys are ranked again.
    pub fn merge(&mut self, sample: KeySample) {
        for (name, node) in sample.columns {
            let into = self.columns.entry(name).or_default();
            merge(into, node, &mut self.entries);
        }
        for node in self.columns.values_mut() {
            rank(node);
        }
    }

    /// The keys seen at `path` below the column `column` (an empty path for the column's own
    /// keys), most rows first.
    pub fn keys(&self, column: &str, path: &[String]) -> &[String] {
        let Some(mut node) = self.columns.get(column) else { return &[] };
        for key in path {
            match node.keys.get(key) {
                Some(e) => node = &e.below,
                None => return &[],
            }
        }
        &node.ranked
    }
}

/// Counts the keys of `object`, at depth `depth`, into `node`, and goes on into the objects
/// they hold.
fn count(node: &mut Node, object: &Map<String, Value>, depth: usize, entries: &mut usize) {
    for (key, value) in object {
        let Some(entry) = entry(node, key, entries) else { continue };
        entry.rows += 1;
        if let Value::Object(inner) = value
            && depth < MAX_DEPTH
        {
            count(&mut entry.below, inner, depth + 1, entries);
        }
    }
}

/// The entry of `key` at `node`, made when the caps leave room for it.
fn entry<'n>(node: &'n mut Node, key: &str, entries: &mut usize) -> Option<&'n mut Entry> {
    if !node.keys.contains_key(key) {
        if node.keys.len() >= MAX_KEYS || *entries >= MAX_ENTRIES {
            return None;
        }
        *entries += 1;
        node.keys.insert(key.to_string(), Entry::default());
    }
    node.keys.get_mut(key)
}

fn merge(into: &mut Node, from: Node, entries: &mut usize) {
    for (key, e) in from.keys {
        let Some(to) = entry(into, &key, entries) else { continue };
        to.rows += e.rows;
        merge(&mut to.below, e.below, entries);
    }
}

fn rank(node: &mut Node) {
    let mut ranked: Vec<(&String, u64)> = node.keys.iter().map(|(k, e)| (k, e.rows)).collect();
    ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    node.ranked = ranked.into_iter().map(|(k, _)| k.clone()).collect();
    for e in node.keys.values_mut() {
        rank(&mut e.below);
    }
}

/// What completing `key` after a `.` or `['` inserts in their place: `.key` for a name KQL
/// reads as it is, else `['key']` with the key escaped as a KQL string.
pub fn key_insert(key: &str) -> String {
    let quoted = Engine::AzureLogs.quote_ident(key);
    if quoted == key { format!(".{key}") } else { quoted.into_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The index of the values of the column `d`, one row each.
    fn indexed(rows: &[&str]) -> KeyIndex {
        let mut sample = KeySample::default();
        for r in rows {
            sample.add("d", &serde_json::from_str(r).unwrap());
        }
        let mut index = KeyIndex::default();
        index.merge(sample);
        index
    }

    fn keys(index: &KeyIndex, column: &str, path: &[&str]) -> Vec<String> {
        let path: Vec<String> = path.iter().map(|s| s.to_string()).collect();
        index.keys(column, &path).to_vec()
    }

    #[test]
    fn keys_rank_by_the_rows_that_hold_them() {
        let mut index = indexed(&[r#"{"b": 1, "a": 2, "c": {"x": 1}}"#, r#"{"c": {"y": 1, "x": 2}, "b": "two"}"#, r#"{"c": 3}"#, "[1, 2]", r#""text""#, "5"]);
        assert_eq!(keys(&index, "d", &[]), ["c", "b", "a"]);
        assert_eq!(keys(&index, "d", &["c"]), ["x", "y"]);
        assert!(keys(&index, "d", &["a"]).is_empty());
        assert!(keys(&index, "d", &["nope"]).is_empty());
        assert!(keys(&index, "other", &[]).is_empty());

        // Results add up: `a` is in more rows than `b` now.
        let mut more = KeySample::default();
        for _ in 0..2 {
            more.add("d", &serde_json::json!({"a": 1}));
        }
        index.merge(more);
        assert_eq!(keys(&index, "d", &[]), ["a", "c", "b"]);
    }

    #[test]
    fn objects_are_followed_but_not_strings_that_hold_json_nor_arrays() {
        let index = indexed(&[r#"{"props": "{\"inner\": 1}", "list": [{"x": 1}], "obj": {"inner": {"deep": 1}}}"#]);
        assert_eq!(keys(&index, "d", &[]), ["list", "obj", "props"]);
        assert!(keys(&index, "d", &["props"]).is_empty());
        assert!(keys(&index, "d", &["list"]).is_empty());
        assert_eq!(keys(&index, "d", &["obj"]), ["inner"]);
        assert_eq!(keys(&index, "d", &["obj", "inner"]), ["deep"]);
        // A string of JSON as the value itself is a string too.
        let mut sample = KeySample::default();
        sample.add("d", &serde_json::json!("{\"a\": 1}"));
        assert!(sample.is_empty());
    }

    #[test]
    fn the_caps_hold() {
        // Depth: the fourth level is kept, the fifth not.
        let index = indexed(&[r#"{"a": {"b": {"c": {"d": {"e": 1}}}}}"#]);
        assert_eq!(keys(&index, "d", &["a", "b", "c"]), ["d"]);
        assert!(keys(&index, "d", &["a", "b", "c", "d"]).is_empty());

        // Keys at one place, in a sample and in a merge.
        let wide: String = format!("{{{}}}", (0..MAX_KEYS + 5).map(|i| format!("\"k{i:05}\": 1")).collect::<Vec<_>>().join(","));
        let mut index = indexed(&[&wide]);
        assert_eq!(index.keys("d", &[]).len(), MAX_KEYS);
        let mut late = KeySample::default();
        late.add("d", &serde_json::json!({"late": 1}));
        index.merge(late);
        assert_eq!(index.keys("d", &[]).len(), MAX_KEYS);
        assert!(!index.keys("d", &[]).iter().any(|k| k == "late"));

        // Keys in all: past MAX_ENTRIES no place takes a new one.
        let mut sample = KeySample::default();
        for i in 0..MAX_ENTRIES / MAX_KEYS + 1 {
            let object: Map<String, Value> = (0..MAX_KEYS).map(|k| (format!("k{k}"), Value::from(1))).collect();
            sample.add(&format!("c{i}"), &Value::Object(object));
        }
        let mut index = KeyIndex::default();
        index.merge(sample);
        assert_eq!(index.entries, MAX_ENTRIES);
        assert!(index.keys(&format!("c{}", MAX_ENTRIES / MAX_KEYS), &[]).is_empty());
    }

    #[test]
    fn a_plain_key_goes_after_a_dot_any_other_in_brackets() {
        assert_eq!(key_insert("region"), ".region");
        assert_eq!(key_insert("_id2"), "._id2");
        assert_eq!(key_insert("Request-Id"), "['Request-Id']");
        assert_eq!(key_insert("two words"), "['two words']");
        assert_eq!(key_insert("1st"), "['1st']");
        assert_eq!(key_insert("it's"), r"['it\'s']");
        assert_eq!(key_insert(r"a\b"), r"['a\\b']");
        // KQL's own words go in brackets.
        assert_eq!(key_insert("where"), "['where']");
    }
}
