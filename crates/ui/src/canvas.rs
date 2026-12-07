//! Software rendering: a clipped XRGB8888 canvas with fills, round rects, lines, coverage masks
//! and colour glyphs. Text is drawn by `crate::text`,
//! and the colours to draw with are the theme's rules.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x as f64 && y >= self.y as f64 && x < self.right() as f64 && y < self.bottom() as f64
    }

    pub fn inset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, (self.w - 2 * dx).max(0), (self.h - 2 * dy).max(0))
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        Rect::new(x, y, (self.right().min(o.right()) - x).max(0), (self.bottom().min(o.bottom()) - y).max(0))
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// Blends `src` over `dst` with coverage `a` (0..=255), two channels per multiply.
#[inline]
pub fn blend(dst: u32, src: u32, a: u32) -> u32 {
    let a = a + (a >> 7); // 255 -> 256 so full coverage is exact
    let inv = 256 - a;
    let rb = (((src & 0xff00ff) * a + (dst & 0xff00ff) * inv) >> 8) & 0xff00ff;
    let g = (((src & 0x00ff00) * a + (dst & 0x00ff00) * inv) >> 8) & 0x00ff00;
    rb | g
}

pub struct Canvas<'a> {
    buf: &'a mut [u32],
    w: i32,
    h: i32,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u32], w: i32, h: i32) -> Self {
        assert!(buf.len() >= (w.max(0) * h.max(0)) as usize);
        Canvas { buf, w, h, clip: Rect::new(0, 0, w, h) }
    }

    pub fn set_clip(&mut self, r: Rect) {
        self.clip = r.intersect(&Rect::new(0, 0, self.w, self.h));
    }

    /// Narrows the clip to `r`, within what it is; returns what it was, for `set_clip`.
    pub fn narrow_clip(&mut self, r: Rect) -> Rect {
        let was = self.clip;
        self.clip = r.intersect(&was);
        was
    }

    pub fn reset_clip(&mut self) {
        self.clip = Rect::new(0, 0, self.w, self.h);
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        let r = r.intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let o = (y * self.w) as usize;
            self.buf[o + r.x as usize..o + r.right() as usize].fill(color);
        }
    }

    /// Fills with `color` at opacity `alpha` (0..=255).
    pub fn fill_a(&mut self, r: Rect, color: u32, alpha: u32) {
        if alpha >= 255 {
            return self.fill(r, color);
        }
        let r = r.intersect(&self.clip);
        if r.is_empty() || alpha == 0 {
            return;
        }
        for y in r.y..r.bottom() {
            let o = (y * self.w) as usize;
            for d in &mut self.buf[o + r.x as usize..o + r.right() as usize] {
                *d = blend(*d, color, alpha);
            }
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, color: u32, a: u32) {
        if a == 0 || !self.clip.contains(x as f64, y as f64) {
            return;
        }
        let d = &mut self.buf[(y * self.w + x) as usize];
        *d = if a >= 255 { color } else { blend(*d, color, a) };
    }

    /// Draws an 8-bit coverage mask of size `w`x`h` at (`x`, `y`).
    pub fn mask(&mut self, x: i32, y: i32, w: i32, h: i32, cov: &[u8], color: u32) {
        let r = Rect::new(x, y, w, h).intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        for py in r.y..r.bottom() {
            let src = ((py - y) * w) as usize;
            let dst = (py * self.w) as usize;
            for px in r.x..r.right() {
                let a = cov[src + (px - x) as usize] as u32;
                if a != 0 {
                    let d = &mut self.buf[dst + px as usize];
                    *d = if a == 255 { color } else { blend(*d, color, a) };
                }
            }
        }
    }

    /// Anti-aliased line segment with round caps, coverage from distance to the segment.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        let clip = self.clip;
        segment_cover(a, b, width, clip, |x, y, cov| self.blend_px(x, y, color, cov));
    }

    /// [`Canvas::line`] at opacity `alpha` (0..=255): a see-through dot, as a scatter chart's
    /// dots are so that where they crowd the colour deepens.
    pub fn line_a(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32, alpha: u32) {
        let (clip, alpha) = (self.clip, alpha.min(255));
        segment_cover(a, b, width, clip, |x, y, cov| self.blend_px(x, y, color, (cov * alpha + 127) / 255));
    }

    /// A dashed line one rect thick along `r`: across it (`along_x`) or down it, `on` pixels
    /// drawn and `off` left out in turn, at opacity `alpha`. A chart's crosshair and reference
    /// lines, which should read as guides rather than data.
    pub fn dash(&mut self, r: Rect, along_x: bool, on: i32, off: i32, color: u32, alpha: u32) {
        let (on, off) = (on.max(1), off.max(0));
        let (start, end) = if along_x { (r.x, r.right()) } else { (r.y, r.bottom()) };
        let mut p = start;
        while p < end {
            let len = on.min(end - p);
            let piece = if along_x { Rect::new(p, r.y, len, r.h) } else { Rect::new(r.x, p, r.w, len) };
            self.fill_a(piece, color, alpha);
            p += on + off;
        }
    }

    /// The line through `pts` as one stroke of `width`, with round caps and round joints. Each
    /// pixel is blended once, with the most any segment covers it: drawn segment by segment
    /// with [`Canvas::line`], the pixels where two segments meet are blended twice, which shows
    /// as beads along a thin or many-jointed line (a chart's series).
    pub fn polyline(&mut self, pts: &[(f32, f32)], width: f32, color: u32) {
        self.polylines(&[pts], width, color);
    }

    /// The lines through each of `parts` as one stroke, as [`Canvas::polyline`] draws one: a
    /// line cut into parts where it leaves the box it was clipped to and comes back (a chart's
    /// series zoomed into), each pixel blended once where the parts come near each other. A
    /// part of one point is a dot.
    pub fn polylines<P: AsRef<[(f32, f32)]>>(&mut self, parts: &[P], width: f32, color: u32) {
        self.polylines_a(parts, width, color, 255);
    }

    /// [`Canvas::polylines`] at opacity `alpha` (0..=255): each pixel still blended once, so a
    /// faint line (the run before, under a chart's series) has no darker joints.
    pub fn polylines_a<P: AsRef<[(f32, f32)]>>(&mut self, parts: &[P], width: f32, color: u32, alpha: u32) {
        let alpha = alpha.min(255);
        let pts = || parts.iter().flat_map(|p| p.as_ref().iter().copied());
        if pts().next().is_none() || pts().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
            return;
        }
        let reach = width * 0.5 + 1.0;
        let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for (x, y) in pts() {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let bounds = cover_box((x0 - reach, y0 - reach), (x1 + reach, y1 + reach), self.clip);
        if bounds.is_empty() {
            return;
        }
        // The coverage of the whole stroke over its box, and per row the pixels it touches, so
        // only those are blended (a line across a chart has a tall box and thin rows).
        let (w, h) = (bounds.w as usize, bounds.h as usize);
        let mut cover = vec![0u8; w * h];
        let mut rows = vec![(i32::MAX, i32::MIN); h];
        for part in parts {
            let part = part.as_ref();
            let Some(&first) = part.first() else { continue };
            let one = [first, first];
            let segments = if part.len() == 1 { one.windows(2) } else { part.windows(2) };
            for seg in segments {
                segment_cover(seg[0], seg[1], width, bounds, |x, y, cov| {
                    let (cx, cy) = ((x - bounds.x) as usize, (y - bounds.y) as usize);
                    let c = &mut cover[cy * w + cx];
                    *c = (*c).max(cov as u8);
                    let row = &mut rows[cy];
                    *row = (row.0.min(x), row.1.max(x));
                });
            }
        }
        for (cy, &(from, to)) in rows.iter().enumerate() {
            let y = bounds.y + cy as i32;
            let o = (y * self.w) as usize;
            for x in from..=to {
                let a = cover[cy * w + (x - bounds.x) as usize] as u32 * alpha / 255;
                if a != 0 {
                    let d = &mut self.buf[o + x as usize];
                    *d = if a >= 255 { color } else { blend(*d, color, a) };
                }
            }
        }
    }

    /// Fills the polygon through `pts` (closed back to the first point) at opacity `alpha`
    /// (0..=255), anti-aliased by how much of each pixel lies inside. Where the outline crosses
    /// itself, as an area chart's line crossing its baseline does, every part counts as inside
    /// once, and every pixel is blended once.
    ///
    /// Each row adds up the signed area the edges leave in its cells and sweeps it from the
    /// left: the running sum is how much of a pixel is inside (the accumulation rasterizers of
    /// font renderers use), so the cost is the edges crossing a row plus the pixels inside.
    pub fn fill_polygon(&mut self, pts: &[(f32, f32)], color: u32, alpha: u32) {
        self.fill_polygon_with(pts, color, |_| alpha);
    }

    /// Fills the polygon through `pts` as [`Canvas::fill_polygon`] does, its opacity going
    /// from `top.1` at row `top.0` to `bottom.1` at row `bottom.0` (and held past them): an area
    /// chart's fill, strong at its line and fading towards its base, so overlapping areas stay
    /// apart instead of going muddy.
    pub fn fill_polygon_gradient(&mut self, pts: &[(f32, f32)], color: u32, top: (f32, u32), bottom: (f32, u32)) {
        let span = bottom.0 - top.0;
        self.fill_polygon_with(pts, color, |y| {
            let t = if span.abs() < 1e-3 { 0.0 } else { ((y as f32 + 0.5 - top.0) / span).clamp(0.0, 1.0) };
            (top.1 as f32 + (bottom.1 as f32 - top.1 as f32) * t).round() as u32
        });
    }

    /// The fill of [`Canvas::fill_polygon`], at the opacity `alpha_of(row)` gives each row.
    fn fill_polygon_with(&mut self, pts: &[(f32, f32)], color: u32, alpha_of: impl Fn(i32) -> u32) {
        if pts.len() < 3 || pts.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in pts {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let clip = self.clip;
        let (bx0, bx1) = ((x0.floor() as i32).max(clip.x), (x1.ceil() as i32).min(clip.right()));
        let (by0, by1) = ((y0.floor() as i32).max(clip.y), (y1.ceil() as i32).min(clip.bottom()));
        if bx0 >= bx1 || by0 >= by1 {
            return;
        }
        // The edges going down, with +1 for those drawn downwards and -1 for those upwards,
        // in the order of their tops. Level edges add no area.
        let mut edges: Vec<FillEdge> = Vec::with_capacity(pts.len());
        for (i, &a) in pts.iter().enumerate() {
            let b = pts[(i + 1) % pts.len()];
            if a.1 == b.1 {
                continue;
            }
            let (top, bot, dir) = if a.1 < b.1 { (a, b, 1.0) } else { (b, a, -1.0) };
            if bot.1 <= by0 as f32 || top.1 >= by1 as f32 {
                continue;
            }
            edges.push(FillEdge { x0: top.0 - bx0 as f32, y0: top.1, y1: bot.1, dxdy: (bot.0 - top.0) / (bot.1 - top.1), dir });
        }
        edges.sort_by(|a, b| a.y0.total_cmp(&b.y0));
        let w = (bx1 - bx0) as usize;
        let mut acc = vec![0f32; w + 2];
        let mut active: Vec<usize> = Vec::new();
        let mut next = 0;
        for y in by0..by1 {
            let alpha = alpha_of(y).min(255) as f32;
            let (top, bot) = (y as f32, y as f32 + 1.0);
            while next < edges.len() && edges[next].y0 < bot {
                active.push(next);
                next += 1;
            }
            active.retain(|&i| edges[i].y1 > top);
            let (mut lo, mut hi) = (usize::MAX, 0usize);
            for &i in &active {
                let e = &edges[i];
                let (ya, yb) = (e.y0.max(top), e.y1.min(bot));
                if yb > ya {
                    let (xa, xb) = (e.x0 + (ya - e.y0) * e.dxdy, e.x0 + (yb - e.y0) * e.dxdy);
                    deposit(&mut acc, w as f32, xa, xb, (yb - ya) * e.dir, &mut lo, &mut hi);
                }
            }
            if lo > hi {
                continue;
            }
            let o = (y * self.w + bx0) as usize;
            let mut sum = 0.0f32;
            for (k, cell) in acc[lo.min(w)..w].iter_mut().enumerate() {
                let cx = lo + k;
                if cx <= hi {
                    sum += *cell;
                    *cell = 0.0;
                } else if sum.abs() < 1.0 / 512.0 {
                    break;
                }
                let a = (sum.abs().min(1.0) * alpha + 0.5) as u32;
                if a != 0 {
                    let d = &mut self.buf[o + cx];
                    *d = if a >= 255 { color } else { blend(*d, color, a) };
                }
            }
            // The sweep emptied the cells it passed; the two past the last pixel it never reads.
            acc[w..].fill(0.0);
        }
    }

    /// Copies `w`x`h` pixels, row after row in `src`, to (`x`, `y`): a picture drawn before
    /// and kept, as a chart keeps its plot between frames.
    pub fn blit(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32]) {
        let r = Rect::new(x, y, w, h).intersect(&self.clip);
        if r.is_empty() || src.len() < (w * h) as usize {
            return;
        }
        for py in r.y..r.bottom() {
            let s = ((py - y) * w + r.x - x) as usize;
            let d = (py * self.w + r.x) as usize;
            self.buf[d..d + r.w as usize].copy_from_slice(&src[s..s + r.w as usize]);
        }
    }

    /// Copies `w`x`h` pixels, row after row in `src`, turned a quarter counter-clockwise, to
    /// (`x`, `y`), where they take `h` columns and `w` rows: a line of text drawn on its own
    /// reads upward then, as the names under a narrow chart's columns do. The first column of
    /// `src` ends up in the bottom row.
    pub fn blit_turned(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32]) {
        let r = Rect::new(x, y, h, w).intersect(&self.clip);
        if r.is_empty() || src.len() < (w * h) as usize {
            return;
        }
        for py in r.y..r.bottom() {
            // A row here is a column of `src`, counted from its right end.
            let sx = w - 1 - (py - y);
            let d = (py * self.w) as usize;
            for px in r.x..r.right() {
                let sy = px - x;
                self.buf[d + px as usize] = src[(sy * w + sx) as usize];
            }
        }
    }

    /// Draws `w`x`h` pixels of straight-alpha RGBA bytes (a colour glyph, as an emoji font's
    /// bitmap) at (`x`, `y`).
    pub fn rgba(&mut self, x: i32, y: i32, w: i32, h: i32, bytes: &[u8]) {
        let r = Rect::new(x, y, w, h).intersect(&self.clip);
        if r.is_empty() || bytes.len() < (w * h * 4) as usize {
            return;
        }
        for py in r.y..r.bottom() {
            let src = (((py - y) * w + r.x - x) * 4) as usize;
            let dst = (py * self.w + r.x) as usize;
            for (d, p) in self.buf[dst..dst + r.w as usize].iter_mut().zip(bytes[src..].as_chunks::<4>().0) {
                let a = p[3] as u32;
                if a != 0 {
                    let c = (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32;
                    *d = if a == 255 { c } else { blend(*d, c, a) };
                }
            }
        }
    }

    /// The clip drawing is limited to.
    pub fn clip(&self) -> Rect {
        self.clip
    }

    pub fn width(&self) -> i32 {
        self.w
    }

    pub fn height(&self) -> i32 {
        self.h
    }

    pub fn round_rect(&mut self, r: Rect, radius: f32, color: u32) {
        self.round_rect_a(r, radius, color, 255);
    }

    /// Rounded rectangle at opacity `alpha` (0..=255).
    pub fn round_rect_a(&mut self, r: Rect, radius: f32, color: u32, alpha: u32) {
        if r.is_empty() {
            return;
        }
        let rad = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0).max(0.0);
        let ri = rad.ceil() as i32;
        if ri == 0 {
            self.fill_a(r, color, alpha);
            return;
        }
        // Corner boxes left/top and right/bottom. For odd sizes `ri` can pass the middle, so
        // the second box takes only what the first left: every pixel is blended once.
        let (cl, ct) = (ri.min(r.w / 2), ri.min(r.h / 2));
        let (cr, cb) = (ri.min(r.w - cl), ri.min(r.h - ct));
        self.fill_a(Rect::new(r.x, r.y + ct, r.w, r.h - ct - cb), color, alpha);
        self.fill_a(Rect::new(r.x + cl, r.y, r.w - cl - cr, ct), color, alpha);
        self.fill_a(Rect::new(r.x + cl, r.bottom() - cb, r.w - cl - cr, cb), color, alpha);
        let (l, t) = (r.x as f32 + rad, r.y as f32 + rad);
        let (rt, b) = (r.right() as f32 - rad, r.bottom() as f32 - rad);
        let corners = [
            Rect::new(r.x, r.y, cl, ct),
            Rect::new(r.right() - cr, r.y, cr, ct),
            Rect::new(r.x, r.bottom() - cb, cl, cb),
            Rect::new(r.right() - cr, r.bottom() - cb, cr, cb),
        ];
        for k in corners {
            for y in k.y..k.bottom() {
                for x in k.x..k.right() {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    let dx = (l - px).max(px - rt).max(0.0);
                    let dy = (t - py).max(py - b).max(0.0);
                    let cov = (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                    self.blend_px(x, y, color, (cov * alpha.min(255) as f32) as u32);
                }
            }
        }
    }
}

