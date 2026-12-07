//! The texts by which the history is asked whether it holds a KQL tab's text: the KQL
//! counterpart of [`crate::sql::kept_hashes`]. A run of KQL sends whole blocks, so a run is kept
//! whole and by each of its blocks, under the same hash as SQL's ([`crate::sql::text_hash`]).

use std::ops::Range;

use super::blocks::blocks;
use crate::sql::text_hash;

/// The texts of `text` that a run of it keeps: the whole of it and each of its blocks, comment
/// blocks included.
pub fn kept_ranges(text: &str) -> Vec<Range<usize>> {
    std::iter::once(0..text.len()).chain(blocks(text)).collect()
}

/// The hashes of the texts that a run of `text` keeps ([`kept_ranges`]), each once and none of
/// white space alone: what the history file holds of a run besides its text.
pub fn kept_hashes(text: &str) -> Vec<u64> {
    let mut out: Vec<u64> = kept_ranges(text).into_iter().filter(|r| !text[r.clone()].trim().is_empty()).map(|r| text_hash(&text[r])).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run keeps the whole of it and each block; the white space around a text does not
    /// count.
    #[test]
    fn a_run_keeps_its_blocks() {
        let text = "// failed\nrequests | where success == false\n\ntraces\n| take 5\n";
        let hashes = kept_hashes(text);
        for t in [text, "// failed\nrequests | where success == false", "traces\n| take 5"] {
            assert!(hashes.contains(&text_hash(t)), "{t:?}");
        }
        assert_eq!(hashes.len(), 3);
        assert!(!hashes.contains(&text_hash("traces")));
        assert!(kept_hashes(" \n\n").is_empty());
        assert_eq!(kept_hashes("T | take 1"), [text_hash("T | take 1")], "one block is the whole text");
    }
}
