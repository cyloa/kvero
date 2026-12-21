//! What follows the pointer, drawn each frame over a copy of the chart's picture (or, while a
//! series is singled out, of the picture washed with that series over it, see `Chart::wash`):
//! the legend row in focus lit; the crosshair, dashed, with pills on the axes, markers on the points at its x and the
//! values there in the legend; a bar's slot lit, or a pie's slice pulled out with its name in
//! the ring; the reference line; the tooltip; while a zoom is dragged, its band and a pill
//! that measures it. A frame is the copy and a few lines, pills and lines of text.

use super::layout::{Body, LEGEND_NUM, NUM_FACE, SWATCH, TICK_FACE, TICK_LEN};
use super::pick::{TipRow, capped, whole_px};
use super::{Chart, Drag, Gesture, Pt, Reference, Stack, XScale, axis};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{ACCENT_LINE, GAP, MARK_GAP, MENU_RADIUS, SMALL_LINE_GAP, TEXT_INSET};
use crate::text::Face;
use crate::widgets::Ui;
use crate::widgets::scrollbar::GUTTER;

/// The crosshair's marker on a point, logical pixels.
const MARKER: f32 = 8.0;
/// The fill of a zoom's band over the plot, of a bar's slot under the pointer, and the
/// crosshair's lines (of 255).
const ZOOM_ALPHA: u32 = 34;
const SLOT_ALPHA: u32 = 14;
const CROSS_ALPHA: u32 = 120;
const GUIDE_ALPHA: u32 = 64;
/// The fill of a range the caller picked, fainter than a drag's band as it stays, and its
/// edges (of 255).
const SHADE_ALPHA: u32 = 22;
const SHADE_EDGE_ALPHA: u32 = 150;
/// At most this many series in the tooltip, the one in focus among them.
pub(super) const TIP_ROWS: usize = 10;

/// Which end of a pill its point is at.
#[derive(Clone, Copy, PartialEq)]
enum Anchor {
    Start,
    Middle,
    End,
}

/// A pill with `s` in `face`, its middle at `y`, its start, middle or end at `x` (moved
/// within `within`), edged in `edge`: the labels on the axes at the crosshair, the
/// reference's.
#[allow(clippy::too_many_arguments)]
fn pill(c: &mut Canvas, ui: &mut Ui, within: Rect, x: i32, y: i32, anchor: Anchor, s: &str, face: Face, edge: u32) -> Rect {
    let r = pill_rect(ui, within, x, y, anchor, s, face);
    draw_pill(c, ui, r, s, face, edge);
    r
}

/// Where [`pill`] puts a pill.
fn pill_rect(ui: &mut Ui, within: Rect, x: i32, y: i32, anchor: Anchor, s: &str, face: Face) -> Rect {
    let tw = ui.text.measure(s, face).ceil() as i32;
    let (w, h) = (tw + 2 * ui.px(5.0), ui.line_h(face) + ui.px(3.0));
    let x0 = match anchor {
        Anchor::Start => x,
        Anchor::Middle => x - w / 2,
        Anchor::End => x - w,
    };
    let x0 = x0.clamp(within.x, (within.right() - w).max(within.x));
    Rect::new(x0, y - h / 2, w, h)
}

/// A pill drawn in `r`.
fn draw_pill(c: &mut Canvas, ui: &mut Ui, r: Rect, s: &str, face: Face, edge: u32) {
    let t = ui.theme;
    let pad = ui.px(5.0);
    let tw = ui.text.measure(s, face).ceil() as i32;
    let radius = 4.0 * ui.scale;
    c.round_rect(r, radius, edge);
    c.round_rect(r.inset(1, 1), radius - 1.0, t.raised);
    ui.text.draw(c, (r.x + pad, ui.text_y(r, face)), s, face, t.fg, tw + 1);
}

