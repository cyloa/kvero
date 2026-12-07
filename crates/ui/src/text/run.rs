//! A shaped line: positioned glyphs in visual order with the bytes each covers, ready to draw
//! anywhere, and the ways between bytes and x positions (carets and clicks). A long line shaped
//! in pieces knows where they start, so it is looked at only near a place.

use super::Face;
use super::long_line::Lead;
use cosmic_text::CacheKeyFlags;

/// One positioned glyph of a [`Run`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Glyph {
    pub(super) font: fontdb::ID,
    pub(super) id: u16,
    /// Pen position of the glyph's origin from the run's start, offsets applied.
    pub(super) x: f32,
    /// Offset from the baseline, down positive.
    pub(super) y: f32,
    /// Advance: where the next glyph starts, for cutting.
    pub(super) w: f32,
    pub(super) weight: u16,
    pub(super) flags: CacheKeyFlags,
    /// The bytes of the shaped text the glyph's cluster covers, for carets, hit tests and
    /// colouring by byte range.
    pub(super) start: u32,
    pub(super) end: u32,
    /// Set right to left (its cluster's start is at its right edge).
    pub(super) rtl: bool,
    /// Its entry in the run's styles, in a run shaped in spans (see [`Text::shape_spans`]);
    /// 0 and unused in a run in one face. One byte, so a glyph stays as small as it was.
    ///
    /// [`Text::shape_spans`]: super::Text::shape_spans
    pub(super) style: u8,
}

/// How the glyphs of one style in a run shaped in spans are drawn: at their face's size and in
/// one of the inks the draw call gives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Style {
    pub(super) face: Face,
    pub(super) px: f32,
    pub(super) ink: u8,
}

/// A line of shaped text, in visual order, ready to draw at any position. Cheap to keep: a few
/// dozen bytes per glyph.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub(super) glyphs: Vec<Glyph>,
    pub(super) width: f32,
    /// Right-to-left text (Arabic, Hebrew): cut at its left end, so its start stays.
    pub(super) rtl: bool,
    /// The em size it was shaped at.
    pub(super) px: f32,
    /// Where the pieces start, for a long line shaped in pieces (see
    /// [`Text::shape_line`](super::Text::shape_line)).
    pub(super) pieces: Option<Box<Pieces>>,
    /// The styles of a run shaped in spans, which its glyphs' `style` index; empty for a run
    /// in one face, which draws every glyph at `px` in one colour.
    pub(super) styles: Vec<Style>,
}

/// One piece of a long line shaped in pieces: the byte it starts at, its first glyph, the x of
/// its left end, the width shaping gave it before rounding, and the scripts of the word it
/// starts in before it (its lead), which decide whether the cut before it holds when an edit
/// earlier in the word changes them. Each piece's glyphs are together, in the order of the
/// text, as are the glyphs of a line shaped whole: on the line the pieces follow each other
/// left to right, or in a right-to-left paragraph right to left, whose glyphs go from right
/// to left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Piece {
    pub(super) start: u32,
    pub(super) glyph: u32,
    pub(super) x: f32,
    pub(super) w: f32,
    pub(super) lead: Lead,
}

/// The pieces of a long line, and what they were shaped for: an edit shapes again only the
/// pieces it touches (see [`Text::reshape_line`](super::Text::reshape_line)), and carets,
/// clicks and drawing look only at the pieces near them.
#[derive(Clone, Debug)]
pub(super) struct Pieces {
    /// In the order of the text.
    pub(super) list: Vec<Piece>,
    /// The length of the text, to tell a run that is not of the text it is said to be.
    pub(super) len: usize,
    pub(super) face: Face,
    pub(super) generation: u64,
    /// A right-to-left paragraph: the first piece is at the right end.
    pub(super) rtl: bool,
    /// The bidi level of every byte of the line, resolved whole, which each piece resolved
    /// alone has too; `None` for a line without right-to-left text, all at level 0. An edit
    /// shapes again the pieces whose levels it changed.
    pub(super) levels: Option<Vec<unicode_bidi::Level>>,
}

/// The glyphs of pieces `from` to `to` (not included) of `list`, in a run of `glyphs` glyphs.
pub(super) fn glyph_range(list: &[Piece], from: usize, to: usize, glyphs: usize) -> std::ops::Range<usize> {
    let at = |k: usize| list.get(k).map_or(glyphs, |p| p.glyph as usize);
    at(from)..at(to.max(from))
}

impl Pieces {
    /// The piece that holds byte `index`.
    pub(super) fn at_byte(&self, index: u32) -> usize {
        self.list.partition_point(|p| p.start <= index).saturating_sub(1)
    }

    /// The glyphs of pieces `from` to `to` (not included), in a run of `glyphs` glyphs.
    pub(super) fn glyphs(&self, from: usize, to: usize, glyphs: usize) -> std::ops::Range<usize> {
        glyph_range(&self.list, from, to, glyphs)
    }

    /// The glyphs of the pieces `from` to `to` counted from the left of the line.
    pub(super) fn glyphs_from_left(&self, from: usize, to: usize, glyphs: usize) -> std::ops::Range<usize> {
        let n = self.list.len();
        if self.rtl { self.glyphs(n - to.min(n), n - from.min(n), glyphs) } else { self.glyphs(from, to, glyphs) }
    }

    /// How many pieces have their left end at or left of `x`.
    pub(super) fn left_of(&self, x: f32) -> usize {
        if self.rtl { self.list.len() - self.list.partition_point(|p| p.x > x) } else { self.list.partition_point(|p| p.x <= x) }
    }
}

