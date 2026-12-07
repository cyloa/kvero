//! Which script the shaper gives the word a cut falls in. cosmic-text shapes a line a word at
//! a time, a word reaching from one line break opportunity to the next, and harfrust shapes
//! the whole word in the script of its first character that has one of its own (not digits,
//! punctuation or marks of no script). So in `xภาษา…` the Thai is shaped as Latin, with other
//! tone mark glyphs than Thai gets, however far into the word: a piece that starts inside the
//! word must start with a character of the script the word was given, or none was given yet.
//! Where a word starts is known for sure only after spaces, next to ideographs and where the
//! bidi level changes; elsewhere it may start or not, so every script seen since a sure start
//! counts. A word without a sure start for more than [`WORD`] bytes (minified JSON with Thai
//! values, a long list of values without spaces) is cut anyway past that, bearing that its
//! later pieces may draw other mark glyphs than the line shaped whole: shaping a word costs
//! about its length squared, a few milliseconds at 4 KB and seconds at 200 KB, on every key.

use unicode_bidi::Level;
use unicode_linebreak::{BreakClass, break_property};
use unicode_script::{Script, UnicodeScript};

/// The longest stretch since a sure start of a word that is kept from being cut for its
/// script: a piece of that much Thai led by a Latin letter shapes in about 4 ms.
pub(in crate::text) const WORD: usize = 4096;

/// How many bytes of spaces and marks are looked back across, to the character before them,
/// for whether a word starts after the spaces: past that it is taken not to, which only leaves
/// a cut out. It keeps what decides where a word starts within [`super::cuts::REACH`].
const LOOK: usize = 64;

/// The scripts of the characters between the last place a word surely starts and a byte of a
/// line: what the word around that byte may have been given as its script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::text) enum Lead {
    /// None yet: the word gets the script of its first character with one at or after the byte.
    #[default]
    None,
    /// One script.
    One(Script),
    /// More than one: which of them the word has depends on where it starts.
    Mixed,
}

impl Lead {
    /// What it becomes past a character of script `script`.
    fn with(self, script: Option<Script>) -> Lead {
        match (self, script) {
            (lead, None) => lead,
            (Lead::None, Some(s)) => Lead::One(s),
            (Lead::One(t), Some(s)) if t == s => self,
            _ => Lead::Mixed,
        }
    }

    /// Whether a piece of the line that starts at byte `b`, which this is the lead of, is shaped
    /// in the script the line shaped whole gives that byte's word: the word has not been given
    /// one yet, or it starts with a character of that script.
    pub(super) fn carries(self, s: &str, b: usize) -> bool {
        match self {
            Lead::None => true,
            Lead::One(t) => s[b..].chars().next().and_then(script_of) == Some(t),
            Lead::Mixed => false,
        }
    }
}

/// The script harfrust shapes a word in when `c` is its first character with one: none for
/// common characters (digits, punctuation, spaces), inherited ones (most combining marks) and
/// unassigned ones, which it passes over.
fn script_of(c: char) -> Option<Script> {
    if c.is_ascii() {
        return c.is_ascii_alphabetic().then_some(Script::Latin);
    }
    match u16::try_from(c as u32) {
        Ok(cp) => {
            let (index, scripts) = bmp_scripts();
            scripts[index[cp as usize] as usize]
        }
        Err(_) => own_script(c),
    }
}

/// [`script_of`] as `unicode_script` has it, a binary search through its ranges.
fn own_script(c: char) -> Option<Script> {
    match c.script() {
        Script::Common | Script::Inherited | Script::Unknown => None,
        s => Some(s),
    }
}

/// [`script_of`] for every character of the basic multilingual plane, worked out once (a
/// millisecond or two, 64 KB): going along a long line asks it of every character, and the
/// binary search for each cost a tenth of a millisecond a key in Thai. An index into the
/// scripts for each code point.
fn bmp_scripts() -> &'static (Vec<u8>, Vec<Option<Script>>) {
    static TABLE: std::sync::OnceLock<(Vec<u8>, Vec<Option<Script>>)> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut scripts = vec![None];
        let index = (0..=u16::MAX)
            .map(|cp| {
                let script = char::from_u32(cp as u32).and_then(own_script);
                let k = scripts.iter().position(|&s| s == script).unwrap_or_else(|| {
                    scripts.push(script);
                    scripts.len() - 1
                });
                u8::try_from(k).expect("fewer than 256 scripts in the plane")
            })
            .collect();
        (index, scripts)
    })
}

/// A character as the shaper sees it in a long line: control characters are shown as spaces
/// and paragraph separators replaced (see `Text::shape_controls_as_spaces`, `Text::shape_full`).
/// A line's bidi levels are resolved on the same characters (`LineBidi::of`).
pub(super) fn shown(c: char) -> char {
    match c {
        c if c.is_ascii_control() => ' ',
        '\u{85}' => '\u{a0}',
        '\u{2029}' => '\u{2028}',
        c => c,
    }
}

