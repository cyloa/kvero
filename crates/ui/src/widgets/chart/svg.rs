//! The chart as an SVG document, as last laid out: its picture drawn again through the same
//! painting as its pixels (see `paint`), as shapes and text a vector editor or a browser
//! scales, in the colours of the theme given. The marks are those of the reduction drawn (a
//! few points per pixel column), so a chart of 500,000 points saves as a file of its width.
//! Text is set in the generic sans-serif and monospace faces, at the sizes and places the
//! picture has it, cut where the picture cuts it.

use super::Chart;
use super::paint::Painter;
use crate::canvas::Rect;
use crate::text::{Face, Text};
use crate::theme::Theme;
use crate::widgets::Ui;
use crate::widgets::scrollbar::Scrollbar;
use std::fmt::Write;
use std::time::Instant;

impl Chart {
    /// The chart as an SVG document in the colours of `theme`, at the size it was last drawn,
    /// its text measured with `text` (the one it was drawn with); None before it was drawn, or
    /// while it shows a message instead.
    pub fn svg(&self, text: &mut Text, theme: &Theme) -> Option<String> {
        let (w, h) = self.svg_size()?;
        let mut ui = Ui { text, theme, scale: self.scale, now: Instant::now(), glide: false };
        let mut svg = Svg::new(w, h, theme.bg);
        self.paint_body(&mut svg, &mut ui);
        self.paint_legend(&mut svg, &mut ui);
        Some(svg.finish())
    }

    /// The size the SVG document is written at, the chart's as last laid out; None before it
    /// was drawn, while it shows a message instead, or after a change that has not been drawn
    /// yet. Apart from [`Chart::svg`] as it needs no text, so a test checks it on a machine
    /// without fonts too.
    pub(super) fn svg_size(&self) -> Option<(i32, i32)> {
        let (w, h) = self.layout.size;
        let (generation, view, look) = (self.model.generation, self.view.generation, self.view.look);
        let current = self.shown.is_for(&(generation, view))
            && self.layout.key().is_some_and(|k| k.generation == generation && k.view == view && k.look == look)
            && self.reduced.key().is_some_and(|k| k.generation == generation && k.view == view)
            && self.image.key().is_some_and(|k| k.generation == generation && k.view == view && k.look == look);
        let drawn = w > 0 && h > 0 && self.drawn_now() && self.body().is_some() && current && self.reduced.series.len() == self.data.series.len();
        drawn.then_some((w, h))
    }
}

/// An SVG document being written, `w`x`h` pixels: what the picture's painting draws, as
/// elements. A narrowed clip is a group of its own, closed when the clip is put back.
struct Svg {
    out: String,
    /// The clips narrowed into, the whole picture first.
    clips: Vec<Rect>,
    /// How many clip paths and gradients were defined, which names the next.
    ids: usize,
    /// The colour and opacity of the group of dots open: dots in a row share one.
    dots: Option<(u32, u32)>,
}

