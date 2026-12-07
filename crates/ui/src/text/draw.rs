//! Drawing runs: glyphs rasterized by swash into one shared cache, blended onto the canvas,
//! cut with an ellipsis to a width or coloured byte by byte. A run shaped in spans draws each
//! glyph at its style's size and in its style's ink.

use super::run::{Glyph, Run, Style};
use super::{Face, Span, Text};
use crate::canvas::Canvas;
use cosmic_text::{CacheKey, SwashContent};

/// Rasterized glyphs kept at most; past this the cache starts over (it holds a few screens'
/// worth of glyphs at a few hundred bytes each).
const MAX_GLYPHS: usize = 8192;

/// How the glyphs of a call are drawn: all at one size in one colour (a run in one face, the
/// ellipsis), or each by its style, its ink picked from the colours given.
#[derive(Clone, Copy)]
enum Look<'a> {
    One { px: f32, color: u32 },
    Styled { styles: &'a [Style], inks: &'a [u32] },
}

impl Look<'_> {
    /// The look of `run`'s glyphs drawn in `inks`.
    fn of<'a>(run: &'a Run, inks: &'a [u32]) -> Look<'a> {
        if run.styles.is_empty() { Look::One { px: run.px, color: ink(inks, 0) } } else { Look::Styled { styles: &run.styles, inks } }
    }

    /// The size and colour of glyph `g`.
    fn at(self, g: &Glyph) -> (f32, u32) {
        match self {
            Look::One { px, color } => (px, color),
            Look::Styled { styles, inks } => styles.get(g.style as usize).or(styles.first()).map_or((0.0, 0), |s| (s.px, ink(inks, s.ink))),
        }
    }
}

/// Ink `k` of `inks`: the first where there are fewer, as a run in spans drawn in one colour.
fn ink(inks: &[u32], k: u8) -> u32 {
    inks.get(k as usize).or(inks.first()).copied().unwrap_or(0)
}

impl Text {
    /// Draws `run` with its line box top-left at `at`, uncut (the canvas's clip limits it),
    /// each glyph in the colour `color_of` gives the byte its cluster starts at.
    pub fn draw_run_styled(&mut self, c: &mut Canvas, run: &Run, face: Face, at: (i32, i32), color_of: &mut dyn FnMut(usize) -> u32) {
        let baseline = at.1 + self.metrics[face as usize].ascent;
        let clip = c.clip();
        if clip.is_empty() {
            return;
        }
        let (x0, x1) = ((clip.x - at.0) as f32 - run.px, (clip.right() - at.0) as f32 + run.px);
        for g in run.glyphs_between_x(x0, x1) {
            let gx = at.0 as f32 + g.x;
            if gx > clip.right() as f32 || gx + g.w + run.px < clip.x as f32 {
                continue;
            }
            let color = color_of(g.start as usize);
            let (px, _) = run.look_of(g);
            self.draw_glyphs(c, std::slice::from_ref(g), Look::One { px, color }, at.0 as f32, baseline);
        }
    }

    pub(super) fn ellipsis(&mut self, face: Face) -> Run {
        if let Some(r) = &self.ellipsis[face as usize] {
            return r.clone();
        }
        let mut r = self.shape("…", face);
        if r.glyphs.iter().any(|g| g.id == 0) {
            r = self.shape("...", face);
        }
        self.ellipsis[face as usize] = Some(r.clone());
        r
    }

    /// The width of the ellipsis that ends cut text.
    pub fn ellipsis_width(&mut self, face: Face) -> f32 {
        self.ellipsis(face).width
    }

    /// Draws `run` with its line box top-left at `at`, cut with an ellipsis to fit
    /// `max_w` (left-to-right text keeps its start, right-to-left text its start on the right).
    /// Nothing is drawn outside the canvas's clip. Returns the drawn width. A run shaped in
    /// spans keeps its faces and is drawn all in `color`.
    pub fn draw_run(&mut self, c: &mut Canvas, run: &Run, face: Face, at: (i32, i32), color: u32, max_w: i32) -> i32 {
        self.draw_run_inks(c, run, face, at, std::slice::from_ref(&color), max_w)
    }