/// Whether the line break rules (UAX #14, as `unicode_linebreak` has them, which cosmic-text
/// splits words by) surely allow a break before byte `x` of the line `s`, so that the word
/// there starts at `x`: at the start; after spaces that a letter, digit, ideograph or mark
/// follows, unless an opening bracket or quote comes before them; between an ideograph or
/// Hangul syllable and a letter, digit or another of them. Anywhere else this says no, though a word may start there, which only
/// counts more characters as the word's.
pub(super) fn starts_word(s: &str, x: usize) -> bool {
    use BreakClass::*;
    let Some(prev) = s[..x].chars().next_back() else { return true };
    let Some(next) = s[x..].chars().next() else { return false };
    let class = |c: char| break_property(shown(c) as u32);
    let (prev, next) = (shown(prev), class(next));
    if prev == ' ' {
        let starts = matches!(
            next,
            Alphabetic
                | Numeric
                | ComplexContext
                | Ideographic
                | HebrewLetter
                | HangulLvSyllable
                | HangulLvtSyllable
                | HangulLJamo
                | HangulVJamo
                | HangulTJamo
                | Ambiguous
                | CombiningMark
        );
        if !starts {
            return false;
        }
        // What the spaces follow, past the combining marks that belong to it: spaces after an
        // opening bracket do not end a word (UAX #14 LB14), nor after some quotes in later
        // versions of the rules. A closing bracket or a dash keeps the word going only before
        // characters not taken above.
        let mut from = x.saturating_sub(LOOK);
        while !s.is_char_boundary(from) {
            from += 1;
        }
        let mut before = s[from..x].chars().rev().map(shown).skip_while(|&c| c == ' ').skip_while(|&c| matches!(class(c), CombiningMark | ZeroWidthJoiner));
        return match before.next() {
            Some(c) => !matches!(class(c), OpenPunctuation | Quotation),
            // The start of the line, or more spaces and marks than are looked across.
            None => from == 0,
        };
    }
    // An ideograph or Hangul syllable next to a letter, digit or another such: no rule keeps
    // the two together (LB31), whatever comes before.
    let ideograph = |c: BreakClass| matches!(c, Ideographic | HangulLvSyllable | HangulLvtSyllable);
    let letter = |c: BreakClass| matches!(c, Alphabetic | Numeric | ComplexContext | HebrewLetter);
    let prev = class(prev);
    (ideograph(prev) && (ideograph(next) || letter(next))) || (letter(prev) && ideograph(next))
}

/// Goes along a line from a byte whose [`Lead`] is known, giving the lead of bytes after it,
/// and how far back the last sure start of a word is, so that a word longer than [`WORD`] is
/// cut whatever its scripts.
#[derive(Clone)]
pub(super) struct Words<'s> {
    s: &'s str,
    /// The bidi level of every byte, in a line with right-to-left text: a run of another level
    /// is a span of its own to cosmic-text, so a word starts where the level changes.
    levels: Option<&'s [Level]>,
    at: usize,
    lead: Lead,
    /// The last sure start of a word at or before `at`, or a byte more than [`WORD`] before it
    /// when there is none that near.
    start: usize,
}

impl<'s> Words<'s> {
    /// From byte `at` of `s`, whose lead is `lead`, in a line with bidi levels `levels`. Looks
    /// back up to [`WORD`] bytes for where the word starts.
    pub(super) fn from(s: &'s str, levels: Option<&'s [Level]>, at: usize, lead: Lead) -> Words<'s> {
        let mut back = at.saturating_sub(WORD);
        while !s.is_char_boundary(back) {
            back += 1;
        }
        let mut words = Words { s, levels, at, lead, start: at.saturating_sub(WORD + 1) };
        // Only where the last word starts, without the scripts on the way.
        let mut prev = s[..back].chars().next_back();
        for (i, c) in s[back..at].char_indices() {
            if words.starts_at(back + i, prev) {
                words.start = back + i;
            }
            prev = Some(c);
        }
        if words.starts_at(at, prev) {
            words.start = at;
        }
        words
    }

    /// The byte this is at.
    pub(super) fn at(&self) -> usize {
        self.at
    }

    /// Whether a word surely starts at byte `x`, which `prev` comes before.
    fn starts_at(&self, x: usize, prev: Option<char>) -> bool {
        let level = |i: usize| self.levels.map(|l| l[i]);
        let new_level = prev.is_some_and(|p| x < self.s.len() && level(x) != level(x - p.len_utf8()));
        new_level || (maybe_word_between(prev, self.s[x..].chars().next()) && starts_word(self.s, x))
    }

    /// The lead of byte `b`, at or after where this is; it goes on from there.
    pub(super) fn lead(&mut self, b: usize) -> Lead {
        debug_assert!(b >= self.at, "words are gone along forwards");
        let mut prev = self.s[..self.at].chars().next_back();
        for (i, c) in self.s[self.at..b].char_indices() {
            if self.starts_at(self.at + i, prev) {
                self.lead = Lead::None;
                self.start = self.at + i;
            }
            if self.lead != Lead::Mixed {
                self.lead = self.lead.with(script_of(c));
            }
            prev = Some(c);
        }
        if b > self.at && self.starts_at(b, prev) {
            self.lead = Lead::None;
            self.start = b;
        }
        self.at = b;
        self.lead
    }

    /// The lead of byte `b`, as [`Words::lead`], when a piece may start there as far as the
    /// script of its word goes: the piece starts in the script the line gives the word (see
    /// [`Lead::carries`]), or the word started more than [`WORD`] bytes before, past which a
    /// difference in glyphs is borne rather than shaping a long word whole on every key.
    pub(super) fn opens(&mut self, b: usize) -> Option<Lead> {
        let lead = self.lead(b);
        (lead.carries(self.s, b) || b - self.start > WORD).then_some(lead)
    }
}

/// Whether a word may surely start between `prev` and `next` (see [`starts_word`]): at the
/// start, after a space or control, or next to a character as far on as ideographs. The
/// quick test that spares asking the break rules.
fn maybe_word_between(prev: Option<char>, next: Option<char>) -> bool {
    let far = |c: Option<char>| c.is_some_and(|c| c >= '\u{1100}');
    prev.is_none_or(|c| c <= ' ' || c == '\x7f') || far(prev) || far(next)
}