/// Where the tooltip of `size` goes for the point at `at` (window pixels): within `plot`, so it
/// never covers the legend or the axes; beside the point, `off` away, on the left when `left`
/// (away from the pointer), on the other side where that one has no room, and pushed into the
/// plot where neither has. The point is within the plot along x; along the values it may be far
/// off it (beyond a fixed end of the axis), where the tooltip stays at the plot's edge. Only a
/// tooltip wider or taller than the plot may use the whole chart, `bounds`.
pub(super) fn place_tooltip(plot: Rect, bounds: Rect, at: (i32, i32), (w, h): (i32, i32), left: bool, off: i32) -> Rect {
    let area = if w <= plot.w { plot } else { bounds };
    let (left_x, right_x) = (at.0 - off - w, at.0 + off);
    let (fits_left, fits_right) = (left_x >= area.x, right_x + w <= area.right());
    let x = match (left, fits_left, fits_right) {
        (true, true, _) | (false, true, false) => left_x,
        (false, _, true) | (true, false, true) => right_x,
        (true, false, false) => area.x,
        (false, false, false) => area.right() - w,
    };
    let x = x.clamp(area.x, (area.right() - w).max(area.x));
    let (top, bottom) = if h <= plot.h { (plot.y, plot.bottom()) } else { (bounds.y, bounds.bottom()) };
    let y = (at.1 - h / 2).clamp(top, (bottom - h).max(top));
    Rect::new(x, y, w, h)
}

impl Chart {
    /// What changes from frame to frame, over the picture (see the module).
    pub(super) fn draw_overlay(&self, c: &mut Canvas, ui: &mut Ui) {
        self.draw_shaded(c, ui);
        if let Gesture::Zoom(d) = self.gesture {
            return self.draw_drag(c, ui, d);
        }
        let o = (self.rect.x, self.rect.y);
        let of = (o.0 as f64, o.1 as f64);
        let p = self.pointer.hover.or(self.pointer.cursor);
        match self.body() {
            Some(Body::Pie(_)) => return self.draw_pie_overlay(c, ui, p),
            Some(Body::Axes(_)) => {}
            None => return,
        }
        let bars = self.data.kind.bars();
        if let (Some(p), true) = (p, bars) {
            self.draw_bar_hover(c, ui, p);
        }
        self.draw_reference(c, ui);
        let Some(p) = p else {
            self.draw_legend_focus(c, ui, None);
            return;
        };
        let (heading, rows) = self.tooltip(p);
        let x = self.data.series[p.series].xs[p.index];
        if !bars {
            self.draw_crosshair(c, ui, x, &rows);
        }
        self.draw_legend_focus(c, ui, Some((x, &rows)));
        if self.layout.axes().panels.is_empty()
            && let Some(m) = self.point_px(p)
        {
            self.draw_tooltip(c, ui, (m.0 + of.0, m.1 + of.1), &heading, &rows);
        }
    }

