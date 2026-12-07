//! The texts by which the history is asked whether it holds a tab's text, and the hash they go
//! by. A run is kept whole, and also by its pieces (the statements and the comments between
//! them) and its parts ([`kept_parts`]). The tab keeps the hashes of its own runs, and the
//! history file the hashes of every run it holds, so that the question has no limit of entries
//! or connections: closing an untitled tab asks unless the hashes cover all of its text.

use std::hash::Hasher;
use std::ops::Range;

use siphasher::sip::SipHasher13;

use super::Dialect;
use super::Script;

/// The fixed key of [`text_hash`]. It need not be secret: the history file holds the texts
/// themselves, and their hashes tell nothing the texts do not. A statement the history masked
/// is hashed as it is kept, masked, never as it was typed.
const KEY: (u64, u64) = (0x6379_6c6f_6164_6231, 0x6b65_7074_2d74_6578);

/// The hash a kept text goes by, without the white space around it: SipHash-1-3 with a fixed
/// key, the same in every process and every build, so that the hashes one run of the app wrote
/// into the history file are found by the next. Two different texts alike in it are less likely
/// than one in 10^9 among the hundreds of thousands a history holds.
pub fn text_hash(s: &str) -> u64 {
    let mut h = SipHasher13::new_with_keys(KEY.0, KEY.1);
    h.write(s.trim().as_bytes());
    h.finish()
}

/// The parts of `script`'s text that the history may hold apart from the pieces they are in, in
/// order: each statement from its first word to its last, without the comments on the lines
/// before it (in SQL Server each T-SQL statement, and a piece may hold several), and each
/// comment outside the statements. A piece that selections cut (a comment that heads the next
/// statement on the line before it), or T-SQL statements that ran one at a time, are in the
/// history part by part.
pub fn kept_parts(script: &Script) -> Vec<Range<usize>> {
    let statements: Vec<Range<usize>> = script.statements().filter_map(|s| Some(s.tokens().first()?.start..s.tokens().last()?.end)).collect();
    let mut out = Vec::with_capacity(statements.len());
    let mut next = statements.iter().peekable();
    for t in script.tokens().iter().filter(|t| t.kind.is_comment()) {
        while let Some(s) = next.next_if(|s| s.end <= t.start) {
            out.push(s.clone());
        }
        // A comment inside a statement is a part of that one.
        if !next.peek().is_some_and(|s| s.start <= t.start) {
            out.push(t.start..t.end);
        }
    }
    out.extend(next.cloned());
    out
}

/// The texts of `script` that a run of it keeps: the whole of it, each of its pieces and each
/// of its parts. A piece is kept as it is sent, and also with what else it holds but its
/// terminator: in MySQL a client command after the statement's last word (`SELECT 1 \u shop`)
/// lies outside what the statement sends, but it is text of the run all the same.
pub fn kept_ranges(script: &Script) -> Vec<Range<usize>> {
    let pieces = script.pieces().iter().flat_map(|p| {
        let span = p.range.start..p.terminator.as_ref().map_or(p.range.end, |t| t.start);
        [p.sql.clone(), span]
    });
    std::iter::once(0..script.src().len()).chain(pieces).chain(kept_parts(script)).collect()
}

/// The hashes of the texts that a run of `sql`, cut as `dialect` cuts it, keeps
/// ([`kept_ranges`]), each once and none of white space alone: what the history file holds of a
/// run besides its text.
pub fn kept_hashes(dialect: Dialect, sql: &str) -> Vec<u64> {
    let script = Script::new(dialect, sql);
    let mut out: Vec<u64> = kept_ranges(&script).into_iter().filter(|r| !sql[r.clone()].trim().is_empty()).map(|r| text_hash(&sql[r])).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash is fixed: the history file keeps it from one build to the next. The white space
    /// around a text does not count.
    #[test]
    fn the_hash_is_the_same_in_every_build() {
        assert_eq!(text_hash("SELECT 1"), text_hash("  SELECT 1\n"));
        assert_ne!(text_hash("SELECT 1"), text_hash("SELECT 2"));
        assert_eq!(text_hash("SELECT 1"), 0x871e_881b_654b_fcb8, "{:#x}", text_hash("SELECT 1"));
    }

    /// A run keeps the whole of it, its statements, and the comments outside them.
    #[test]
    fn a_run_keeps_its_pieces_and_parts() {
        let sql = "-- first\nSELECT 1;\n\nSELECT 2 -- two\n;";
        let hashes = kept_hashes(Dialect::Postgres, sql);
        for text in [sql, "-- first", "SELECT 1", "SELECT 2 -- two"] {
            assert!(hashes.contains(&text_hash(text)), "{text:?}");
        }
        assert!(!hashes.contains(&text_hash("SELECT 3")));
        assert!(kept_hashes(Dialect::Postgres, "  \n").is_empty());
    }
}
