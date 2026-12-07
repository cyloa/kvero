//! Where a long line may be cut into pieces that, shaped each on its own, look as the line
//! shaped whole: what the characters around a cut allow (a space, punctuation, CJK, a grapheme
//! boundary the shaper joins nothing across), what bidi allows, and the script of the word a
//! cut falls in (see `words`). Bidi resolves a paragraph as a whole, so a line with
//! right-to-left text or bidi controls is resolved once, and cut only where the pieces,
//! resolved alone, get the levels the line gives them.

use super::super::{Face, Text};
use super::PIECE;
use super::words::{Lead, Words, shown};
use std::borrow::Cow;
use unicode_bidi::{BidiClass, BidiInfo, Level};
use unicode_segmentation::GraphemeCursor;

/// The bytes on either side of a grapheme cut that are shaped whole and apart to check that
/// shaping joins nothing across it (see [`Text::shapes_apart`]).
const PROBE: usize = 64;
/// How far around a cut what decides whether it holds may reach: the probe, the whitespace
/// before a cut that bidi puts at the paragraph's level, and the spaces before a word that
/// tell it starts there (see `words::starts_word`). An edit further away leaves a cut as it
/// was, save for the scripts of the word it is in, which go as far as the word and which
/// `reshape_line` goes along again.
pub(super) const REACH: usize = 256;
/// Grapheme cuts tried for one piece before it is left longer.
const TRIES: usize = 16;

/// Characters that are right to left, or change how bidi orders text: Hebrew, Arabic and the
/// other right-to-left scripts, and the explicit marks, embeddings and isolates. A line without
/// any is left to right throughout, at level 0, so it needs no bidi resolution to be cut.
pub(super) fn turns_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{08ff}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{feff}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
    )
}

/// Han, kana and Hangul syllables: text in them may go on for kilobytes without a space, and
/// shaping joins nothing between two of them.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{2fdf}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
}

/// Characters of scripts whose letters join their neighbours inside a word (Arabic, Syriac,
/// N'Ko, Mongolian, Phags-pa and the right-to-left rest), and the joiners themselves: a word
/// in them is never cut, whatever shaping a few letters around the cut shows.
fn joins(c: char) -> bool {
    turns_bidi(c) || matches!(c, '\u{1800}'..='\u{18af}' | '\u{a840}'..='\u{a87f}' | '\u{200c}' | '\u{200d}')
}

/// Whether a grapheme cut between `prev` and `next` falls where a syllable starts, in Thai and
/// Lao: before a consonant or a vowel written before it, not after such a vowel, which belongs
/// with the consonant it precedes although they are graphemes of their own. Other scripts are
/// left to the shaping probe.
fn starts_syllable(prev: char, next: char) -> bool {
    let before_consonant = |c: char| matches!(c, '\u{0e40}'..='\u{0e44}' | '\u{0ec0}'..='\u{0ec4}');
    let starts = match next {
        '\u{0e00}'..='\u{0eff}' => matches!(next, '\u{0e01}'..='\u{0e2e}' | '\u{0e81}'..='\u{0eae}') || before_consonant(next),
        _ => true,
    };
    starts && !before_consonant(prev)
}

/// Whether a piece that starts at byte `b` of `s` starts as the word it is cut from goes on:
/// not with ASCII letters or digits that run straight into letters of another script
/// (`12ภาษา`). Shaped alone such a piece starts with characters of no script of their own,
/// and the shaper treats the Thai after them otherwise than in the word shaped whole.
fn starts_alike(s: &str, b: usize) -> bool {
    let rest = &s[b..];
    let ascii = rest.bytes().take(64).take_while(u8::is_ascii_alphanumeric).count();
    ascii == 0 || !rest[ascii..].chars().next().is_some_and(|c| c as u32 > 0x24f && c.is_alphanumeric())
}

/// How well a long line cuts into pieces before a byte (see [`cut_before`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cut {
    No,
    /// Between two grapheme clusters inside a word (Thai, which has no spaces): taken only in
    /// a long stretch without a better cut, and only where shaping the text around it whole
    /// and apart gives the same glyphs (see [`Text::shapes_apart`]).
    Grapheme,
    /// Between two ASCII letters or digits: taken only in a stretch without a good cut (a long
    /// hex string), as a proportional face may kern there.
    Fair,
    Good,
}

