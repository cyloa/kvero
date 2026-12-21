//! A pie: one series' values as the slices of a ring, with the legend beside it listing the
//! slices. The slices as the legend's items (their names, values and shares), its layout, its
//! wedges, picking a slice and stepping through them, the ring drawn (with the slice under the
//! pointer pulled out and named in the middle), and what the tooltip says of a slice.

use super::layout::{Body, LEGEND_FACE, Layout, Ring};
use super::paint::Painter;
use super::pick::TipRow;
use super::{Chart, Pt, axis};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{GAP, PANE_PAD};
use crate::text::Face;
use crate::widgets::Ui;
use std::f64::consts::{FRAC_PI_2, TAU};

/// How far a pie's slice under the pointer is pulled out, logical pixels; and the ring's hole,
/// as a share of its radius.
pub(super) const PULL: f32 = 6.0;
const HOLE: f64 = 0.6;

impl Chart {
    /// How many slices the pie has: the first series' points.
    pub(super) fn slices(&self) -> usize {
        self.data.series.first().map_or(0, |s| s.ys.len())
    }

    /// The slices' values, in their order: their totals in the legend.
    pub(super) fn slice_values(&self) -> Vec<f64> {
        self.data.series.first().map_or_else(Vec::new, |s| s.ys.clone())
    }

    /// Slice `index`'s name: its x.
    pub(super) fn slice_label(&self, index: usize) -> String {
        self.data.series.first().and_then(|s| s.xs.get(index)).map_or_else(String::new, |&x| self.x_label(x))
    }

    /// The sum of the slices drawn, which a slice's share is of; nothing when there is no series.
    pub(super) fn slices_total(&self) -> f64 {
        let Some(series) = self.data.series.first() else { return 0.0 };
        (0..series.ys.len()).filter(|&i| self.slice_shown(i)).map(|i| series.ys[i]).sum()
    }

    /// A slice's value `v` as the legend says it: its share of the slices drawn.
    pub(super) fn slice_share(&self, v: f64) -> String {
        let total = self.slices_total();
        if total > 0.0 && v > 0.0 { axis::percent(v / total) } else { "–".into() }
    }

    /// The slice under the crosshair as the overlay draws it: the ring again on the
    /// background, that slice pulled out.
    pub(super) fn draw_pie_overlay(&self, c: &mut Canvas, ui: &mut Ui, p: Option<Pt>) {
        let o = (self.rect.x, self.rect.y);
        if let Some(p) = p
            && !self.wedges().is_empty()
        {
            let plot = self.layout.plot;
            c.fill(Rect::new(plot.x + o.0, plot.y + o.1, plot.w, plot.h), ui.theme.bg);
            self.paint_donut(c, ui, (o.0 as f64, o.1 as f64), Some(p.index));
        }
        self.draw_legend_focus(c, ui, None);
    }

    /// The middle of slice `index`'s wedge, where the crosshair marks it.
    pub(super) fn slice_middle(&self, ring: Ring, index: usize) -> Option<(f64, f64)> {
        let Ring { centre: (cx, cy), radius: r, hole } = ring;
        let (_, a0, a1) = self.wedges().into_iter().find(|w| w.0 == index)?;
        let a = (a0 + a1) / 2.0 - FRAC_PI_2;
        let mid = (r + hole) / 2.0;
        Some((cx + a.cos() * mid, cy + a.sin() * mid))
    }

    /// What the tooltip says of slice `index`: its name, and its value with its share of the
    /// slices shown.
    pub(super) fn slice_tooltip(&self, index: usize) -> (String, Vec<TipRow>) {
        let total = self.slices_total();
        let v = self.data.series[0].ys[index];
        let share = if total > 0.0 { format!(" ({})", axis::percent(v / total)) } else { String::new() };
        let row = TipRow { item: index, label: String::new(), value: self.value_text(v) + &share, v, focus: true, at: None, before: None };
        (self.slice_label(index), vec![row])
    }