/// Calls `put(x, y, coverage)` (coverage 1..=255) for the pixels within `clip` that the segment
/// from `a` to `b`, `width` wide with round caps, covers: coverage from each pixel centre's
/// distance to the segment. [`Canvas::line`] blends them, [`Canvas::polyline`] keeps the most
/// per pixel.
fn segment_cover(a: (f32, f32), b: (f32, f32), width: f32, clip: Rect, mut put: impl FnMut(i32, i32, u32)) {
    let r = width * 0.5;
    let bounds = cover_box((a.0.min(b.0) - r - 1.0, a.1.min(b.1) - r - 1.0), (a.0.max(b.0) + r + 1.0, a.1.max(b.1) + r + 1.0), clip);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    // Per row, only the pixels near the line through it: a slanted line's box is mostly
    // pixels too far from it to be touched.
    let reach = r + 0.5 + SPAN_SLACK;
    let sides = Edge::new(a, b).map(|e| [e, e.flipped()]);
    for y in bounds.y..bounds.bottom() {
        let (from, to) = match &sides {
            Some(sides) => span(sides, y as f32 + 0.5, -reach, bounds),
            None => (bounds.x, bounds.right()),
        };
        for x in from..to {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let (qx, qy) = (a.0 + t * dx - px, a.1 + t * dy - py);
            let cov = ((r + 0.5 - (qx * qx + qy * qy).sqrt()).clamp(0.0, 1.0) * 255.0) as u32;
            if cov != 0 {
                put(x, y, cov);
            }
        }
    }
}

