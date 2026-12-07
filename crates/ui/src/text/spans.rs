//! Lines in more than one face: a fuzzy match in bold, a binary value's size in a smaller face
//! after its hex, a line break mark fainter than the text around it. The whole line is shaped
//! at once, so bidi orders it as one paragraph, kerning and fallback faces work across the
//! spans, and carets, clicks, cutting and measuring go by one run as for a line in one face.
//!
//! Each glyph of such a run names its style (a face and an ink) in a byte of its own, and the
//! run keeps the few styles it has. A line in one face has none, and is shaped, kept and drawn
//! as before.

use super::run::{Glyph, Run, Style};
use super::{Face, Text};
use cosmic_text::CacheKeyFlags;
use std::ops::Range;

/// A stretch of a line set in a face and drawn in an ink of its own. The rest of the line is
/// in the line's face and its first ink.
///
/// `ink` picks one of the colours the run is drawn with (see [`Text::draw_run_inks`]): 0 is
/// the line's own, 1 the next, and so on, so a run kept across a change of theme is drawn in
/// the new colours. A face of another size sits on the line's baseline; the line's face gives
/// the line box. [`Face::Caps`] is shaped as written here, not in capitals.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    /// The bytes of the line it covers, on character boundaries.
    pub range: Range<usize>,
    pub face: Face,
    pub ink: u8,
}

impl Span {
    pub fn new(range: Range<usize>, face: Face, ink: u8) -> Span {
        Span { range, face, ink }
    }
}

/// Whether `spans` are stretches of `s` as [`Text::shape_spans`] takes them: in order, not
/// overlapping, not empty, and on character boundaries.
pub(super) fn valid(s: &str, spans: &[Span]) -> bool {
    let mut end = 0;
    spans.iter().all(|sp| {
        let ok = sp.range.start >= end && sp.range.start < sp.range.end && s.is_char_boundary(sp.range.start) && s.is_char_boundary(sp.range.end);
        end = sp.range.end;
        ok
    })
}

impl Text {
    /// Shapes `s` (one line, as [`Text::shape_into`] takes it) into `run` in `face`, with the
    /// stretches `spans` cover in faces and inks of their own. The spans are in order and do
    /// not overlap; spans that are not are a mistake of the caller's, and the line is shaped
    /// in `face` alone then. Without spans this is [`Text::shape_into`]; with them the text is
    /// shaped as written, also in [`Face::Caps`], as capitals would move the spans' bytes.
    pub fn shape_spans(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        if spans.is_empty() || !self.spans_hold(s, spans) {
            return self.shape_into(s, face, run);
        }
        Text::reset(run, self.px[face as usize]);
        self.set_styles(face, spans, run);
        self.shape_falling_back(s, face, spans, run);
    }

    /// [`Text::shape_spans`] for a grid cell: a line of plain printable ASCII takes the fast
    /// path of [`Text::shape_cell`], each span with its own face's glyphs and advances.
    pub fn shape_cell_spans(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        if spans.is_empty() {
            return self.shape_cell(s, face, run);
        }
        let fast = face != Face::Caps && !s.is_empty() && s.bytes().all(|b| (0x20..0x7f).contains(&b)) && spans.iter().all(|sp| sp.face != Face::Caps);
        if !fast || !self.spans_hold(s, spans) {
            return self.shape_spans(s, face, spans, run);
        }
        Text::reset(run, self.px[face as usize]);
        self.set_styles(face, spans, run);
        // Every table the line needs, built before the glyphs are laid.
        self.ascii_of(face);
        for sp in spans {
            self.ascii_of(sp.face);
        }
        run.glyphs.reserve_exact(s.len());
        let (mut x, mut k) = (0.0, 0);
        for (i, b) in s.bytes().enumerate() {
            while spans.get(k).is_some_and(|sp| sp.range.end <= i) {
                k += 1;
            }
            let (f, style) = match spans.get(k) {
                Some(sp) if sp.range.start <= i => (sp.face, self.span_styles[k]),
                _ => (face, 0),
            };
            let table = self.ascii[f as usize].as_deref().expect("built above");
            let (font, id, adv) = table.glyphs[(b - 0x20) as usize];
            let (start, end) = (i as u32, i as u32 + 1);
            run.glyphs.push(Glyph { font, id, x, y: 0.0, w: adv, weight: Text::weight(f).0, flags: CacheKeyFlags::empty(), start, end, rtl: false, style });
            x += adv;
        }
        run.width = x;
    }

    /// [`Text::shape_spans`] for a line of a text view: tabs advance to their stops and other
    /// control characters show as a space, as [`Text::shape_line`] has them. The line is shaped
    /// whole, however long: a view's lines are wrapped to its width.
    pub fn shape_line_spans(&mut self, s: &str, face: Face, spans: &[Span], run: &mut Run) {
        if spans.is_empty() {
            return self.shape_line(s, face, run);
        }
        if !s.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return self.shape_spans(s, face, spans, run);
        }
        // The controls are single bytes, so the spans' ranges hold in the line shown.
        let mut shown = std::mem::take(&mut self.scratch);
        shown.clear();
        shown.extend(s.chars().map(|c| if c.is_ascii_control() { ' ' } else { c }));
        self.shape_spans(&shown, face, spans, run);
        self.scratch = shown;
        self.grow_tabs(s, face, run);
    }

    /// Whether `spans` are fit to shape `s` with; a debug build stops at spans that are not.
    fn spans_hold(&self, s: &str, spans: &[Span]) -> bool {
        let ok = valid(s, spans);
        debug_assert!(ok, "spans out of order, overlapping or off character boundaries: {spans:?} in {} bytes", s.len());
        ok
    }

    /// The styles of `run`: the line's face in its first ink, then each other face and ink
    /// the spans have, once; `span_styles` gets each span's. Past 256 styles (which no line
    /// comes near) a span takes the line's.
    fn set_styles(&mut self, face: Face, spans: &[Span], run: &mut Run) {
        run.styles.clear();
        run.styles.push(Style { face, px: self.px[face as usize], ink: 0 });
        self.span_styles.clear();
        for sp in spans {
            let k = match run.styles.iter().position(|st| st.face == sp.face && st.ink == sp.ink) {
                Some(k) => k,
                None if run.styles.len() <= u8::MAX as usize => {
                    run.styles.push(Style { face: sp.face, px: self.px[sp.face as usize], ink: sp.ink });
                    run.styles.len() - 1
                }
                None => 0,
            };
            self.span_styles.push(k as u8);
        }
    }
}