impl Run {
    /// The advance width in pixels.
    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    pub fn is_rtl(&self) -> bool {
        self.rtl
    }

    /// How many pieces a long line was shaped in (1 for a line shaped whole), for tests and
    /// measurements.
    pub fn pieces_len(&self) -> usize {
        self.pieces.as_ref().map_or(1, |p| p.list.len())
    }

    /// Heap bytes held, for keeping a cache of runs within a budget.
    pub fn heap_bytes(&self) -> usize {
        let pieces = self.pieces.as_ref().map_or(0, |p| {
            let levels = p.levels.as_ref().map_or(0, Vec::capacity);
            std::mem::size_of::<Pieces>() + p.list.capacity() * std::mem::size_of::<Piece>() + levels
        });
        self.glyphs.capacity() * std::mem::size_of::<Glyph>() + pieces + self.styles.capacity() * std::mem::size_of::<Style>()
    }

    /// Whether the run was shaped in spans (see [`Span`](super::Span)).
    pub fn is_styled(&self) -> bool {
        !self.styles.is_empty()
    }

    /// The face and the ink of the cluster at byte `index`, in a run shaped in spans; `None` in
    /// a run in one face, or where no glyph covers the byte.
    pub fn style_at(&self, index: usize) -> Option<(Face, u8)> {
        let i = index as u32;
        let g = self.glyphs_near_byte(i).iter().find(|g| g.start <= i && i < g.end)?;
        self.styles.get(g.style as usize).map(|s| (s.face, s.ink))
    }

    /// The em size and the ink of glyph `g`: its style's, or in a run in one face the run's
    /// size and the first ink.
    pub(super) fn look_of(&self, g: &Glyph) -> (f32, u8) {
        self.styles.get(g.style as usize).map_or((self.px, 0), |s| (s.px, s.ink))
    }

    /// The glyphs that can hold byte `index`: in a run shaped in pieces only those of the piece
    /// the byte is in, as no cluster reaches across a cut.
    pub(super) fn glyphs_near_byte(&self, index: u32) -> &[Glyph] {
        match &self.pieces {
            Some(p) => {
                let k = p.at_byte(index);
                &self.glyphs[p.glyphs(k, k + 1, self.glyphs.len())]
            }
            None => &self.glyphs,
        }
    }

    /// The glyphs that may show between `x0` and `x1`, give or take a piece.
    pub(super) fn glyphs_between_x(&self, x0: f32, x1: f32) -> &[Glyph] {
        match &self.pieces {
            Some(p) => {
                let from = p.left_of(x0).saturating_sub(2);
                let to = (p.left_of(x1) + 1).min(p.list.len());
                &self.glyphs[p.glyphs_from_left(from, to.max(from), self.glyphs.len())]
            }
            None => &self.glyphs,
        }
    }

    /// The clusters of the shaped text in text order, whatever their direction: the byte each
    /// starts at and its advance. For cutting a text that does not fit into lines without
    /// shaping it again for every cut.
    pub fn clusters(&self) -> Vec<(usize, f32)> {
        let mut out: Vec<(usize, f32)> = self.glyphs.iter().map(|g| (g.start as usize, g.w)).collect();
        out.sort_by_key(|c| c.0);
        // The glyphs of one cluster (a letter and its marks) count as one.
        out.dedup_by(|later, kept| {
            let same = later.0 == kept.0;
            if same {
                kept.1 += later.1;
            }
            same
        });
        out
    }

    /// The x of a caret before byte `index` of the shaped text (`len` long), from the run's
    /// start. At a cluster's start the caret sits on the side text of its direction starts
    /// from; inside a cluster (a ligature, an emoji sequence) it is placed in proportion.
    pub fn x_of(&self, index: usize, len: usize) -> f32 {
        let index = index as u32;
        if let Some(g) = self.glyphs_near_byte(index).iter().find(|g| g.start <= index && index < g.end) {
            let into = if g.end > g.start { (index - g.start) as f32 / (g.end - g.start) as f32 } else { 0.0 };
            return if g.rtl { g.x + g.w * (1.0 - into) } else { g.x + g.w * into };
        }
        // Past the last cluster: after the text, which for right-to-left text is its left end.
        if index as usize >= len {
            return if self.rtl { 0.0 } else { self.width };
        }
        // A byte no glyph covers (left out by shaping): the next cluster's caret.
        self.glyphs.iter().filter(|g| g.start > index).min_by_key(|g| g.start).map_or(self.width, |g| if g.rtl { g.x + g.w } else { g.x })
    }

    /// The byte index whose caret is nearest to `x` (from the run's start), for a click; text of
    /// `len` bytes. A cluster's left half gives its left edge's index, the right half the other.
    pub fn index_at(&self, x: f32, len: usize) -> usize {
        // Left of the text: its start, or for right-to-left text its end; right of it the other.
        if self.glyphs.is_empty() || x < 0.0 {
            return if self.rtl { len } else { 0 };
        }
        if x >= self.width {
            return if self.rtl { 0 } else { len };
        }
        // The first glyph from the left that ends right of `x` (the next one where rounding left
        // a sliver between two). Glyphs go left to right or, in a right-to-left line, right to
        // left; a mark, which advances nothing, goes with its letter.
        let near = self.glyphs_between_x(x, x);
        let ends_right = |g: &&Glyph| g.w > 0.0 && x < g.x + g.w;
        let g = if self.rtl { near.iter().rev().find(ends_right) } else { near.iter().find(ends_right) };
        let Some(g) = g else { return if self.rtl { 0 } else { len } };
        let left = x < g.x + g.w / 2.0;
        (if left != g.rtl { g.start } else { g.end }) as usize
    }
}
