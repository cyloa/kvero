//! The keys of the `dynamic` columns in the results of each KQL connection, which completion
//! offers after `customDimensions.` ([`KeyIndex`]). Each result is read once it has loaded, on a
//! thread of its own, so neither the run nor typing waits for it: the JSON of its first rows as
//! the row details read it ([`json_of`]), counted into a sample that joins its connection's
//! index; a keystroke then costs a lookup. Results of any tab of the connection count, those of
//! MCP tabs too, for the whole session. The keys are names out of the user's data: they stay in
//! memory, are never written anywhere, and no MCP tool hands them out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kvero_core::driver::ColumnKind;
use kvero_core::kql::keys::MAX_ROWS;
use kvero_core::kql::{KeyIndex, KeySample};
use kvero_core::result::ResultSet;

use crate::results::details::json_of;

/// The key index of each connection, by its id (see the module).
#[derive(Clone, Default)]
pub struct DynamicKeys {
    indexes: Arc<Mutex<Indexes>>,
    /// Held by the merge under way, so that merges of the same connection's results come one
    /// after the other; the indexes are locked only to read or put one.
    merging: Arc<Mutex<()>>,
}

#[derive(Default)]
struct Indexes {
    /// An index is replaced whole by a merge, never changed in place: a lookup takes the one
    /// there is and lets the lock go before it ranks anything.
    by_connection: HashMap<String, Arc<KeyIndex>>,
    /// Per connection results were read for, how often its keys were forgotten
    /// ([`DynamicKeys::keep`]): a read under way when they were is of the target before, and
    /// does not join the index.
    forgotten: HashMap<String, u64>,
}

impl DynamicKeys {
    /// Reads the keys of `set`, a result of `connection` that has loaded, into the connection's
    /// index: on a thread of its own, or here when no thread can be made. A result without a
    /// `dynamic` column costs nothing.
    pub fn learn(&self, connection: &str, set: &ResultSet) {
        if !set.columns().iter().any(|c| c.kind == ColumnKind::Json) {
            return;
        }
        let generation = *self.lock().forgotten.entry(connection.to_string()).or_default();
        let job = move |keys: DynamicKeys, connection: String, set: ResultSet| {
            let sample = sample(&set);
            if !sample.is_empty() {
                keys.merge(&connection, generation, sample);
            }
        };
        let (keys, conn, rows) = (self.clone(), connection.to_string(), set.clone());
        let spawned = std::thread::Builder::new().name("kvero-keys".into()).spawn(move || job(keys, conn, rows));
        if spawned.is_err() {
            job(self.clone(), connection.to_string(), set.clone());
        }
    }

    /// Merges `sample` into a copy of `connection`'s index, which takes the index's place,
    /// unless the connection's keys were forgotten since its result was read (`generation`).
    fn merge(&self, connection: &str, generation: u64, sample: KeySample) {
        let _one = self.merging.lock().unwrap_or_else(PoisonError::into_inner);
        let current = |all: &Indexes| all.forgotten.get(connection) == Some(&generation);
        let base = {
            let all = self.lock();
            if !current(&all) {
                return;
            }
            all.by_connection.get(connection).cloned()
        };
        let mut next = base.map(|b| KeyIndex::clone(&b)).unwrap_or_default();
        next.merge(sample);
        let mut all = self.lock();
        if current(&all) {
            all.by_connection.insert(connection.to_string(), Arc::new(next));
        }
    }

    /// `f` of the index of `connection`, empty when none of its results showed a key. It does
    /// not wait for a merge under way.
    pub fn with<R>(&self, connection: &str, f: impl FnOnce(&KeyIndex) -> R) -> R {
        let index = self.lock().by_connection.get(connection).cloned();
        match index {
            Some(index) => f(&index),
            None => f(&KeyIndex::default()),
        }
    }

    /// Keeps the keys of the connections that `stay` where they were, and forgets the others':
    /// they reach another target now, or are gone. A result of theirs still being read does
    /// not join.
    pub fn keep(&self, stays: impl Fn(&str) -> bool) {
        let mut all = self.lock();
        all.by_connection.retain(|id, _| stays(id));
        for (id, generation) in &mut all.forgotten {
            if !stays(id) {
                *generation += 1;
            }
        }
    }