    /// [`Text::draw_run`] with the inks a run shaped in spans picks its colours from (see
    /// [`Span`]): the first for the line's own text and the ellipsis, the others for the spans
    /// that ask for them. `face` is the line's: its baseline is the line's, every span's too.
    pub fn draw_run_inks(&mut self, c: &mut Canvas, run: &Run, face: Face, at: (i32, i32), inks: &[u32], max_w: i32) -> i32 {
        let (x, y) = at;
        if max_w <= 0 || run.glyphs.is_empty() {
            return 0;
        }
        let baseline = y + self.metrics[face as usize].ascent;
        let look = Look::of(run, inks);
        let color = ink(inks, 0);
        if run.width <= max_w as f32 + 0.01 {
            self.draw_glyphs(c, &run.glyphs, look, x as f32, baseline);
            return run.width.ceil() as i32;
        }
        let ell = self.ellipsis(face);
        let room = max_w as f32 - ell.width;
        // Not even the ellipsis fits: nothing rather than spilling past `max_w`.
        if room < 0.0 {
            return 0;
        }
        if run.rtl {
            // The glyphs at the right end, moved so they end at `max_w`, after the ellipsis.
            let from = run.width - room;
            let first = run.glyphs.iter().position(|g| g.x >= from - 0.01).unwrap_or(run.glyphs.len());
            let kept = &run.glyphs[first..];
            let start = kept.first().map_or(run.width, |g| g.x);
            self.draw_glyphs(c, &ell.glyphs, Look::of(&ell, inks), x as f32, baseline);
            self.draw_glyphs(c, kept, look, x as f32 + ell.width - start, baseline);
            return (ell.width + run.width - start).ceil() as i32;
        }
        let end = run.glyphs.iter().position(|g| g.x + g.w > room + 0.01).unwrap_or(run.glyphs.len());
        let kept = &run.glyphs[..end];
        let pen = kept.last().map_or(0.0, |g| g.x + g.w);
        self.draw_glyphs(c, kept, look, x as f32, baseline);
        self.draw_glyphs(c, &ell.glyphs, Look::One { px: ell.px, color }, x as f32 + pen, baseline);
        (pen + ell.width).ceil() as i32
    }

    fn draw_glyphs(&mut self, c: &mut Canvas, glyphs: &[Glyph], look: Look, x: f32, baseline: i32) {
        let clip = c.clip();
        if clip.is_empty() {
            return;
        }
        for g in glyphs {
            let (px, color) = look.at(g);
            let gx = x + g.x;
            // Wholly left or right of the clip: a glyph is never wider than a few ems.
            if gx > clip.right() as f32 || gx + g.w + px < clip.x as f32 {
                continue;
            }
            let (key, ix, iy) = CacheKey::new(g.font, g.id, px, (gx, baseline as f32 + g.y), fontdb::Weight(g.weight), g.flags);
            if !self.swash.image_cache.contains_key(&key) {
                if self.swash.image_cache.len() >= MAX_GLYPHS {
                    self.swash.image_cache.clear();
                }
                let gamma = self.gamma;
                let image = self.swash.get_image_uncached(&mut self.fs, key).map(|mut img| {
                    if img.content == SwashContent::Mask {
                        for p in &mut img.data {
                            *p = gamma[*p as usize];
                        }
                    }
                    img
                });
                self.swash.image_cache.insert(key, image);
            }
            let Some(img) = self.swash.image_cache.get(&key).and_then(Option::as_ref) else { continue };
            let p = img.placement;
            let (gx, gy, w, h) = (ix + p.left, iy - p.top, p.width as i32, p.height as i32);
            match img.content {
                SwashContent::Mask => c.mask(gx, gy, w, h, &img.data, color),
                SwashContent::Color => c.rgba(gx, gy, w, h, &img.data),
                SwashContent::SubpixelMask => {}
            }
        }
    }

    /// Shapes and draws `s` with its line box top-left at `at`, cut with an ellipsis to fit
    /// `max_w`. Returns the drawn width. A short text is shaped once and kept (see
    /// [`Text::with_run`]).
    pub fn draw(&mut self, c: &mut Canvas, at: (i32, i32), s: &str, face: Face, color: u32, max_w: i32) -> i32 {
        self.with_run(s, face, |t, run| t.draw_run(c, run, face, at, color, max_w))
    }

    /// [`Text::draw`] for a line in spans (see [`Span`]), drawn in `inks`. A short line is
    /// shaped once and kept (see [`Text::with_spans_run`]).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_spans(&mut self, c: &mut Canvas, at: (i32, i32), s: &str, face: Face, spans: &[Span], inks: &[u32], max_w: i32) -> i32 {
        self.with_spans_run(s, face, spans, |t, run| t.draw_run_inks(c, run, face, at, inks, max_w))
    }
}