    /// A pie as a ring with its legend beside it (when `legend`), the two side by side in the
    /// middle of the room under `top`.
    pub(super) fn lay_pie(&self, ui: &mut Ui, l: &mut Layout, legend: bool, top: i32) {
        let (w, h) = l.size;
        let (pad, gap) = (ui.px(PANE_PAD), ui.px(GAP));
        let pull = ui.px(PULL);
        let lw = if legend { self.legend_width(ui, w) } else { 0 };
        let (avail_w, avail_h) = ((w - 2 * pad).max(1), (h - top - pad).max(1));
        let between = if legend { 3 * gap } else { 0 };
        let r = ((avail_h / 2).min((avail_w - lw - between) / 2) - pull).max(1);
        let group = 2 * (r + pull) + between + lw;
        let x0 = pad + ((avail_w - group) / 2).max(0);
        let (cx, cy) = (x0 + r + pull, top + avail_h / 2);
        l.plot = Rect::new(x0, top, 2 * (r + pull), avail_h);
        l.body = Body::Pie(Ring { centre: (cx as f64, cy as f64), radius: r as f64, hole: r as f64 * HOLE });
        if legend {
            let rows = self.items() as i32;
            let row_h = ui.line_h(LEGEND_FACE) + ui.px(6.0);
            let want = ui.line_h(LEGEND_FACE) + ui.px(10.0) + rows * row_h;
            let lh = want.min(avail_h);
            let y = (cy - lh / 2).max(top);
            self.lay_legend(ui, l, Rect::new(x0 + 2 * (r + pull) + between, y, lw, lh));
        }
    }

    /// The ring of a pie at `o`, with its total in the middle; with `hover`, that slice pulled
    /// out, the others a little faded, and its name, value and share in the middle instead.
    pub(super) fn paint_donut(&self, c: &mut dyn Painter, ui: &mut Ui, o: (f64, f64), hover: Option<usize>) {
        let t = ui.theme;
        let Ring { centre: (cx, cy), radius: r, hole } = self.layout.ring();
        let (cx, cy) = (cx + o.0, cy + o.1);
        let wedges = self.wedges();
        let pull = f64::from(PULL * ui.scale);
        for &(i, a0, a1) in &wedges {
            let g = if wedges.len() > 1 { (1.2 * ui.scale as f64 / r).min((a1 - a0) / 4.0) } else { 0.0 };
            let (dx, dy) = if hover == Some(i) {
                let mid = (a0 + a1) / 2.0 - FRAC_PI_2;
                (mid.cos() * pull, mid.sin() * pull)
            } else {
                (0.0, 0.0)
            };
            let alpha = if hover.is_some_and(|h| h != i) { 200 } else { 255 };
            c.polygon(&ring(cx + dx, cy + dy, r, hole, a0 + g, a1 - g, ui.scale), self.item_color(t, i), alpha);
        }
        let room = (hole * 1.7) as i32;
        let line = |c: &mut dyn Painter, ui: &mut Ui, y: i32, s: &str, face: Face, color: u32| {
            let w = (ui.text.measure(s, face).ceil() as i32).min(room);
            c.text(ui.text, (cx.round() as i32 - w / 2, y), s, face, color, room);
        };
        let total: f64 = wedges.iter().map(|w| self.data.series[0].ys[w.0]).sum();
        let (h1, h2) = (ui.line_h(Face::SmallBold), ui.line_h(Face::MonoBold));
        let cyi = cy.round() as i32;
        match hover {
            Some(i) => {
                let v = self.data.series[0].ys[i];
                let h3 = ui.line_h(Face::Tiny);
                let y = cyi - (h1 + h2 + h3) / 2;
                line(c, ui, y, &self.slice_label(i), Face::SmallBold, t.fg);
                line(c, ui, y + h1, &self.value_text(v), Face::MonoBold, t.fg);
                line(c, ui, y + h1 + h2, &format!("{} of the total", axis::percent(v / total)), Face::Tiny, t.fg_muted);
            }
            None => {
                let y = cyi - (h1 + h2) / 2;
                line(c, ui, y, "Total", Face::Small, t.fg_muted);
                line(c, ui, y + h1, &self.value_text(total), Face::MonoBold, t.fg);
            }
        }
    }