/// How well a long line cuts into pieces before byte `b`. Good: after a space or tab, after
/// punctuation that a letter or digit follows (`,"name"` cuts before `name`; not before a letter of a
/// joining script, whose forms a font may choose by what comes before), or between two CJK
/// characters. Fair: between two ASCII letters or digits. Grapheme: between two other
/// grapheme clusters, neither of a joining script nor a space or control. Never inside a
/// grapheme (an accent stays with its letter). cosmic-text shapes each word apart, so the
/// pieces look as the line shaped whole would, save for kerning at a fair cut inside a word:
/// none in monospace faces, a fraction of a pixel in others.
pub(super) fn cut_before(s: &str, b: usize) -> Cut {
    let (Some(prev), Some(next)) = (s[..b].chars().next_back(), s[b..].chars().next()) else { return Cut::No };
    let cut = if matches!(prev, ' ' | '\t' | '\u{3000}')
        || (prev.is_ascii_punctuation() && next.is_alphanumeric() && !joins(next) && starts_alike(s, b))
        || (is_cjk(prev) && is_cjk(next))
    {
        Cut::Good
    } else if prev.is_ascii_alphanumeric() && next.is_ascii_alphanumeric() && starts_alike(s, b) {
        Cut::Fair
    } else if ![prev, next].iter().any(|&c| joins(c) || c.is_whitespace() || c.is_control()) && starts_syllable(prev, next) {
        Cut::Grapheme
    } else {
        return Cut::No;
    };
    if GraphemeCursor::new(b, s.len(), true).is_boundary(s, 0).unwrap_or(false) { cut } else { Cut::No }
}

/// Whether a long line may be cut into pieces before byte `b` at all, as far as its text goes,
/// for tests.
#[cfg(test)]
pub(in crate::text) fn cuts_before(s: &str, b: usize) -> bool {
    cut_before(s, b) != Cut::No
}

/// Whether what decides that the line `s` may be cut before `b` reaches past the two
/// characters around it (up to [`REACH`] bytes): for a grapheme cut, which shaping is asked
/// about, and in a line with bidi levels, whose whitespace before the cut counts.
pub(super) fn reaches(s: &str, bidi: &LineBidi, b: usize) -> bool {
    bidi.levels.is_some() || cut_before(s, b) == Cut::Grapheme
}

/// A long line's bidi resolution, as far as cutting it goes: the text as shaping sees it
/// (controls as spaces, paragraph separators replaced, see `Text::shape_full`), the
/// paragraph's level, and the level of every byte. A line without right-to-left text or bidi
/// controls has no levels: all of it is at level 0, however it is cut.
pub(super) struct LineBidi<'a> {
    shown: Cow<'a, str>,
    para: u8,
    pub(super) levels: Option<Vec<Level>>,
}

