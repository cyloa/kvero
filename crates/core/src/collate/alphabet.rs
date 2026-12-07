//! The order of the letters once case and accents are set aside ([`Alphabet`]), for the text
//! rules that ignore one of them.
//!
//! After folding, Local would order letters by code point. That is each script's basic alphabet,
//! but not where the other letters go: the servers put Ukrainian `і` right after `и`, `ŋ` after
//! `n`, where by code point they come after every basic letter of their script, and they take
//! some letters for two (`æ` is `ae`, `œ` is `oe`, and in SQL Server's `þ` is `th`). Each table
//! lists such letters with the letter they sort after or with, and the letters taken for two
//! with their two, as the server answered (`letters.tsv` and `expansions.tsv`, made by `make.sh`
//! from throwaway containers of MySQL 8.4, MariaDB 11 and SQL Server 2022; the tables are made
//! from them by `make.py`): one for Unicode's collation algorithm (MySQL's `utf8mb4_0900_ai_ci`,
//! shared by its other collations of the algorithm and MariaDB's), one each for its versions
//! 4.0.0 and 5.2.0 (`utf8mb4_unicode_ci`, `utf8mb4_unicode_520_ci`), one for SQL Server
//! (`Latin1_General_100_CI_AI`, shared by its other collations), one for MySQL's
//! `utf8mb4_general_ci`. Every other character keeps its code point. The accents weigh in the
//! order of the family's accent-sensitive collation (`marks.tsv`, `marks.rs`), for the accent
//! level ([`accent`]).

use std::cmp::Ordering;

use crate::driver::Alphabet;

mod general;
mod marks;
mod uca;
mod uca400;
mod uca520;
mod windows;

/// A letter taken for two: its two letters; the two it is once accents count, or `None` where
/// accents tell it from them (Unicode's `æ` sorts after `ae` with any accents); and whether case
/// still tells it from those (`ȸ` after `db`).
type Expansion = (char, [char; 2], Option<[char; 2]>, bool);

/// One family's tables.
struct Table {
    letters: &'static [(char, char, u8)],
    expansions: &'static [Expansion],
    marks: &'static [(char, u8)],
}

fn table(alphabet: Alphabet) -> Option<Table> {
    match alphabet {
        Alphabet::CodePoint => None,
        Alphabet::Unicode => Some(Table { letters: uca::LETTERS, expansions: uca::EXPANSIONS, marks: marks::UCA }),
        // The older versions have no collation that keeps accents apart.
        Alphabet::Unicode400 => Some(Table { letters: uca400::LETTERS, expansions: uca400::EXPANSIONS, marks: &[] }),
        Alphabet::Unicode520 => Some(Table { letters: uca520::LETTERS, expansions: uca520::EXPANSIONS, marks: &[] }),
        Alphabet::Windows => Some(Table { letters: windows::LETTERS, expansions: windows::EXPANSIONS, marks: marks::WINDOWS }),
        Alphabet::General => Some(Table { letters: general::LETTERS, expansions: general::EXPANSIONS, marks: &[] }),
    }
}

/// Compares two texts that Local has folded (no case, no accents) by the letters' order under
/// `alphabet`, a letter taken for two as its two. The part both start with is skipped byte for
/// byte, so ASCII text and text that differs late costs no lookups.
pub(super) fn compare(alphabet: Alphabet, a: &str, b: &str) -> Ordering {
    let Some(table) = table(alphabet) else { return a.cmp(b) };
    let mut same = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(same) {
        same -= 1;
    }
    let (a, b) = (&a[same..], &b[same..]);
    let weights_of = |c: char| {
        let (first, second) = weights(&table, c);
        std::iter::once(first).chain(second)
    };
    a.chars().flat_map(weights_of).cmp(b.chars().flat_map(weights_of))
}

/// What `c` sorts by: its weight ([`weight`]), or the weights of the two letters the table takes
/// it for.
fn weights(table: &Table, c: char) -> (u32, Option<u32>) {
    if c.is_ascii() {
        return (u32::from(c) << 8, None);
    }
    if let Some(w) = placed(table.letters, c) {
        return (w, None);
    }
    match table.expansions.binary_search_by_key(&c, |e| e.0) {
        Ok(i) => {
            let [x, y] = table.expansions[i].1;
            (weight(table.letters, x), Some(weight(table.letters, y)))
        }
        Err(_) => (u32::from(c) << 8, None),
    }
}

/// Where `c` sorts: its code point, shifted to leave room after each for the letters the table
/// puts there (`і` after `и` is `и`'s weight and 2), or the weight of the letter it is taken for.
fn weight(letters: &[(char, char, u8)], c: char) -> u32 {
    if c.is_ascii() {
        return u32::from(c) << 8;
    }
    placed(letters, c).unwrap_or(u32::from(c) << 8)
}

/// The weight the table gives `c`, if it places it.
fn placed(letters: &[(char, char, u8)], c: char) -> Option<u32> {
    let i = letters.binary_search_by_key(&c, |&(letter, _, _)| letter).ok()?;
    Some(u32::from(letters[i].1) << 8 | u32::from(letters[i].2))
}

/// How `alphabet` takes `c` for two letters, if it does: the two it is once accents count (or
/// `None` where accents tell it from them), and whether case still tells it from those. For the
/// accent and case levels, which compare `c` as its two letters then.
pub(super) fn expansion(alphabet: Alphabet, c: char) -> Option<(Option<[char; 2]>, bool)> {
    let table = table(alphabet)?;
    let i = table.expansions.binary_search_by_key(&c, |e| e.0).ok()?;
    let (_, _, accented, apart) = table.expansions[i];
    Some((accented, apart))
}

/// Whether `alphabet` takes `c` for another letter (SQL Server's IPA letters, `ŉ` for `n`):
/// the accent level then tells them apart, as it does `ø` from `o`.
pub(super) fn is_another_letter(alphabet: Alphabet, c: char) -> bool {
    let Some(table) = table(alphabet) else { return false };
    table.letters.binary_search_by_key(&c, |&(letter, _, _)| letter).is_ok_and(|i| table.letters[i].2 == 0)
}

/// What the accent `mark` weighs after its letter under `alphabet`: its weight in the order of
/// the family's accent-sensitive collation (`é` before `è`), `None` where that ignores it, and
/// above those by its code point where the table has no weight for it (by code point, and
/// Hebrew's points and Arabic's vowel marks).
pub(super) fn accent(alphabet: Alphabet, mark: char) -> Option<u32> {
    let by_code_point = Some(0x100 + u32::from(mark));
    let Some(table) = table(alphabet) else { return by_code_point };
    match table.marks.binary_search_by_key(&mark, |&(m, _)| m) {
        Ok(i) if table.marks[i].1 == 0 => None,
        Ok(i) => Some(u32::from(table.marks[i].1)),
        Err(_) => by_code_point,
    }
}

#[cfg(test)]
mod tests;