    /// The next pie slice shown after `from` going `d` (by its sign).
    pub(super) fn next_slice(&self, from: usize, d: isize) -> Option<Pt> {
        self.next_slice_from(from as isize, d.signum())
    }

    /// The first slice shown, or the `last`.
    pub(super) fn end_slice(&self, last: bool) -> Option<Pt> {
        if last { self.next_slice_from(self.slices() as isize, -1) } else { self.next_slice_from(-1, 1) }
    }

    /// The next pie slice shown after `from` going `d` (±1).
    pub(super) fn next_slice_from(&self, from: isize, d: isize) -> Option<Pt> {
        let ys = &self.data.series.first()?.ys;
        (1..)
            .map(|k| from + k * d)
            .take_while(|&j| j >= 0 && (j as usize) < ys.len())
            .find(|&j| self.slice_shown(j as usize))
            .map(|j| Pt { series: 0, index: j as usize })
    }

    /// Whether pie slice `i` is drawn: shown, with a size.
    pub(super) fn slice_shown(&self, i: usize) -> bool {
        !self.is_hidden(i) && self.data.series[0].ys.get(i).is_some_and(|&v| v.is_finite() && v > 0.0)
    }

    /// The slice of `ring` under (x, y), or of its hole's edge, or as far out as a slice
    /// pulled out reaches.
    pub(super) fn pick_slice(&self, ring: Ring, x: f64, y: f64) -> Option<Pt> {
        let Ring { centre: (cx, cy), radius: r, hole } = ring;
        let d = (x - cx).hypot(y - cy);
        let edge = f64::from(2.0 * self.scale);
        if d > r + f64::from(PULL * self.scale) + edge || d < hole - edge {
            return None;
        }
        let angle = ((y - cy).atan2(x - cx) + FRAC_PI_2).rem_euclid(TAU);
        self.wedges().into_iter().find(|&(_, a0, a1)| angle >= a0 && angle < a1).map(|(i, _, _)| Pt { series: 0, index: i })
    }

    /// The pie's wedges shown: slice, start and end angle, clockwise from the top (radians).
    pub(super) fn wedges(&self) -> Vec<(usize, f64, f64)> {
        let Some(s) = self.data.series.first() else { return Vec::new() };
        let shown: Vec<usize> = (0..s.ys.len()).filter(|&i| self.slice_shown(i)).collect();
        let max_v = shown.iter().map(|&i| s.ys[i]).fold(0.0f64, f64::max);
        if max_v <= 0.0 || !max_v.is_finite() {
            return Vec::new();
        }
        let mut total: f64 = shown.iter().map(|&i| s.ys[i]).sum();
        let scale = if total.is_finite() {
            1.0
        } else {
            total = shown.iter().map(|&i| s.ys[i] / max_v).sum();
            max_v
        };
        let mut at = 0.0;
        let mut out = Vec::new();
        if total > 0.0 && total.is_finite() {
            for i in shown {
                let sweep = (s.ys[i] / scale) / total * TAU;
                out.push((i, at, at + sweep));
                at += sweep;
            }
        }
        out
    }
}

/// A ring's piece from angle `a0` to `a1` (radians, clockwise from the top) around (cx, cy),
/// from radius `inner` out to `outer`, as a polygon: the outer arc in steps of about three
/// pixels, then the inner one back.
pub(super) fn ring(cx: f64, cy: f64, outer: f64, inner: f64, a0: f64, a1: f64, scale: f32) -> Vec<(f32, f32)> {
    let steps = ((a1 - a0) * outer / (3.0 * scale as f64)).ceil().max(2.0) as usize;
    let mut pts = Vec::with_capacity(2 * steps + 2);
    let at = |k: usize| a0 + (a1 - a0) * k as f64 / steps as f64 - FRAC_PI_2;
    for k in 0..=steps {
        let a = at(k);
        pts.push(((cx + a.cos() * outer) as f32, (cy + a.sin() * outer) as f32));
    }
    for k in (0..=steps).rev() {
        let a = at(k);
        pts.push(((cx + a.cos() * inner) as f32, (cy + a.sin() * inner) as f32));
    }
    pts
}