    /// The indexes. A lock is held only to read or put an index, which cannot panic part way.
    fn lock(&self) -> MutexGuard<'_, Indexes> {
        self.indexes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The keys of the `dynamic` columns of `set`'s first [`MAX_ROWS`] rows. A value too long for
/// the row details is left out here too.
fn sample(set: &ResultSet) -> KeySample {
    let mut out = KeySample::default();
    let dynamic: Vec<(usize, &str)> = set.columns().iter().enumerate().filter(|(_, c)| c.kind == ColumnKind::Json).map(|(i, c)| (i, c.name.as_str())).collect();
    for row in 0..set.rows().min(MAX_ROWS) {
        for &(col, name) in &dynamic {
            if let Some(value) = json_of(set, row, col) {
                out.add(name, &value);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use kvero_core::driver::Column;
    use kvero_core::result::ChunkBuilder;

    use super::*;

    /// A result of a `dynamic` column `d` and a string column `s`, the same text in both.
    fn result(cells: &[&str]) -> ResultSet {
        let mut set = ResultSet::new(vec![Column::new("d", "dynamic", ColumnKind::Json), Column::new("s", "string", ColumnKind::Text)]);
        let mut b = ChunkBuilder::new(2);
        for c in cells {
            b.push_text(c);
            b.push_text(c);
            b.end_row();
            if b.is_full() {
                set.push(b.take().unwrap());
            }
        }
        if let Some(chunk) = b.take() {
            set.push(chunk);
        }
        set
    }

    fn keys_of(set: &ResultSet, column: &str) -> Vec<String> {
        let mut index = KeyIndex::default();
        index.merge(sample(set));
        index.keys(column, &[]).to_vec()
    }

    /// Only the `dynamic` columns are read, of the first MAX_ROWS rows: the row after them is
    /// not.
    #[test]
    fn the_first_rows_of_the_dynamic_columns() {
        let mut cells = vec![r#"{"early": 1}"#; MAX_ROWS as usize];
        cells.push(r#"{"late": 1}"#);
        let set = result(&cells);
        assert_eq!(keys_of(&set, "d"), ["early"]);
        assert!(keys_of(&set, "s").is_empty());
    }

    /// A result's keys join its connection's once the thread has read them; another
    /// connection's are its own, and a move of the profiles forgets them.
    #[test]
    fn results_join_their_connections_keys() {
        let keys = DynamicKeys::default();
        keys.learn("a", &result(&[r#"{"Region": "eu"}"#]));
        keys.learn("b", &result(&[r#"{"Other": 1}"#]));
        let start = std::time::Instant::now();
        while keys.with("a", |k| k.keys("d", &[]).is_empty()) || keys.with("b", |k| k.keys("d", &[]).is_empty()) {
            assert!(start.elapsed().as_secs() < 10, "the keys did not come");
            std::thread::yield_now();
        }
        assert_eq!(keys.with("a", |k| k.keys("d", &[]).to_vec()), ["Region"]);
        keys.keep(|id| id == "b");
        assert!(keys.with("a", |k| k.keys("d", &[]).is_empty()));
        assert_eq!(keys.with("b", |k| k.keys("d", &[]).to_vec()), ["Other"]);
    }

    /// A result still being read when its connection's keys are forgotten (the profile was
    /// pointed at another target) does not join; one read after does.
    #[test]
    fn a_read_from_before_a_move_does_not_join() {
        let keys = DynamicKeys::default();
        let generation = *keys.lock().forgotten.entry("a".into()).or_default();
        keys.keep(|_| false);
        keys.merge("a", generation, sample(&result(&[r#"{"Before": 1}"#])));
        assert!(keys.with("a", |k| k.keys("d", &[]).is_empty()), "the target before's");
        let generation = *keys.lock().forgotten.entry("a".into()).or_default();
        keys.merge("a", generation, sample(&result(&[r#"{"After": 1}"#])));
        assert_eq!(keys.with("a", |k| k.keys("d", &[]).to_vec()), ["After"]);
        keys.merge("a", generation, sample(&result(&[r#"{"After": 1, "More": 1}"#])));
        assert_eq!(keys.with("a", |k| k.keys("d", &[]).to_vec()), ["After", "More"], "merged with what was there");
    }
}
