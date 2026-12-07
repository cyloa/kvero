//! Short lines that mix directions, shaped whole: every character is drawn, once, where bidi
//! puts it, and carets and clicks find it there. cosmic-text 0.19 dropped the first run of a
//! line whose direction was not the paragraph's ("26" in "26 שלום"), and counted it nothing in
//! the line's width; `vendor/cosmic-text` carries the fix.

use super::text;
use crate::text::run::Glyph;
use crate::text::{Face, Run, Text};

/// Lines with runs at several bidi levels, the first of them often not at the paragraph's:
/// numbers and Latin before, inside and after Hebrew and Arabic, neutrals before the first
/// strong letter, brackets, and runs of the other direction in isolates and overrides.
const LINES: &[&str] = &[
    "26 שלום",
    "123 مرحبا",
    "١٢٣ مرحبا",
    "2026-11-29 مرحبا بالعالم",
    "abc שלום",
    "\u{200f}abc שלום",
    "\u{2067}abc\u{2069} שלום",
    "שלום 26",
    "(26) שלום",
    "שלום 26 עולם",
    "مرحبا 42 بالعالم select هنا 7",
    "26 abc שלום 12 עולם x",
    "... שלום",
    "  - 26 שלום",
    "\"26\" שלום",
    "\u{202e}abc\u{202c} def",
    "\u{2067}שלום\u{2069} abc",
];

/// The characters shaping shows no glyph for: the bidi controls, which only steer the order.
fn is_control(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Checks that `run` of `s` draws every character apart from the bidi controls in a glyph
/// cluster, and that the glyphs follow each other without a gap or an overlap from the left
/// end to the run's width.
fn complete(run: &Run, s: &str) {
    let mut covered = vec![false; s.len()];
    for g in &run.glyphs {
        covered[g.start as usize..g.end as usize].iter_mut().for_each(|c| *c = true);
    }
    for (i, c) in s.char_indices() {
        assert!(covered[i] || is_control(c), "{s:?}: byte {i} ({c:?}) has no glyph: {:?}", spans(run));
    }
    let mut by_x: Vec<&Glyph> = run.glyphs.iter().filter(|g| g.w > 0.0).collect();
    by_x.sort_by(|a, b| a.x.total_cmp(&b.x));
    // A right-to-left line is laid out from its right end, the unrounded sum of its advances,
    // with each advance rounded to a pixel: its left end may be off 0 by half a pixel a glyph.
    // Before the fix a leading run counted nothing, and the line started its width left of 0.
    let left = by_x.first().map_or(0.0, |g| g.x);
    assert!(left.abs() <= 0.5 * by_x.len() as f32 + 1.0, "{s:?}: the leftmost glyph starts at {left}: {:?}", spans(run));
    let mut x = left;
    for g in &by_x {
        // A glyph's origin moves by its offset (a mark, a kerned pair); its advance does not.
        assert!((g.x - x).abs() < 2.0, "{s:?}: the glyph of byte {} starts at {}, after {x}: {:?}", g.start, g.x, spans(run));
        x = g.x + g.w;
    }
    assert!((x - run.width()).abs() < 2.0, "{s:?}: the glyphs end at {x} in a run {} wide", run.width());
}

/// Where each glyph is, for messages.
fn spans(run: &Run) -> Vec<(u32, u32, i32, bool)> {
    run.glyphs.iter().map(|g| (g.start, g.end, g.x.round() as i32, g.rtl)).collect()
}

/// The middle of the glyph that starts at byte `at`.
fn middle(run: &Run, at: usize) -> f32 {
    let g = run.glyphs.iter().find(|g| g.start as usize == at).unwrap_or_else(|| panic!("no glyph at byte {at}: {:?}", spans(run)));
    g.x + g.w / 2.0
}

/// Every line draws all of its characters side by side, shaped as a label is and as an
/// editor line is.
#[test]
fn mixed_direction_lines_draw_every_character() {
    let Some(mut t) = text() else { return };
    for s in LINES {
        complete(&t.shape(s, Face::Sans), s);
        let mut run = Run::default();
        t.shape_line(s, Face::Mono, &mut run);
        complete(&run, s);
    }
}

/// A right-to-left line that starts with a number has the number at its right end, read left
/// to right, and is as wide as the same words the other way round.
#[test]
fn a_number_before_hebrew_sits_at_the_right() {
    let Some(mut t) = text() else { return };
    let s = "26 שלום";
    let run = t.shape(s, Face::Sans);
    assert!(run.is_rtl());
    let (two, six, shin) = (middle(&run, 0), middle(&run, 1), middle(&run, 3));
    assert!(shin < two && two < six, "ש at {shin}, 2 at {two}, 6 at {six}");
    assert!((t.shape("שלום 26", Face::Sans).width() - run.width()).abs() < 0.5);
    let arabic = t.shape("123 مرحبا", Face::Sans);
    let digits: Vec<f32> = (0..3).map(|i| middle(&arabic, i)).collect();
    assert!(digits.windows(2).all(|w| w[0] < w[1]) && middle(&arabic, 4) < digits[0], "{:?}", spans(&arabic));
}

/// Carets and clicks on the fixed lines: a click on a digit lands in the number, the caret of
/// every byte is inside the run, and a click on each glyph's middle gives one of its edges.
#[test]
fn carets_and_clicks_find_the_leading_run() {
    let Some(mut t) = text() else { return };
    let s = "26 שלום";
    let run = t.shape(s, Face::Sans);
    assert!(run.index_at(middle(&run, 0), s.len()) <= 2, "a click on the 2 lands in the 26");
    assert!(run.index_at(middle(&run, 1), s.len()) <= 2, "a click on the 6 lands in the 26");
    // Left half of the 2, a left-to-right glyph: before it; right half of the 6: after it.
    assert_eq!(run.index_at(middle(&run, 0) - 1.0, s.len()), 0);
    assert_eq!(run.index_at(middle(&run, 1) + 1.0, s.len()), 2);
    // The caret between 2 and 6 is between their glyphs.
    let x = run.x_of(1, s.len());
    assert!(middle(&run, 0) < x && x < middle(&run, 1), "caret at {x}");
    for s in LINES {
        check_carets(&mut t, s);
    }
}

/// Each byte's caret lies within the glyphs, and a click on a glyph's middle gives the start or
/// the end of its cluster.
fn check_carets(t: &mut Text, s: &str) {
    let run = t.shape(s, Face::Sans);
    // Where the line starts, which rounding may put off 0 (see `complete`).
    let left = run.glyphs.iter().map(|g| g.x).fold(0.0, f32::min);
    for (i, _) in s.char_indices() {
        let x = run.x_of(i, s.len());
        assert!((left - 0.5..=run.width() + 0.5).contains(&x), "{s:?}: caret of byte {i} at {x}, run {} wide", run.width());
    }
    for g in run.glyphs.iter().filter(|g| g.w > 0.0) {
        let hit = run.index_at(g.x + g.w / 2.0, s.len()) as u32;
        assert!(hit == g.start || hit == g.end, "{s:?}: a click on the glyph of {}..{} gave {hit}", g.start, g.end);
    }
}
