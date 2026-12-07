//! A value kept with what it was made for, so it is made again only when that changes: the
//! chart's layout, its reduction, its picture and the other things it keeps between frames.
//! Each says what it is made for as a key of its own, and counts how often it was made, which
//! the tests read to see that a frame did no more work than it should.

use std::ops::Deref;

/// A value and the key it was made for; read as the value (it derefs to it).
#[derive(Clone, Debug)]
pub(super) struct Memo<K, V> {
    key: Option<K>,
    value: V,
    made: u64,
}

impl<K, V: Default> Default for Memo<K, V> {
    fn default() -> Self {
        Memo::new(V::default())
    }
}

impl<K, V> Memo<K, V> {
    /// `value`, made for nothing yet: the first ask makes it.
    pub fn new(value: V) -> Self {
        Memo { key: None, value, made: 0 }
    }

    /// Keeps `value` as made for `key`, and counts it.
    pub fn set(&mut self, key: K, value: V) {
        self.key = Some(key);
        self.value = value;
        self.made += 1;
    }

    /// Forgets what the value was made for: the next ask makes it again, whatever its key.
    pub fn forget(&mut self) {
        self.key = None;
    }

    /// Whether the value was made at all.
    pub fn is_made(&self) -> bool {
        self.key.is_some()
    }

    /// The key the value was made for, if it was made.
    pub fn key(&self) -> Option<&K> {
        self.key.as_ref()
    }

    /// How many times the value was made.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// The value to change in place, keeping its key: a part of it drawn again, or its buffer
    /// taken to make the next value in.
    pub fn value_mut(&mut self) -> &mut V {
        &mut self.value
    }
}

impl<K: PartialEq, V> Memo<K, V> {
    /// Whether the value was made for `key`: false makes it again.
    pub fn is_for(&self, key: &K) -> bool {
        self.key.as_ref() == Some(key)
    }
}

impl<K, V> Deref for Memo<K, V> {
    type Target = V;

    fn deref(&self) -> &V {
        &self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value is for the key it was set with alone; forgotten, it is for none; each value set
    /// is counted, and one changed in place keeps its key.
    #[test]
    fn a_memo_knows_what_its_value_was_made_for() {
        let mut m: Memo<(u64, u64), Vec<u32>> = Memo::default();
        assert!(!m.is_made() && !m.is_for(&(1, 1)) && m.key().is_none());
        m.set((1, 1), vec![1]);
        assert!(m.is_for(&(1, 1)) && !m.is_for(&(1, 2)) && m.key() == Some(&(1, 1)));
        assert_eq!(*m, vec![1]);
        m.set((1, 2), vec![2]);
        assert_eq!((m.len(), m[0], m.made()), (1, 2, 2));
        m.forget();
        assert!(!m.is_for(&(1, 2)) && !m.is_made());
        m.value_mut().push(3);
        m.set((1, 2), vec![3]);
        assert_eq!((m[0], m.made()), (3, 3));
        m.value_mut().push(4);
        assert!(m.is_for(&(1, 2)));
        assert_eq!(*m, vec![3, 4]);
    }
}