impl<'a> LineBidi<'a> {
    /// A line known to hold nothing that [`turns_bidi`].
    pub(super) fn plain(s: &'a str) -> LineBidi<'a> {
        LineBidi { shown: Cow::Borrowed(s), para: 0, levels: None }
    }

    /// Resolves `s` once, when it holds anything that [`turns_bidi`].
    pub(super) fn of(s: &'a str) -> LineBidi<'a> {
        if !s.chars().any(turns_bidi) {
            return LineBidi::plain(s);
        }
        // The characters the shaper sees, so the levels hold for the glyphs.
        let shown = if s.chars().any(|c| shown(c) != c) { Cow::Owned(s.chars().map(shown).collect()) } else { Cow::Borrowed(s) };
        let info = BidiInfo::new(&shown, None);
        let para = info.paragraphs.first().map_or(0, |p| p.level.number());
        LineBidi { para, levels: Some(info.levels), shown }
    }

    /// Whether the paragraph runs right to left: its pieces are then laid out from the right.
    pub(super) fn rtl(&self) -> bool {
        self.para % 2 == 1
    }

    fn level(&self, b: usize) -> u8 {
        self.levels.as_ref().map_or(0, |l| l[b].number())
    }

    /// Whether bidi lets the line be cut before byte `b`: the piece after it starts at the
    /// paragraph's level, so no run reordered as one reaches across the cut, and the
    /// whitespace and isolate controls that end the piece before it, which bidi puts at the
    /// paragraph's level at the end of a line, are there already. With that, the pieces follow
    /// each other left to right, or right to left in a right-to-left paragraph, each ordered
    /// within. The piece's first strong character is of the paragraph's direction too, so
    /// that alone it is a paragraph of that direction. (cosmic-text 0.19 drops the glyphs a
    /// right-to-left line starts with at another level, as "26 שלום" shows: so a piece never
    /// starts there.)
    pub(super) fn cuts_before(&self, b: usize) -> bool {
        use BidiClass::*;
        if self.levels.is_none() {
            return true;
        }
        if self.level(b) != self.para {
            return false;
        }
        let first_strong = self.shown[b..].chars().take(64).map(unicode_bidi::bidi_class).find(|c| matches!(c, L | R | AL | LRI | RLI | FSI));
        if first_strong.is_none_or(|c| !matches!((c, self.rtl()), (L, false) | (R | AL, true))) {
            return false;
        }
        for (k, (i, c)) in self.shown[..b].char_indices().rev().enumerate() {
            match unicode_bidi::bidi_class(c) {
                WS | FSI | LRI | RLI | PDI if self.level(i) != self.para => return false,
                WS | FSI | LRI | RLI | PDI | RLE | LRE | RLO | LRO | PDF | BN => {}
                _ => return true,
            }
            if k >= 64 {
                return false;
            }
        }
        true
    }

    /// Whether a grapheme cut before `b` is in left-to-right text of a left-to-right
    /// paragraph, the only place one is taken.
    fn ltr_at(&self, b: usize) -> bool {
        self.para == 0 && self.level(b - 1) == 0 && self.level(b) == 0
    }

    /// Whether `s[a..b]`, resolved alone as shaping resolves a piece, gets the paragraph level
    /// and every byte the level the whole line gives it.
    pub(super) fn holds_alone(&self, a: usize, b: usize) -> bool {
        let Some(levels) = &self.levels else { return true };
        if a == 0 && b == self.shown.len() {
            return true;
        }
        let info = BidiInfo::new(&self.shown[a..b], None);
        info.paragraphs.len() == 1 && info.paragraphs[0].level.number() == self.para && info.levels[..] == levels[a..b]
    }
}

/// Whether two runs of levels are the same, a missing one being all at level 0.
pub(super) fn same_levels(a: Option<&[Level]>, b: Option<&[Level]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        (Some(l), None) | (None, Some(l)) => l.iter().all(|l| l.number() == 0),
        (None, None) => true,
    }
}

/// The char boundary at or before `b`.
fn floor(s: &str, mut b: usize) -> usize {
    while !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// The char boundary at or after `b`.
fn ceil(s: &str, mut b: usize) -> usize {
    while !s.is_char_boundary(b) {
        b += 1;
    }
    b
}

impl Text {
    /// Whether the line `s` may be cut before byte `b`, as far as its text, its bidi, the script
    /// of the word it falls in and, for a grapheme cut, shaping go: what an edit near a cut
    /// checks again. `words` is at a byte before `b` whose lead is known (the start of the
    /// line, or a cut that holds). Gives the lead of `b` when the cut holds.
    pub(super) fn cut_holds(&mut self, s: &str, bidi: &LineBidi, words: &Words, b: usize, face: Face) -> Option<Lead> {
        let cut = cut_before(s, b);
        let allowed = match cut {
            Cut::No => false,
            Cut::Grapheme => bidi.cuts_before(b) && bidi.ltr_at(b),
            Cut::Fair | Cut::Good => bidi.cuts_before(b),
        };
        let lead = words.clone().opens(b)?;
        let holds = allowed && (cut != Cut::Grapheme || self.shapes_apart(s, b, words.clone(), face));
        holds.then_some(lead)
    }

    /// Whether shaping joins nothing across byte `b` of `s`: the text a little around it, shaped
    /// whole, gives the glyphs of its two sides shaped apart and put side by side, as the
    /// pieces are. For a cut between grapheme clusters inside a word. The text shaped starts no
    /// further back than `words`, and where the script of its first word is the one the line
    /// gives that word (see [`Words::opens`]), so that it is shaped as in the line.
    fn shapes_apart(&mut self, s: &str, b: usize, mut words: Words, face: Face) -> bool {
        let mut a = floor(s, b.saturating_sub(PROBE)).max(words.at());
        while a < b && words.opens(a).is_none() {
            a = ceil(s, a + 1);
        }
        let c = ceil(s, (b + PROBE).min(s.len()));
        if a >= b || s[a..c].chars().any(|ch| ch.is_control() || turns_bidi(ch)) {
            return false;
        }
        let (whole, left, right) = (self.shape(&s[a..c], face), self.shape(&s[a..b], face), self.shape(&s[b..c], face));
        if whole.rtl || left.rtl || right.rtl || whole.glyphs.len() != left.glyphs.len() + right.glyphs.len() {
            return false;
        }
        let shift = (b - a) as u32;
        let apart = left.glyphs.iter().map(|g| (*g, 0.0, 0)).chain(right.glyphs.iter().map(|g| (*g, left.width, shift)));
        whole.glyphs.iter().zip(apart).all(|(w, (g, dx, db))| {
            (w.font, w.id, w.weight, w.flags, w.start, w.end) == (g.font, g.id, g.weight, g.flags, g.start + db, g.end + db)
                && (w.x - (g.x + dx)).abs() < 0.01
                && (w.y - g.y).abs() < 0.01
                && (w.w - g.w).abs() < 0.01
        })
    }

    /// Where the piece of a long line that starts at `words` ends, at least `want` bytes on:
    /// at the first good cut, else at the first fair one within a few pieces, else at the first
    /// grapheme cut there that shaping allows, else at the next good or fair cut however far,
    /// or at `to` when there is none before it. Each one bidi allows, and where the piece after
    /// it starts in the script the line gives its word (see [`Words::opens`]). Gives the lead
    /// of the end too, when it is before `to`.
    pub(super) fn piece_end(&mut self, s: &str, bidi: &LineBidi, words: &Words, want: usize, to: usize, face: Face) -> (usize, Lead) {
        if want >= to {
            return (to, Lead::None);
        }
        let b = ceil(s, want);
        let reach = b + 3 * PIECE;
        let mut ahead = words.clone();
        let mut fair = None;
        let mut graphemes = false;
        for i in s[b..to].char_indices().map(|(i, _)| b + i) {
            if i >= reach {
                break;
            }
            match cut_before(s, i) {
                Cut::Good if bidi.cuts_before(i) => {
                    if let Some(lead) = ahead.opens(i) {
                        return (i, lead);
                    }
                }
                Cut::Fair if fair.is_none() && bidi.cuts_before(i) => {
                    fair = ahead.opens(i).map(|lead| (i, lead));
                }
                Cut::Grapheme => graphemes = true,
                _ => {}
            }
        }
        if let Some(f) = fair {
            return f;
        }
        if graphemes {
            let mut tries = 0;
            // One goes along to each cut tried, one a probe's length behind it, where the text
            // shaped to try it starts.
            let (mut at_cut, mut behind) = (words.clone(), words.clone());
            for i in s[b..ceil(s, reach.min(to))].char_indices().map(|(i, _)| b + i) {
                if cut_before(s, i) == Cut::Grapheme && bidi.cuts_before(i) && bidi.ltr_at(i) {
                    let Some(lead) = at_cut.opens(i) else { continue };
                    let probe = floor(s, i.saturating_sub(PROBE));
                    if probe > behind.at() {
                        behind.lead(probe);
                    }
                    if self.shapes_apart(s, i, behind.clone(), face) {
                        return (i, lead);
                    }
                    tries += 1;
                    if tries >= TRIES {
                        break;
                    }
                }
            }
        }
        let from = ceil(s, reach.min(to));
        for i in s[from..to].char_indices().map(|(i, _)| from + i) {
            if matches!(cut_before(s, i), Cut::Good | Cut::Fair)
                && bidi.cuts_before(i)
                && let Some(lead) = ahead.opens(i)
            {
                return (i, lead);
            }
        }
        (to, Lead::None)
    }

    /// The bytes the pieces of `s[from..to]` start at, `from` (where `words` is) first, each
    /// with its lead: about [`PIECE`] bytes each, cut where [`Text::piece_end`] finds,
    /// and each resolved alone by bidi as in the whole line. A piece that is not grows until it
    /// is, or merges with the one before. `None` when `s[from..to]` itself does not resolve as
    /// in the line, which only a part of it can (an edit's, see `reshape_line`).
    pub(super) fn plan_pieces(&mut self, s: &str, bidi: &LineBidi, words: &Words, to: usize, face: Face) -> Option<Vec<(usize, Lead)>> {
        let from = words.at();
        let mut words = words.clone();
        let mut cuts = vec![(from, words.lead(from))];
        let mut at = from;
        'pieces: while at < to {
            // Gone along to the start of each piece in turn.
            words.lead(at);
            let mut want = at + PIECE;
            loop {
                let (end, lead) = self.piece_end(s, bidi, &words, want, to, face);
                if end >= to {
                    break;
                }
                if bidi.holds_alone(at, end) {
                    cuts.push((end, lead));
                    at = end;
                    continue 'pieces;
                }
                // Longer each time, so a stretch that bidi joins costs about twice its length.
                want = at + 2 * (end - at);
            }
            // The rest as one piece; when even that does not hold, the cut before it goes.
            for _ in 0..4 {
                if bidi.holds_alone(at, to) {
                    return Some(cuts);
                }
                if cuts.len() == 1 {
                    return None;
                }
                cuts.pop();
                at = cuts.last().expect("from is kept").0;
            }
            cuts.truncate(1);
            return bidi.holds_alone(from, to).then_some(cuts);
        }
        Some(cuts)
    }
}
