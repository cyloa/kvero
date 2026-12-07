//! What the accent and case levels of a text comparison compare ([`super::compare_text`]), once
//! the letters are equal: a key of each text, compared element by element, so that the order
//! stays a total one.
//!
//! The servers weigh each letter at each level and compare those weights left to right: at the
//! second level a letter weighs the same as any other and each of its accents adds a weight
//! after it, at the third its case. So `еж` sorts before `ёж`, `её` before `ёе` and `eá` before
//! `éa` (checked on MySQL 8.4, MariaDB 11 and SQL Server 2022, under `_as_ci`, `_CI_AS`,
//! `Cyrillic_General_CI_AS` and `Greek_CI_AS`). The accents weigh as in the family's
//! accent-sensitive collation (`é` before `è`, [`alphabet::accent`]). A letter with two accents
//! weighs both, one after the other; SQL Server adds them up instead (`ǖ` and `ṻ` are equal
//! there), which Local does not copy.

use super::{alphabet, base_letter, is_accent, is_point};
use crate::driver::{Alphabet, Forms};

/// The weight of a letter at the accent level, below every accent's ([`alphabet::accent`]).
const LETTER: u32 = 0;

/// Above every accent: what tells a letter apart that the letter level reads as another (`ø` as
/// `o`, `ł` as `l`, `ß` as `ss`, SQL Server's IPA letters as their basic letter), and a letter
/// taken for two where accents tell it from them (Unicode's `æ` after `ae`, `áe` and `äe`, as
/// MySQL's `utf8mb4_0900_as_ci` has it). The letter's code point is added to it.
const OTHER: u32 = 0x11_0000;

/// The accent level's key of `s`, folded with its accents apart and in lower case
/// ([`super::Accents::Apart`]): a [`LETTER`] for each letter the letter level compares, each
/// followed by the weights of its accents, so that accents meet the accents of the letter in
/// the same place. A letter `alphabet` takes for two is two letters; where it is two others with
/// accents (SQL Server's `ǆ` is `dž`) it has theirs. An accent written after it goes with the
/// second, as on both servers (`ȸ` with an acute is `db` with one).
pub(super) fn accents(s: &str, alphabet: Alphabet, forms: Forms) -> Vec<u32> {
    let mut key = Vec::with_capacity(s.len() + 2);
    for c in s.chars() {
        if is_mark(c, forms) {
            key.extend(alphabet::accent(alphabet, c));
            continue;
        }
        match alphabet::expansion(alphabet, c) {
            Some((Some(letters), _)) => {
                for letter in letters {
                    key.push(LETTER);
                    unicode_normalization::char::decompose_canonical(letter, |d| {
                        if is_mark(d, forms) {
                            key.extend(alphabet::accent(alphabet, d));
                        }
                    });
                }
            }
            Some((None, _)) => key.extend([LETTER, OTHER + u32::from(c), LETTER]),
            None => {
                key.push(LETTER);
                if !c.is_ascii() && (base_letter(c) != c || c == 'ß' || alphabet::is_another_letter(alphabet, c)) {
                    key.push(OTHER + u32::from(c));
                }
            }
        }
    }
    key
}

/// The case level's key of `s`, folded with its accents as the level before had them but not
/// lower-cased: for each letter 0 if it is small and 2 if it is a capital, in the place of each
/// of the two letters a letter taken for two stands for (SQL Server's `Æ` is `AE`), and 1 more
/// for one the case-sensitive collation still tells from those (`ȸ` after `db`).
/// Accents have no case and are left out: the accent level found them in the same places.
pub(super) fn case(s: &str, alphabet: Alphabet, forms: Forms) -> Vec<u8> {
    let mut key = Vec::with_capacity(s.len());
    for c in s.chars() {
        if is_mark(c, forms) {
            continue;
        }
        let upper = if c.is_uppercase() { 2 } else { 0 };
        let mut lower = c.to_lowercase();
        let expanded = match (lower.next(), lower.next()) {
            (Some(l), None) if !c.is_ascii() => alphabet::expansion(alphabet, l),
            _ => None,
        };
        match expanded {
            Some((_, apart)) => key.extend([upper + u8::from(apart); 2]),
            None => key.push(upper),
        }
    }
    key
}

/// Whether `c` is an accent where accents count: a combining mark of [`is_accent`], and with
/// [`Forms::Compatible`] Hebrew's points and Arabic's vowel marks ([`is_point`]). It is the
/// mark [`super::Accents::Strip`] drops.
fn is_mark(c: char, forms: Forms) -> bool {
    is_accent(c) || (forms == Forms::Compatible && is_point(c))
}