impl Svg {
    fn new(w: i32, h: i32, bg: u32) -> Svg {
        let mut out = String::new();
        let _ = writeln!(out, r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#);
        let mut svg = Svg { out, clips: vec![Rect::new(0, 0, w, h)], ids: 0, dots: None };
        svg.fill(Rect::new(0, 0, w, h), bg);
        svg
    }

    /// The document, its groups closed.
    fn finish(mut self) -> String {
        self.end_dots();
        for _ in 1..self.clips.len() {
            self.out.push_str("</g>\n");
        }
        self.out.push_str("</svg>\n");
        self.out
    }

    /// Closes the group of dots open, before anything else is drawn.
    fn end_dots(&mut self) {
        if self.dots.take().is_some() {
            self.out.push_str("</g>\n");
        }
    }

    fn next_id(&mut self) -> usize {
        self.ids += 1;
        self.ids
    }

    /// A `fill` attribute, with its opacity when see-through.
    fn paint_attr(name: &str, color: u32, alpha: u32) -> String {
        if alpha >= 255 { format!(r#"{name}="{}""#, hex(color)) } else { format!(r#"{name}="{}" {name}-opacity="{}""#, hex(color), opacity(alpha)) }
    }

    /// `s` as the picture draws it in `max_w`: whole where it fits, else as much of its start
    /// as fits before an ellipsis; nothing where not even the ellipsis fits. Its width too.
    fn fit(text: &mut Text, s: &str, face: Face, max_w: i32) -> Option<(String, f32)> {
        if max_w <= 0 || s.is_empty() {
            return None;
        }
        let whole = text.measure(s, face);
        if whole <= max_w as f32 + 0.01 {
            return Some((s.to_string(), whole));
        }
        let ell = text.ellipsis_width(face);
        let room = max_w as f32 - ell;
        if room < 0.0 {
            return None;
        }
        // The longest start that fits, found by halving over its characters.
        let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).chain([s.len()]).collect();
        let (mut lo, mut hi) = (0usize, ends.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if text.measure_part(&s[..ends[mid - 1]], face) <= room + 0.01 {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let kept = if lo == 0 { "" } else { &s[..ends[lo - 1]] };
        let w = if kept.is_empty() { 0.0 } else { text.measure_part(kept, face) };
        Some((format!("{kept}…"), w + ell))
    }

    /// A `<text>` element for `s` with its baseline at (x, y).
    fn text_at(&mut self, text: &mut Text, x: f64, y: f64, s: &str, face: Face, color: u32) {
        let family = if face.is_mono() { "monospace" } else { "sans-serif" };
        let weight = if face.is_bold() { r#" font-weight="600""# } else { "" };
        let _ = writeln!(
            self.out,
            r#"<text x="{x:.1}" y="{y:.1}" font-family="{family}" font-size="{:.1}"{weight} fill="{}">{}</text>"#,
            text.px_of(face),
            hex(color),
            esc(s)
        );
    }
}

impl Painter for Svg {
    fn clip(&self) -> Rect {
        *self.clips.last().expect("the whole picture at least")
    }

    fn narrow_clip(&mut self, r: Rect) -> Rect {
        self.end_dots();
        let was = self.clip();
        let now = was.intersect(&r);
        let id = self.next_id();
        let _ = writeln!(
            self.out,
            r#"<clipPath id="c{id}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath><g clip-path="url(#c{id})">"#,
            now.x,
            now.y,
            now.w.max(0),
            now.h.max(0)
        );
        self.clips.push(now);
        was
    }

    fn set_clip(&mut self, was: Rect) {
        self.end_dots();
        if self.clips.len() > 1 {
            self.clips.pop();
            self.out.push_str("</g>\n");
        }
        debug_assert_eq!(self.clip(), was, "a clip put back out of turn");
    }

    fn fill_a(&mut self, r: Rect, color: u32, alpha: u32) {
        self.round_rect_a(r, 0.0, color, alpha);
    }

    fn round_rect_a(&mut self, r: Rect, radius: f32, color: u32, alpha: u32) {
        self.end_dots();
        if r.is_empty() || alpha == 0 {
            return;
        }
        let rad = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0).max(0.0);
        let rx = if rad > 0.0 { format!(r#" rx="{rad:.1}""#) } else { String::new() };
        let _ = writeln!(self.out, r#"<rect x="{}" y="{}" width="{}" height="{}"{rx} {}/>"#, r.x, r.y, r.w, r.h, Svg::paint_attr("fill", color, alpha));
    }

    fn dash(&mut self, r: Rect, along_x: bool, on: i32, off: i32, color: u32, alpha: u32) {
        self.end_dots();
        if r.is_empty() {
            return;
        }
        let (on, off) = (on.max(1), off.max(0));
        let (x1, y1, x2, y2, width) = if along_x {
            (r.x as f64, r.y as f64 + r.h as f64 / 2.0, r.right() as f64, r.y as f64 + r.h as f64 / 2.0, r.h)
        } else {
            (r.x as f64 + r.w as f64 / 2.0, r.y as f64, r.x as f64 + r.w as f64 / 2.0, r.bottom() as f64, r.w)
        };
        let _ = writeln!(
            self.out,
            r#"<line x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" {} stroke-width="{width}" stroke-dasharray="{on} {off}"/>"#,
            Svg::paint_attr("stroke", color, alpha)
        );
    }

    fn lines(&mut self, parts: &[Vec<(f32, f32)>], width: f32, color: u32, alpha: u32) {
        self.end_dots();
        let pts = || parts.iter().flatten();
        if pts().next().is_none() || pts().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
            return;
        }
        let mut d = String::new();
        for part in parts.iter().filter(|p| !p.is_empty()) {
            for (k, &(x, y)) in part.iter().enumerate() {
                let _ = write!(d, "{}{x:.1} {y:.1}", if k == 0 { 'M' } else { 'L' });
            }
            // A part of one point is a dot: a line of no length with round caps.
            if part.len() == 1 {
                let _ = write!(d, "L{:.1} {:.1}", part[0].0, part[0].1);
            }
        }
        let _ = writeln!(
            self.out,
            r#"<path d="{d}" fill="none" {} stroke-width="{width:.1}" stroke-linejoin="round" stroke-linecap="round"/>"#,
            Svg::paint_attr("stroke", color, alpha)
        );
    }

    fn dot(&mut self, at: (f32, f32), d: f32, color: u32, alpha: u32) {
        if self.dots != Some((color, alpha)) {
            self.end_dots();
            let _ = writeln!(self.out, "<g {}>", Svg::paint_attr("fill", color, alpha));
            self.dots = Some((color, alpha));
        }
        let _ = writeln!(self.out, r#"<circle cx="{:.1}" cy="{:.1}" r="{:.1}"/>"#, at.0, at.1, d / 2.0);
    }

    fn polygon(&mut self, pts: &[(f32, f32)], color: u32, alpha: u32) {
        self.end_dots();
        if let Some(d) = outline(pts) {
            let _ = writeln!(self.out, r#"<path d="{d}" {}/>"#, Svg::paint_attr("fill", color, alpha));
        }
    }

    fn gradient_polygon(&mut self, pts: &[(f32, f32)], color: u32, top: (f32, u32), bottom: (f32, u32)) {
        self.end_dots();
        let Some(d) = outline(pts) else { return };
        let id = self.next_id();
        let c = hex(color);
        let _ = writeln!(
            self.out,
            r#"<linearGradient id="g{id}" gradientUnits="userSpaceOnUse" x1="0" y1="{:.1}" x2="0" y2="{:.1}"><stop offset="0" stop-color="{c}" stop-opacity="{}"/><stop offset="1" stop-color="{c}" stop-opacity="{}"/></linearGradient>"#,
            top.0,
            bottom.0,
            opacity(top.1),
            opacity(bottom.1)
        );
        let _ = writeln!(self.out, r#"<path d="{d}" fill="url(#g{id})"/>"#);
    }

    fn text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, max_w: i32) -> i32 {
        self.end_dots();
        let Some((s, w)) = Svg::fit(text, s, face, max_w) else { return 0 };
        let baseline = at.1 + text.metrics(face).ascent;
        self.text_at(text, at.0 as f64, baseline as f64, &s, face, color);
        w.ceil() as i32
    }

    fn turned_text(&mut self, text: &mut Text, at: (i32, i32), s: &str, face: Face, color: u32, bg: u32, len: i32, h: i32) {
        self.end_dots();
        // Turned a quarter counter-clockwise about its line's top left, which goes to the
        // rect's bottom left.
        let _ = writeln!(self.out, r#"<g transform="translate({} {}) rotate(-90)">"#, at.0, at.1 + len);
        self.fill(Rect::new(0, 0, len, h), bg);
        if let Some((s, _)) = Svg::fit(text, s, face, len) {
            let baseline = text.metrics(face).ascent;
            self.text_at(text, 0.0, baseline as f64, &s, face, color);
        }
        self.out.push_str("</g>\n");
    }

    fn scrollbar(&mut self, bar: &Scrollbar, theme: &Theme, _scale: f32) {
        let t = bar.thumb;
        self.round_rect(t, t.w.min(t.h) as f32 / 2.0, theme.scroll);
    }
}

/// A closed path through `pts`; None for fewer than three or for one not finite, which the
/// picture does not fill either.
fn outline(pts: &[(f32, f32)]) -> Option<String> {
    if pts.len() < 3 || pts.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return None;
    }
    let mut d = String::new();
    for (k, &(x, y)) in pts.iter().enumerate() {
        let _ = write!(d, "{}{x:.1} {y:.1}", if k == 0 { 'M' } else { 'L' });
    }
    d.push('Z');
    Some(d)
}

/// `c` as an SVG colour.
fn hex(c: u32) -> String {
    format!("#{:06x}", c & 0xff_ffff)
}

/// An opacity of 255 as SVG has it, from 0 to 1.
fn opacity(alpha: u32) -> String {
    format!("{:.3}", alpha.min(255) as f64 / 255.0)
}

/// `s` with what SVG text cannot hold as it is escaped. Control characters, which a value
/// from the data may hold, become a space, as the picture draws them; XML 1.0 has no form at
/// all for most of them, nor for U+FFFE and U+FFFF, and a file with one is no SVG.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            _ if ch.is_control() => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}