/// The pixels from `lo` to `hi` (out to whole pixels) within `clip`, cut to it before they are
/// made whole numbers: a mark far off the canvas (a chart zoomed deep, its next point billions
/// of pixels away) neither overflows an `i32` nor makes a box wider than the clip.
fn cover_box(lo: (f32, f32), hi: (f32, f32), clip: Rect) -> Rect {
    let fit = |v: f32, from: i32, to: i32| if v.is_nan() { from } else { v.max(from as f32).min(to as f32) as i32 };
    let (x0, x1) = (fit(lo.0.floor(), clip.x, clip.right()), fit(hi.0.ceil(), clip.x, clip.right()));
    let (y0, y1) = (fit(lo.1.floor(), clip.y, clip.bottom()), fit(hi.1.ceil(), clip.y, clip.bottom()));
    Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// An edge of a polygon being filled, from its top down: x at the top (from the left of the
/// fill's box), the top and bottom y, the step in x per pixel down, and +1 or -1 for which way
/// the outline goes along it.
struct FillEdge {
    x0: f32,
    y0: f32,
    y1: f32,
    dxdy: f32,
    dir: f32,
}

/// Adds to `acc`, the cells of one row of a fill `w` pixels wide, the area left by the part of
/// an edge that crosses the row from `xa` (at its top) to `xb`, `d` being how far it goes
/// down in the row (negative going up). The running sum of the cells is how much of each pixel
/// is inside. A part left of the fill adds all of `d` to the first cell (every pixel is right
/// of it); a part right of it changes none that is read. `lo` and `hi` grow to the cells
/// written.
fn deposit(acc: &mut [f32], w: f32, xa: f32, xb: f32, d: f32, lo: &mut usize, hi: &mut usize) {
    let (l, r) = (xa.min(xb), xa.max(xb));
    if l >= w {
        return;
    }
    if r <= 0.0 {
        acc[0] += d;
        *lo = 0;
        return;
    }
    let (mut xa, mut xb, mut d) = (xa, xb, d);
    if l < 0.0 || r > w {
        // The shares of the part left of 0 and right of w, by where the edge crosses them.
        let t = |x: f32| ((x - xa) / (xb - xa)).clamp(0.0, 1.0);
        let left = if xa < xb { t(0.0) } else { 1.0 - t(0.0) };
        let right = if xa < xb { 1.0 - t(w) } else { t(w) };
        if left > 0.0 {
            acc[0] += d * left;
            *lo = 0;
        }
        d *= 1.0 - left - right;
        (xa, xb) = (xa.clamp(0.0, w), xb.clamp(0.0, w));
    }
    let (x0, x1) = (xa.min(xb), xa.max(xb));
    let x0f = x0.floor();
    let x0i = x0f as usize;
    let x1c = x1.ceil();
    let x1i = x1c as usize;
    *lo = (*lo).min(x0i);
    if x1i <= x0i + 1 {
        // Within one pixel: split by where its middle falls.
        let xm = 0.5 * (xa + xb) - x0f;
        acc[x0i] += d - d * xm;
        acc[x0i + 1] += d * xm;
        *hi = (*hi).max(x0i + 1);
        return;
    }
    // Across pixels: the triangle in the first, a slope's worth in each between, the rest in
    // the last.
    let s = (x1 - x0).recip();
    let x0r = x0 - x0f;
    let a0 = 0.5 * s * (1.0 - x0r) * (1.0 - x0r);
    let x1r = x1 - x1c + 1.0;
    let am = 0.5 * s * x1r * x1r;
    acc[x0i] += d * a0;
    if x1i == x0i + 2 {
        acc[x0i + 1] += d * (1.0 - a0 - am);
    } else {
        let a1 = s * (1.5 - x0r);
        acc[x0i + 1] += d * (a1 - a0);
        for c in &mut acc[x0i + 2..x1i - 1] {
            *c += d * s;
        }
        let a2 = a1 + (x1i - x0i - 3) as f32 * s;
        acc[x1i - 1] += d * (1.0 - a2 - am);
    }
    acc[x1i] += d * am;
    *hi = (*hi).max(x1i);
}

/// How far, in pixels, a pixel must be past a coverage bound to be left alone without being
/// measured: well above the rounding of either side's arithmetic (under 0.001).
const SPAN_SLACK: f32 = 0.25;

/// The line through a segment from (ax, ay) along (dx, dy), as the signed distance
/// `nx * (x - ax) + ny * (y - ay)` from it: positive on the side `(-dy, dx)` points to, or the
/// other once flipped.
#[derive(Clone, Copy, Default)]
struct Edge {
    nx: f32,
    ny: f32,
    ax: f32,
    ay: f32,
}

impl Edge {
    /// None for a segment too short to have a direction.
    fn new(a: (f32, f32), b: (f32, f32)) -> Option<Edge> {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        (len > 1e-3).then(|| Edge { nx: -dy / len, ny: dx / len, ax: a.0, ay: a.1 })
    }

    fn flipped(self) -> Edge {
        Edge { nx: -self.nx, ny: -self.ny, ..self }
    }
}

/// The pixels of row `py` (a pixel center) within `bounds` whose centers are at least `at`
/// from every edge, as a range `from..to` (empty when `from == to`).
fn span(edges: &[Edge], py: f32, at: f32, bounds: Rect) -> (i32, i32) {
    let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
    for e in edges {
        let (l, h) = between(e.nx, e.ny * (py - e.ay) - e.nx * e.ax, at, f32::INFINITY);
        (lo, hi) = (lo.max(l), hi.min(h));
    }
    pixels(lo, hi, bounds)
}

/// Where on a row `lo <= alpha * x + beta <= hi` holds, as the x from..to (empty when from is
/// past to).
fn between(alpha: f32, beta: f32, lo: f32, hi: f32) -> (f32, f32) {
    if alpha.abs() < 1e-6 {
        // Level with the row: all of it or none.
        return if lo <= beta && beta <= hi { (f32::NEG_INFINITY, f32::INFINITY) } else { (f32::INFINITY, f32::NEG_INFINITY) };
    }
    let (a, b) = ((lo - beta) / alpha, (hi - beta) / alpha);
    (a.min(b), a.max(b))
}

/// The pixels within `bounds` whose centers (x + 0.5) are in `lo..=hi`, as `from..to`.
fn pixels(lo: f32, hi: f32, bounds: Rect) -> (i32, i32) {
    let from = (lo - 0.5).ceil().max(bounds.x as f32).min(bounds.right() as f32) as i32;
    let to = ((hi - 0.5).floor() + 1.0).min(bounds.right() as f32).max(from as f32) as i32;
    (from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pixel is blended once: at a low alpha none ends up brighter than one blend, and
    /// the inside gets exactly one.
    #[test]
    fn round_rects_blend_each_pixel_once() {
        let once = blend(0, 0xffffff, 18);
        for (w, h) in [(5, 5), (7, 4), (9, 3), (12, 7), (1, 1), (2, 6)] {
            for radius in [0.0, 0.4, 1.5, 2.0, 2.5, 3.0, 10.0] {
                let mut buf = vec![0u32; 16 * 16];
                let mut c = Canvas::new(&mut buf, 16, 16);
                c.round_rect_a(Rect::new(2, 3, w, h), radius, 0xffffff, 18);
                for (i, &p) in buf.iter().enumerate() {
                    assert!(p <= once, "{w}x{h} r{radius}: pixel {i} blended twice");
                }
                if w > 1 && h > 1 {
                    assert_eq!(buf[(3 + h / 2) as usize * 16 + 2 + w as usize / 2], once, "{w}x{h} r{radius}: middle");
                }
            }
        }
    }

    /// `Canvas::line` as it was before it skipped pixels.
    fn line_measured(c: &mut Canvas, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        let r = width * 0.5;
        let x0 = (a.0.min(b.0) - r - 1.0).floor() as i32;
        let x1 = (a.0.max(b.0) + r + 1.0).ceil() as i32;
        let y0 = (a.1.min(b.1) - r - 1.0).floor() as i32;
        let y1 = (a.1.max(b.1) + r + 1.0).ceil() as i32;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let bounds = Rect::new(x0, y0, x1 - x0, y1 - y0).intersect(&c.clip);
        for y in bounds.y..bounds.bottom() {
            for x in bounds.x..bounds.right() {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (qx, qy) = (a.0 + t * dx - px, a.1 + t * dy - py);
                let cov = (r + 0.5 - (qx * qx + qy * qy).sqrt()).clamp(0.0, 1.0);
                c.blend_px(x, y, color, (cov * 255.0) as u32);
            }
        }
    }

    /// Draws with `fast` and `measured` on the same background and compares every pixel.
    /// `bufs` holds the background and two canvases, reused from call to call: the test makes
    /// thousands of comparisons, and in a debug build building the background and comparing
    /// pixel by pixel took longer than the drawing.
    fn same_pixels(bufs: &mut [Vec<u32>; 3], what: impl Fn() -> String, clip: Rect, fast: impl Fn(&mut Canvas), measured: impl Fn(&mut Canvas)) {
        let (w, h) = (300, 240);
        let [background, a, b] = bufs;
        if background.is_empty() {
            *background = (0..w * h).map(|i| (i as u32).wrapping_mul(2654435761) & 0xffffff).collect();
        }
        a.clone_from(background);
        b.clone_from(background);
        for (buf, draw) in [(&mut *a, &fast as &dyn Fn(&mut Canvas)), (&mut *b, &measured)] {
            let mut c = Canvas::new(buf, w, h);
            c.set_clip(clip);
            draw(&mut c);
        }
        if a != b
            && let Some(i) = (0..a.len()).find(|&i| a[i] != b[i])
        {
            panic!("{}: pixel ({}, {}) is {:06x}, measured {:06x}", what(), i as i32 % w, i as i32 / w, a[i], b[i]);
        }
    }

    /// Skipping the pixels surely outside a line changes none, on the canvas or partly or wholly
    /// off it.
    #[test]
    fn lines_skip_no_pixel_that_measuring_would_change() {
        let mut seed = 0x2545f491u32;
        let mut rnd = move |lo: f32, hi: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            lo + (hi - lo) * (seed as f32 / u32::MAX as f32)
        };
        let color = 0x3a7bd5;
        let full = Rect::new(0, 0, 300, 240);
        // The cases are drawn from one sequence of random numbers, then compared on a few
        // threads: each comparison copies and compares whole canvases, which takes a while in a
        // debug build.
        struct Case {
            clip: Rect,
            line: ((f32, f32), (f32, f32), f32),
        }
        let mut cases = Vec::with_capacity(3000);
        for i in 0..3000 {
            // Any size anywhere, so also off the canvas, which leaves it empty.
            let clip =
                if i % 4 == 0 { Rect::new(rnd(-100.0, 350.0) as i32, rnd(-80.0, 280.0) as i32, rnd(0.0, 200.0) as i32, rnd(0.0, 160.0) as i32) } else { full };
            // Also across the canvas's edges and past them, level, and of no length.
            let (a, b) = ((rnd(-30.0, 330.0), rnd(-30.0, 270.0)), (rnd(-30.0, 330.0), rnd(-30.0, 270.0)));
            let b = if i % 7 == 0 {
                (a.0 + rnd(-1.0, 1.0), a.1)
            } else if i % 11 == 0 {
                a
            } else {
                b
            };
            let width = rnd(0.5, 12.0);
            cases.push(Case { clip, line: (a, b, width) });
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
        std::thread::scope(|s| {
            for chunk in cases.chunks(cases.len().div_ceil(threads)) {
                s.spawn(move || {
                    let mut bufs = [Vec::new(), Vec::new(), Vec::new()];
                    for case in chunk {
                        let (a, b, width) = case.line;
                        let what = || format!("line {a:?} to {b:?}, {width} wide");
                        same_pixels(&mut bufs, what, case.clip, |c| c.line(a, b, width, color), |c| line_measured(c, a, b, width, color));
                    }
                });
            }
        });
    }

    /// The coverage (0..=255) a white fill left on black.
    fn coverage(buf: &[u32]) -> Vec<u32> {
        buf.iter().map(|p| p & 0xff).collect()
    }

    /// A rectangle on whole pixels fills exactly its pixels; on half pixels its edges are half
    /// covered and its corners a quarter. A triangle covers its area.
    #[test]
    fn polygons_cover_their_area() {
        let mut buf = vec![0u32; 20 * 20];
        let mut c = Canvas::new(&mut buf, 20, 20);
        c.fill_polygon(&[(2.0, 3.0), (12.0, 3.0), (12.0, 9.0), (2.0, 9.0)], 0xffffff, 255);
        for y in 0..20 {
            for x in 0..20 {
                let inside = (2..12).contains(&x) && (3..9).contains(&y);
                assert_eq!(buf[y * 20 + x], if inside { 0xffffff } else { 0 }, "({x}, {y})");
            }
        }
        let mut buf = vec![0u32; 20 * 20];
        let mut c = Canvas::new(&mut buf, 20, 20);
        c.fill_polygon(&[(2.5, 3.5), (12.5, 3.5), (12.5, 9.5), (2.5, 9.5)], 0xffffff, 255);
        let cov = coverage(&buf);
        assert_eq!(cov[5 * 20 + 6], 255);
        assert!((cov[3 * 20 + 6] as i32 - 128).abs() <= 1, "top edge {}", cov[3 * 20 + 6]);
        assert!((cov[5 * 20 + 2] as i32 - 128).abs() <= 1, "left edge {}", cov[5 * 20 + 2]);
        assert!((cov[3 * 20 + 2] as i32 - 64).abs() <= 1, "corner {}", cov[3 * 20 + 2]);
        let mut buf = vec![0u32; 64 * 64];
        let mut c = Canvas::new(&mut buf, 64, 64);
        c.fill_polygon(&[(3.3, 4.1), (60.2, 20.7), (17.9, 58.4)], 0xffffff, 255);
        let area: f64 = coverage(&buf).iter().map(|&a| a as f64 / 255.0).sum();
        let want = 0.5 * ((60.2f64 - 3.3) * (58.4 - 4.1) - (17.9 - 3.3) * (20.7 - 4.1)).abs();
        assert!((area - want).abs() < want * 0.005, "area {area}, want {want}");
    }

    /// An outline that crosses itself (an area's line crossing its baseline) fills both lobes,
    /// and a fill at a low alpha blends every pixel once.
    #[test]
    fn polygons_cross_themselves_and_blend_once() {
        let mut buf = vec![0u32; 40 * 20];
        let mut c = Canvas::new(&mut buf, 40, 20);
        // A bow tie: from the top left to the bottom right and back along the other diagonal.
        c.fill_polygon(&[(0.0, 0.0), (40.0, 20.0), (40.0, 0.0), (0.0, 20.0)], 0xffffff, 255);
        let cov = coverage(&buf);
        assert_eq!((cov[10 * 40 + 2], cov[10 * 40 + 37]), (255, 255), "both lobes");
        assert_eq!((cov[2 * 40 + 20], cov[17 * 40 + 20]), (0, 0), "nothing between them");
        let once = blend(0, 0xffffff, 40);
        let mut buf = vec![0u32; 40 * 40];
        let mut c = Canvas::new(&mut buf, 40, 40);
        c.fill_polygon(&[(1.2, 1.7), (38.6, 3.3), (20.5, 38.1), (30.0, 10.0), (5.0, 30.0)], 0xffffff, 40);
        assert!(buf.iter().all(|&p| p <= once));
        assert!(buf.contains(&once));
    }

    /// A fill partly outside the clip draws inside it what it would draw unclipped, and
    /// nothing outside.
    #[test]
    fn polygons_keep_to_the_clip() {
        let pts = [(-15.3, 2.2), (30.7, -8.1), (44.4, 35.9), (3.1, 27.5)];
        let mut whole = vec![0u32; 40 * 30];
        Canvas::new(&mut whole, 40, 30).fill_polygon(&pts, 0xffffff, 255);
        let clip = Rect::new(5, 4, 22, 17);
        let mut part = vec![0u32; 40 * 30];
        let mut c = Canvas::new(&mut part, 40, 30);
        c.set_clip(clip);
        c.fill_polygon(&pts, 0xffffff, 255);
        for y in 0..30 {
            for x in 0..40 {
                let i = (y * 40 + x) as usize;
                let want = if clip.contains(x as f64, y as f64) { whole[i] & 0xff } else { 0 };
                assert!((part[i] & 0xff).abs_diff(want) <= 1, "({x}, {y}): {:06x}, {want:02x}", part[i]);
            }
        }
    }

    /// A polyline covers each pixel as much as the segment nearest it does, joints included:
    /// on black in white, each pixel is the brightest any one segment leaves.
    #[test]
    fn polylines_blend_joints_once() {
        let pts = [(3.0, 30.0), (12.5, 4.2), (20.0, 33.0), (27.3, 6.0), (27.3, 6.0), (36.0, 20.0), (44.0, 19.0)];
        for width in [1.0, 1.5, 2.0, 4.5] {
            let mut joined = vec![0u32; 50 * 40];
            Canvas::new(&mut joined, 50, 40).polyline(&pts, width, 0xffffff);
            let mut brightest = vec![0u32; 50 * 40];
            for seg in pts.windows(2) {
                let mut one = vec![0u32; 50 * 40];
                Canvas::new(&mut one, 50, 40).line(seg[0], seg[1], width, 0xffffff);
                for (b, o) in brightest.iter_mut().zip(&one) {
                    *b = (*b).max(*o);
                }
            }
            assert_eq!(joined, brightest, "{width} wide");
        }
    }

    /// A kept picture is copied where it goes, cut to the clip.
    #[test]
    fn blits_copy_within_the_clip() {
        let src: Vec<u32> = (0..12).collect();
        let mut buf = vec![99u32; 6 * 5];
        let mut c = Canvas::new(&mut buf, 6, 5);
        c.set_clip(Rect::new(0, 0, 4, 5));
        c.blit(1, 2, 4, 3, &src);
        assert_eq!(&buf[2 * 6..3 * 6], &[99, 0, 1, 2, 99, 99]);
        assert_eq!(&buf[4 * 6..5 * 6], &[99, 8, 9, 10, 99, 99]);
        assert_eq!(&buf[..6], &[99; 6]);
    }

    /// Turned, the first row of the picture is the left column read upward, and the clip cuts
    /// it as it cuts a blit.
    #[test]
    fn turned_blits_read_upward() {
        // 3 wide, 2 high: 0 1 2 / 3 4 5.
        let src: Vec<u32> = (0..6).collect();
        let mut buf = vec![99u32; 4 * 4];
        let mut c = Canvas::new(&mut buf, 4, 4);
        c.blit_turned(1, 0, 3, 2, &src);
        assert_eq!(&buf[..4], &[99, 2, 5, 99]);
        assert_eq!(&buf[4..8], &[99, 1, 4, 99]);
        assert_eq!(&buf[8..12], &[99, 0, 3, 99]);
        assert_eq!(&buf[12..], &[99; 4]);
        let mut buf = vec![99u32; 4 * 4];
        let mut c = Canvas::new(&mut buf, 4, 4);
        c.set_clip(Rect::new(0, 1, 4, 3));
        c.blit_turned(1, 0, 3, 2, &src);
        assert_eq!(&buf[..4], &[99; 4]);
        assert_eq!(&buf[4..8], &[99, 1, 4, 99]);
    }
}