    /// The range the caller picked ([`Chart::set_shaded`]) shaded across the plot in the accent,
    /// with an edge at either end, as a drag's band is but fainter; clipped to the plot where it
    /// reaches past what shows.
    fn draw_shaded(&self, c: &mut Canvas, ui: &mut Ui) {
        let Some((from, to)) = self.shaded.and_then(|r| self.shaded_span(r)) else { return };
        let Some(Body::Axes(_)) = self.body() else { return };
        let (l, o) = (&self.layout, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let (a, b) = (whole_px(ax.cat.px(from)), whole_px(ax.cat.px(to)));
        let (a, b) = (a.min(b), a.max(b).max(a.min(b) + 1));
        let band = ax.band(l.plot, a, b - a).intersect(&l.plot);
        if band.is_empty() {
            return;
        }
        let band = Rect::new(band.x + o.0, band.y + o.1, band.w, band.h);
        c.fill_a(band, ui.theme.accent, SHADE_ALPHA);
        let one = ui.px(1.0).max(1);
        let edges = if ax.horizontal {
            [Rect::new(band.x, band.y, band.w, one), Rect::new(band.x, band.bottom() - one, band.w, one)]
        } else {
            [Rect::new(band.x, band.y, one, band.h), Rect::new(band.right() - one, band.y, one, band.h)]
        };
        for e in edges {
            c.fill_a(e, ui.theme.accent, SHADE_EDGE_ALPHA);
        }
    }

    /// The slot of the bar under the pointer lit faintly across the plot, the bar a little
    /// brighter.
    fn draw_bar_hover(&self, c: &mut Canvas, ui: &mut Ui, p: Pt) {
        let (l, o) = (&self.layout, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let x = self.data.series[p.series].xs[p.index];
        let slot = ax.cat.len(self.model.slots.as_ref().map_or(1.0, |s| s.width)).max(1.0);
        let mid = ax.cat.px(x);
        let (a, b) = (whole_px(mid - slot / 2.0), whole_px(mid + slot / 2.0).max(whole_px(mid - slot / 2.0) + 1));
        let band = ax.band(l.plot, a, b - a).intersect(&l.plot);
        c.fill_a(Rect::new(band.x + o.0, band.y + o.1, band.w, band.h), ui.theme.fg, SLOT_ALPHA);
        let was = c.narrow_clip(Rect::new(l.plot.x + o.0, l.plot.y + o.1, l.plot.w, l.plot.h));
        self.paint_bars(c, ui, &[p.series], (o.0 as f64, o.1 as f64), Some(p));
        c.set_clip(was);
    }

    /// The reference line (mean, median, 95th percentile or a value) of the series in focus,
    /// or of the one series shown: dashed in its colour across its plot, with a pill that names
    /// it.
    fn draw_reference(&self, c: &mut Canvas, ui: &mut Ui) {
        let Some(r) = self.view.reference else { return };
        let Some(s) = self.reference_series() else { return };
        let Some(v) = self.cached_reference(s) else { return };
        let (l, o, t) = (&self.layout, (self.rect.x, self.rect.y), ui.theme);
        let ax = l.axes();
        let plot = ax.panels.iter().find(|p| p.series == s).map_or(l.plot, |p| p.rect);
        let at = whole_px(self.val_of(s).px(v));
        let color = self.item_color(t, s);
        let one = ui.px(1.0).max(1);
        let name = match r {
            Reference::Value(_) => format!("{} · {}", r.label(), axis::grouped(v)),
            _ => format!("{} {} · {}", r.label(), self.item_label(s), axis::rounded(v)),
        };
        if ax.horizontal {
            if at < plot.x || at > plot.right() {
                return;
            }
            c.dash(Rect::new(at + o.0, plot.y + o.1, one, plot.h), false, ui.px(5.0), ui.px(4.0), color, 210);
            pill(c, ui, self.rect, at + o.0 + ui.px(4.0), plot.y + o.1 + ui.px(10.0), Anchor::Start, &name, NUM_FACE, t.line_strong);
        } else {
            if at < plot.y || at > plot.bottom() {
                return;
            }
            c.dash(Rect::new(plot.x + o.0, at + o.1, plot.w, one), true, ui.px(5.0), ui.px(4.0), color, 210);
            pill(c, ui, self.rect, plot.right() + o.0 - ui.px(4.0), at + o.1 - ui.px(11.0), Anchor::End, &name, NUM_FACE, t.line_strong);
        }
    }

    /// The series the reference line is drawn for: the one in focus, else the one series
    /// shown; none on a pie, which has no axis of values. `Chart::draw` works its value out
    /// for this series before the overlay reads it.
    pub(super) fn reference_series(&self) -> Option<usize> {
        if !self.data.kind.has_axes() {
            return None;
        }
        let mut shown = self.visible_series();
        let only = match (shown.next(), shown.next()) {
            (Some(s), None) => Some(s),
            _ => None,
        };
        self.focus().or(only)
    }

    /// The reference's value for series `s` as worked out for this frame (see
    /// `Chart::reference_value`); none when what is kept was worked out for other rows, another
    /// view or another reference, so a value left from before is never drawn.
    fn cached_reference(&self, s: usize) -> Option<f64> {
        match self.view.reference? {
            Reference::Value(v) => v.is_finite().then_some(v),
            r if self.reference_values.is_for(&self.reference_key(r)) => self.reference_values.iter().find(|e| e.0 == s).map(|e| e.1).filter(|v| v.is_finite()),
            _ => None,
        }
    }

    /// The crosshair at x: a dashed line down the plot (or every panel), a pill with x on the
    /// axis, a marker on each point at it, and for the point in focus a faint line to the
    /// value axis with a pill of its value (with panels, a pill beside each panel's point).
    fn draw_crosshair(&self, c: &mut Canvas, ui: &mut Ui, x: f64, rows: &[TipRow]) {
        let (l, t, o) = (&self.layout, ui.theme, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let one = ui.px(1.0).max(1);
        let cx = (whole_px(ax.cat.px(x))).clamp(l.plot.x, l.plot.right() - 1);
        let (top, bottom) = match (ax.panels.first(), ax.panels.last()) {
            (Some(a), Some(b)) => (a.rect.y, b.rect.bottom()),
            _ => (l.plot.y, l.plot.bottom()),
        };
        c.dash(Rect::new(cx + o.0, top + o.1, one, bottom - top), false, ui.px(3.0), ui.px(3.0), t.fg, CROSS_ALPHA);
        let at = |(x, y): (f64, f64)| ((x + o.0 as f64) as f32, (y + o.1 as f64) as f32);
        let scale = ui.scale;
        let marker = |c: &mut Canvas, pos: (f64, f64), item: usize, focus: bool| {
            let d = if focus { MARKER + 2.0 } else { MARKER } * scale;
            c.line(at(pos), at(pos), d, t.bg);
            c.line(at(pos), at(pos), d - 3.0 * scale, self.item_color(t, item));
        };
        let in_plot = |pos: (f64, f64), s: usize| {
            let r = ax.panels.iter().find(|q| q.series == s).map_or(l.plot, |q| q.rect);
            pos.1 >= r.y as f64 - 1.0 && pos.1 <= r.bottom() as f64 + 1.0
        };
        if !ax.panels.is_empty() {
            for row in rows.iter().filter(|r| ax.panels.iter().any(|q| q.series == r.item)) {
                let Some(pos) = row.at.filter(|&pos| in_plot(pos, row.item)) else { continue };
                marker(c, pos, row.item, row.focus);
                pill(
                    c,
                    ui,
                    self.rect,
                    whole_px(pos.0) + o.0 + ui.px(8.0),
                    whole_px(pos.1) + o.1 - ui.px(10.0),
                    Anchor::Start,
                    &row.value,
                    NUM_FACE,
                    t.line_strong,
                );
            }
        } else {
            for row in rows {
                if let Some(pos) = row.at.filter(|&pos| in_plot(pos, row.item)) {
                    marker(c, pos, row.item, row.focus);
                }
            }
            if let Some(focus) = rows.iter().find(|r| r.focus)
                && let Some(pos) = focus.at.filter(|&pos| in_plot(pos, focus.item))
            {
                let y = whole_px(pos.1);
                c.dash(Rect::new(l.plot.x + o.0, y + o.1, (cx - l.plot.x).max(0), one), true, ui.px(2.0), ui.px(3.0), t.fg, GUIDE_ALPHA);
                let r = pill_rect(ui, self.rect, l.plot.x + o.0 - ui.px(3.0), y + o.1, Anchor::End, &focus.value, NUM_FACE);
                self.cover_value_labels(c, ui, r);
                draw_pill(c, ui, r, &focus.value, NUM_FACE, t.accent);
            }
        }
        let ph = ui.line_h(NUM_FACE) + ui.px(3.0);
        let y = l.plot.bottom() + ui.px(TICK_LEN) + ph / 2;
        let label = self.x_short(x);
        let r = pill_rect(ui, self.rect, cx + o.0, y + o.1, Anchor::Middle, &label, NUM_FACE);
        self.cover_x_labels(c, ui, r);
        draw_pill(c, ui, r, &label, NUM_FACE, t.accent);
    }

    /// The labels of x under the plot that come within a gap of the pill `near` (window
    /// pixels) covered with the background, so none shows in part beside it.
    fn cover_x_labels(&self, c: &mut Canvas, ui: &mut Ui, near: Rect) {
        let (l, o) = (&self.layout, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let categories = matches!(self.data.x, XScale::Category(_));
        let face = if categories { TICK_FACE } else { NUM_FACE };
        let (th, w) = (ui.line_h(face), l.size.0);
        let y = l.plot.bottom() + ui.px(TICK_LEN + 2.0);
        let rects: Vec<Rect> = ax
            .cat_ticks
            .iter()
            .map(|(x, label)| {
                let p = ax.cat.px(*x).round() as i32;
                if ax.cat_turned > 0 {
                    let len = (ui.text.measure(label, TICK_FACE).ceil() as i32).clamp(1, ax.cat_room.max(1));
                    let th = ui.line_h(TICK_FACE);
                    return Rect::new(p - th / 2, y, th, len);
                }
                let room = if categories { ax.cat_room.max(1) } else { w };
                let lw = (ui.text.measure(label, face).ceil() as i32).min(room);
                Rect::new((p - lw / 2).clamp(0, (w - lw).max(0)), y, lw, th)
            })
            .collect();
        self.cover(c, ui, near, &rects, o);
    }

    /// The labels of the values left of the plot that come within a gap of the pill `near`
    /// (window pixels) covered with the background.
    fn cover_value_labels(&self, c: &mut Canvas, ui: &mut Ui, near: Rect) {
        let (l, o) = (&self.layout, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let nh = ui.line_h(NUM_FACE);
        let rects: Vec<Rect> = ax
            .val_ticks
            .iter()
            .map(|(v, label)| {
                let p = ax.val.px(*v).round() as i32;
                let lw = ui.text.measure(label, NUM_FACE).ceil() as i32;
                Rect::new(l.plot.x - ui.px(MARK_GAP) - lw, p - nh / 2, lw + 1, nh)
            })
            .collect();
        self.cover(c, ui, near, &rects, o);
    }

    /// Each of `rects` (chart pixels) that comes within a gap of `near` (window pixels)
    /// filled with the background.
    fn cover(&self, c: &mut Canvas, ui: &mut Ui, near: Rect, rects: &[Rect], o: (i32, i32)) {
        let gap = ui.px(6.0);
        let zone = near.inset(-gap, -1);
        for r in rects {
            let r = Rect::new(r.x + o.0, r.y + o.1, r.w, r.h);
            if !r.intersect(&zone).is_empty() {
                c.fill(r, ui.theme.bg);
            }
        }
    }

    /// The legend's item in focus lit (on the hover colour, its name bold, a bar at its left
    /// in the accent while the chart has the keyboard); with the crosshair at x, every item's
    /// value there in place of its figure, and x in the header.
    pub(super) fn draw_legend_focus(&self, c: &mut Canvas, ui: &mut Ui, cross: Option<(f64, &[TipRow])>) {
        let (l, t, o) = (&self.layout, ui.theme, (self.rect.x, self.rect.y));
        let focus = self.focus();
        // Values at the crosshair, by series: lines and areas, where the legend's figure is
        // about a range.
        let at_cross = cross.filter(|_| self.data.kind.lines());
        let value_of = |item: usize| -> Option<String> {
            let (_, rows) = at_cross?;
            Some(rows.iter().find(|r| r.item == item).map_or_else(|| "–".into(), |r| axis::grouped(r.v)))
        };
        if let (Some(_), Some(x)) = (l.heading, at_cross.map(|c| c.0)) {
            let r = l.figure_at;
            c.fill(Rect::new(r.x + o.0, r.y + o.1, (l.title.right() - r.x).max(0), r.h), t.bg);
            self.paint_heading_figure(c, ui, o, Some((self.x_short(x), value_of(0).unwrap_or_default())));
        }
        if !l.inline.is_empty() {
            for &(item, r) in &l.inline {
                let strong = focus == Some(item);
                if !strong && at_cross.is_none() {
                    continue;
                }
                c.fill(Rect::new(r.x + o.0 - ui.px(3.0), r.y + o.1, r.w + ui.px(6.0), r.h), t.bg);
                self.paint_legend_item(c, ui, item, r, o, strong, value_of(item).as_deref());
            }
            return;
        }
        if l.legend.is_empty() {
            return;
        }
        let was = c.narrow_clip(Rect::new(l.legend.x + o.0, l.legend.y + o.1, l.legend.w, l.legend.h));
        if let Some((x, _)) = at_cross {
            self.paint_legend_head(c, ui, o, Some(x));
        }
        for row in 0..l.legend_rows {
            let item = self.pointer.legend_scroll + row;
            if item >= self.items() {
                break;
            }
            let strong = focus == Some(item);
            if !strong && at_cross.is_none() {
                continue;
            }
            let r = Rect::new(l.legend.x, l.legend_top + row as i32 * l.legend_row, l.legend.w - ui.px(GUTTER), l.legend_row);
            c.fill(Rect::new(r.x + o.0, r.y + o.1, r.w, r.h), t.bg);
            let full = Rect::new(r.x, r.y, l.legend.w, r.h);
            self.paint_legend_item(c, ui, item, full, o, strong, value_of(item).as_deref());
            if strong {
                let bar_h = l.legend_row - ui.px(6.0);
                let side = Rect::new(o.0 + r.x, o.1 + r.y + (l.legend_row - bar_h) / 2, ui.px(ACCENT_LINE + 1.0), bar_h);
                c.round_rect(side, ui.scale, if self.focused { t.accent } else { t.fg_faint });
            }
        }
        c.set_clip(was);
    }

    /// The band a zoom's drag spans, across the plot, with its edges marked, and a pill over
    /// it: its bounds and span; for the series in focus its average and maximum over the span
    /// and its change across it; and whether letting go zooms or only measures.
    fn draw_drag(&self, c: &mut Canvas, ui: &mut Ui, d: Drag) {
        let (l, t, (ox, oy)) = (&self.layout, ui.theme, (self.rect.x, self.rect.y));
        let ax = l.axes();
        let (a, b) = (d.from.min(d.to).round() as i32, d.from.max(d.to).round() as i32);
        let one = ui.px(1.0).max(1);
        let (band, edges) = if ax.horizontal {
            let r = Rect::new(ox + l.plot.x, oy + a, l.plot.w, (b - a).max(1));
            (r, [Rect::new(r.x, r.y, r.w, one), Rect::new(r.x, r.bottom() - one, r.w, one)])
        } else {
            let r = Rect::new(ox + a, oy + l.plot.y, (b - a).max(1), l.plot.h);
            (r, [Rect::new(r.x, r.y, one, r.h), Rect::new(r.right() - one, r.y, one, r.h)])
        };
        c.fill_a(band, t.accent, ZOOM_ALPHA);
        for e in edges {
            c.fill(e, t.accent);
        }
        if (d.to - d.from).abs() < 2.0 {
            return;
        }
        let lines = self.measure(d);
        let face = Face::MonoSmall;
        let pad = ui.px(TEXT_INSET * 0.75);
        let lh = ui.line_h(face) + ui.px(SMALL_LINE_GAP);
        let w = lines.iter().map(|s| ui.text.measure(s, face).ceil() as i32).max().unwrap_or(0) + 2 * pad;
        let h = lines.len() as i32 * lh - ui.px(SMALL_LINE_GAP) + 2 * pad;
        let mid = (band.x + band.right()) / 2;
        let x = (mid - w / 2).clamp(self.rect.x, (self.rect.right() - w).max(self.rect.x));
        let y = if ax.horizontal { band.y + ui.px(6.0) } else { oy + l.plot.y + ui.px(6.0) };
        let r = Rect::new(x, y, w, h);
        c.round_rect(r, MENU_RADIUS * ui.scale, t.accent);
        c.round_rect(r.inset(1, 1), MENU_RADIUS * ui.scale - 1.0, t.raised);
        for (k, s) in lines.iter().enumerate() {
            let color = if k == 0 { t.fg } else { t.fg_muted };
            ui.text.draw(c, (r.x + pad, r.y + pad + k as i32 * lh), s, face, color, w - 2 * pad);
        }
    }

    /// What a drag measures, line by line: `18:00 → 21:00 · 3h`, then for the series in
    /// focus (or the first shown) `web-6: avg 202 · max 340`, then `Δ +12 % · let go to zoom` (or
    /// `let go to measure` off the plot), a fall with a real minus (`Δ −18 %`).
    pub(super) fn measure(&self, d: Drag) -> Vec<String> {
        let l = &self.layout;
        let ax = l.axes();
        let (x0, x1) = {
            let (a, b) = (ax.cat.value(d.from), ax.cat.value(d.to));
            (a.min(b), a.max(b))
        };
        let span = match &self.data.x {
            XScale::Time { .. } => axis::span_label((x1 - x0).round() as i64),
            XScale::Number => axis::rounded(x1 - x0),
            XScale::Category(_) => {
                let n = (x1.floor() - x0.ceil() + 1.0).max(0.0) as usize;
                format!("{n} categor{}", if n == 1 { "y" } else { "ies" })
            }
        };
        // One phrase for both ends of a drag: over the plot it zooms, off it it measures only.
        let what = match (d.inside, self.picks) {
            (true, true) => "let go to pick",
            (true, false) => "let go to zoom",
            (false, _) => "let go to measure",
        };
        let mut lines = vec![format!("{} → {} · {span}", self.x_short(x0), self.x_short(x1))];
        let s = self.focus().or_else(|| self.visible_series().next());
        if let Some(s) = s {
            let series = &self.data.series[s];
            let (a, b) = (series.xs.partition_point(|&x| x < x0), series.xs.partition_point(|&x| x <= x1));
            let ys: Vec<f64> = series.ys[a..b.max(a)].iter().copied().filter(|v| v.is_finite()).collect();
            if let (Some(&first), Some(&last)) = (ys.first(), ys.last()) {
                let avg = ys.iter().sum::<f64>() / ys.len() as f64;
                let max = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                lines.push(format!("{}: avg {} · max {}", self.item_label(s), axis::rounded(avg), axis::grouped(max)));
                let change = if first != 0.0 {
                    format!("Δ {}", axis::signed_percent((last - first) / first.abs() * 100.0))
                } else {
                    format!("Δ {}", axis::rounded(last - first).replacen('-', "\u{2212}", 1))
                };
                lines.push(format!("{change} · {what}"));
                return lines;
            }
        }
        lines.push(what.into());
        lines
    }

    /// The tooltip beside the point at `at` (window pixels), on the side away from the
    /// pointer: its x as a heading, then up to [`TIP_ROWS`] series, largest first, each with
    /// its colour, name and value, the one in focus in bold; how many more there are; on a
    /// stacked chart their total.
    fn draw_tooltip(&self, c: &mut Canvas, ui: &mut Ui, at: (f64, f64), heading: &str, rows: &[TipRow]) {
        let t = ui.theme;
        let (face, num) = (Face::Small, LEGEND_NUM);
        let (pad, gap) = (ui.px(TEXT_INSET), ui.px(GAP));
        let line_h = ui.line_h(face).max(ui.line_h(num)) + ui.px(SMALL_LINE_GAP);
        let side = ui.px(SWATCH);
        let bounds = self.rect;
        let total = (self.stack() == Stack::Sum && rows.len() > 1).then(|| axis::grouped(rows.iter().map(|r| r.v).filter(|v| v.is_finite()).sum()));
        // As many rows as the plot's height holds beside the heading and the total (one of
        // them giving way to "+N more" when not all fit), at most ten.
        let lines = (self.layout.plot.h - 2 * pad + ui.px(SMALL_LINE_GAP)) / line_h
            - 1
            - i32::from(total.is_some())
            - i32::from(rows.iter().any(|r| r.before.is_some()));
        let fit = if rows.len() as i32 <= lines { rows.len() as i32 } else { lines - 1 };
        let (kept, more) = capped(rows, fit.clamp(1, TIP_ROWS as i32) as usize);
        let label_w = kept.iter().map(|r| ui.text.measure(&r.label, if r.focus { Face::SmallBold } else { face }).ceil() as i32).max().unwrap_or(0);
        let mut value_w = kept.iter().map(|r| ui.text.measure(&r.value, num).ceil() as i32).max().unwrap_or(0);
        if let Some(total) = &total {
            value_w = value_w.max(ui.text.measure(total, num).ceil() as i32);
        }
        let swatch_w = if kept.iter().any(|r| !r.label.is_empty()) { side + ui.px(MARK_GAP) } else { 0 };
        let before_w = kept.iter().filter_map(|r| r.before.as_ref()).map(|b| swatch_w + ui.text.measure(b, face).ceil() as i32).max().unwrap_or(0);
        let row_w = (swatch_w + label_w + if label_w > 0 { gap * 2 } else { 0 } + value_w).max(before_w);
        let head_w = ui.text.measure(heading, Face::SmallBold).ceil() as i32;
        let w = (row_w.max(head_w) + 2 * pad).min(bounds.w);
        let befores = kept.iter().filter(|r| r.before.is_some()).count();
        let lines = kept.len() + befores + 1 + usize::from(more > 0) + usize::from(total.is_some());
        let h = lines as i32 * line_h - ui.px(SMALL_LINE_GAP) + 2 * pad;
        let plot = self.layout.plot;
        let plot = Rect::new(bounds.x + plot.x, bounds.y + plot.y, plot.w, plot.h);
        let (px, py) = (whole_px(at.0), whole_px(at.1));
        // Away from the pointer; with the keyboard's point, away from the plot's nearer edge.
        let pointer = self.pointer_at.filter(|_| self.pointer.hover.is_some()).map_or(px as f64, |p| p.0);
        let left = pointer > (plot.x + plot.w / 2) as f64;
        let r = place_tooltip(plot, bounds, (px, py), (w, h), left, ui.px(14.0));
        // A one-pixel border on the raised surface, no drop shadow: over the marks a shadow
        // reads as a stray grey box beside the tooltip.
        let radius = MENU_RADIUS * ui.scale;
        c.round_rect(r, radius, t.line_strong);
        c.round_rect(r.inset(1, 1), radius - 1.0, t.raised);
        let inner = r.w - 2 * pad;
        let mut ty = r.y + pad;
        ui.text.draw(c, (r.x + pad, ty), heading, Face::SmallBold, t.fg, inner);
        let gap_px = ui.px(SMALL_LINE_GAP);
        let heights = [(face, ui.line_h(face)), (Face::SmallBold, ui.line_h(Face::SmallBold)), (num, ui.line_h(num))];
        let row_y = |ty: i32, f: Face| ty + (line_h - gap_px - heights.iter().find(|h| h.0 == f).map_or(0, |h| h.1)) / 2;
        for row in &kept {
            ty += line_h;
            let mut x = r.x + pad;
            if swatch_w > 0 {
                let sw = Rect::new(x, ty + (line_h - ui.px(SMALL_LINE_GAP) - side) / 2, side, side);
                c.round_rect(sw, 2.0 * ui.scale, self.item_color(t, row.item));
                x += swatch_w;
            }
            let row_face = if row.focus { Face::SmallBold } else { face };
            let vw = ui.text.measure(&row.value, num).ceil() as i32;
            let max_label = label_w.min((r.right() - pad - vw - gap - x).max(0));
            ui.text.draw(c, (x, row_y(ty, row_face)), &row.label, row_face, if row.focus { t.fg } else { t.fg_muted }, max_label);
            ui.text.draw(c, (r.right() - pad - vw, row_y(ty, num)), &row.value, num, t.fg, vw + 1);
            // The run before, under its series, dim.
            if let Some(before) = &row.before {
                ty += line_h;
                ui.text.draw(c, (r.x + pad + swatch_w, row_y(ty, face)), before, face, t.fg_muted, inner - swatch_w);
            }
        }
        if more > 0 {
            ty += line_h;
            ui.text.draw(c, (r.x + pad + swatch_w, row_y(ty, face)), &format!("+{more} more"), face, t.fg_faint, inner);
        }
        if let Some(total) = total {
            ty += line_h;
            c.fill(Rect::new(r.x + pad, ty - ui.px(2.0), inner, ui.px(1.0).max(1)), t.line);
            ui.text.draw(c, (r.x + pad + swatch_w, row_y(ty, Face::SmallBold)), "Total", Face::SmallBold, t.fg, inner);
            let vw = ui.text.measure(&total, num).ceil() as i32;
            ui.text.draw(c, (r.right() - pad - vw, row_y(ty, num)), &total, num, t.fg, vw + 1);
        }
    }
}
