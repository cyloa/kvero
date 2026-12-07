//! Columns and bars: where each bar stands and how far it reaches, picking the bar under the
//! pointer, drawing them (side by side or stacked, per pixel column where they are too narrow
//! to tell apart), and the values at their ends.

use super::layout::NUM_FACE;
use super::paint::Painter;
use super::pick::{exactly, whole_px};
use super::{Chart, ChartKind, Pt, Stack, axis};
use crate::canvas::{Rect, blend};
use crate::widgets::Ui;

/// The corner of a bar's end, logical pixels.
const BAR_RADIUS: f32 = 2.0;
/// At most this many bars have their values at their ends.
const BAR_VALUES: usize = 12;

impl Chart {
    /// The colour of a bar of series `s` at x: its own, or grey in the Other slot (with
    /// several series, their colours greyed).
    fn bar_color(&self, ui: &Ui, s: usize, x: f64) -> u32 {
        let color = self.item_color(ui.theme, s);
        if !self.is_other(x) {
            return color;
        }
        if self.visible_series().nth(1).is_some() { blend(color, ui.theme.fg_faint, 150) } else { ui.theme.fg_faint }
    }

    /// The bars of `series` at `o` (or of point `only` alone, brightened towards the
    /// foreground): side by side per slot, or stacked; with rounded value ends when they are
    /// wide enough, and a pixel of background between neighbours. Narrower than a pixel and a
    /// half, a slot's bars are drawn per pixel column instead: from the lowest to the highest
    /// end of the bars in it.
    pub(super) fn paint_bars(&self, c: &mut dyn Painter, ui: &Ui, series: &[usize], o: (f64, f64), only: Option<Pt>) {
        let l = &self.layout;
        let ax = l.axes();
        let Some(slots) = &self.model.slots else { return };
        let (_, sub, _) = self.bar_group();
        let stacked = self.stack().on();
        if sub < 1.5 {
            return self.paint_dense_bars(c, ui, series, o);
        }
        let gap = if sub >= 3.0 * ui.scale as f64 { ui.px(1.0) } else { 0 };
        let radius = if stacked || sub < 6.0 * ui.scale as f64 { 0.0 } else { BAR_RADIUS * ui.scale };
        let (ox, oy) = (o.0.round() as i32, o.1.round() as i32);
        for &s in series {
            let data = &self.data.series[s];
            let mut last_slot = u32::MAX;
            // Zoomed in, the bars of the range and those either side: the others are off it.
            let range = match only {
                Some(p) if p.series == s => p.index..p.index + 1,
                Some(_) => continue,
                None => self.bars_range(&data.xs),
            };
            for i in range {
                // A stack holds a slot's values summed: its bar is drawn once.
                let slot = slots.of[s][i];
                if !data.ys[i].is_finite() || (stacked && slot == last_slot) {
                    continue;
                }
                last_slot = slot;
                let Some(span) = self.bar_span(Pt { series: s, index: i }) else { continue };
                let (c0, c1, v0, v1) = span;
                let zero_bar = match self.stacks.get(s).and_then(Option::as_ref) {
                    Some(stack) => stack.hi[slot as usize] == stack.lo[slot as usize],
                    None => data.ys[i] == 0.0,
                };
                if (v1 - v0).abs() < 0.5 && zero_bar {
                    continue;
                }
                let mut r = self.bar_rect((c0, c1, v0, v1));
                // A pixel between neighbours: side by side, the next bar's; stacked, the next
                // segment's.
                if ax.horizontal {
                    r.h = (r.h - gap).max(1);
                } else {
                    r.w = (r.w - gap).max(1);
                }
                if stacked && gap > 0 && (if ax.horizontal { r.w } else { r.h }) > 2 * gap {
                    let toward = v1 < v0;
                    match (ax.horizontal, toward) {
                        (false, true) => {
                            r.y += gap;
                            r.h -= gap;
                        }
                        (false, false) => r.h -= gap,
                        (true, true) => {
                            r.x += gap;
                            r.w -= gap;
                        }
                        (true, false) => r.w -= gap,
                    }
                }
                let mut color = self.bar_color(ui, s, data.xs[i]);
                if only.is_some() {
                    color = blend(color, ui.theme.fg, 56);
                }
                bar(c, Rect::new(r.x + ox, r.y + oy, r.w, r.h), radius, ax.horizontal, v1 < v0, color);
            }
        }
    }

    /// Bars too narrow to tell apart: per pixel column along x, a line from the lowest to the
    /// highest end of the series' bars in it.
    fn paint_dense_bars(&self, c: &mut dyn Painter, ui: &Ui, series: &[usize], o: (f64, f64)) {
        let l = &self.layout;
        let ax = l.axes();
        let (start, len) = ax.span(l.plot);
        let (ox, oy) = (o.0.round() as i32, o.1.round() as i32);
        let mut ends = vec![(f64::INFINITY, f64::NEG_INFINITY); len.max(0) as usize];
        for &s in series {
            ends.fill((f64::INFINITY, f64::NEG_INFINITY));
            let data = &self.data.series[s];
            for i in self.bars_range(&data.xs) {
                if !data.ys[i].is_finite() {
                    continue;
                }
                let Some((c0, c1, v0, v1)) = self.bar_span(Pt { series: s, index: i }) else { continue };
                // Zoomed in, the bars off the plot are not drawn at its edges: found in f64, as
                // they may be billions of pixels off.
                let k = ((c0 + c1) / 2.0 - f64::from(start)).floor();
                if !(k >= 0.0 && k < f64::from(len)) {
                    continue;
                }
                let e = &mut ends[k as usize];
                *e = (e.0.min(v0.min(v1)), e.1.max(v0.max(v1)));
            }
            let color = self.item_color(ui.theme, s);
            for (k, &(lo, hi)) in ends.iter().enumerate() {
                if lo > hi {
                    continue;
                }
                let (a, b) = (whole_px(lo), whole_px(hi).max(whole_px(lo) + 1));
                let p = start + k as i32;
                let r = ax.rect(p, a, 1, b - a);
                c.fill(Rect::new(r.x + ox, r.y + oy, r.w, r.h), color);
            }
        }
    }

    /// The values at the bars' ends: each bar's side by side, a stack's total stacked. With
    /// `only`, side by side only that series' values.
    pub(super) fn paint_bar_values(&self, c: &mut dyn Painter, ui: &mut Ui, only: Option<usize>) {
        let (l, t) = (&self.layout, ui.theme);
        let ax = l.axes();
        let Some(slots) = &self.model.slots else { return };
        let nh = ui.line_h(NUM_FACE);
        let gap = ui.px(4.0);
        let label = |c: &mut dyn Painter, ui: &mut Ui, (c0, c1, v0, v1): (f64, f64, f64, f64), v: f64| {
            let s = axis::grouped(v);
            let w = ui.text.measure(&s, NUM_FACE).ceil() as i32;
            let mid = ((c0 + c1) / 2.0).round() as i32;
            let end = whole_px(v1);
            let up = v1 <= v0;
            let at = if ax.horizontal {
                (if v1 >= v0 { end + gap } else { end - gap - w }, mid - nh / 2)
            } else {
                (mid - w / 2, if up { end - gap - nh } else { end + gap })
            };
            c.text(ui.text, at, &s, NUM_FACE, t.fg_muted, w + 1);
        };
        let r = self.view_range(&slots.xs);
        if self.stack().on() {
            let shown: Vec<usize> = self.visible_series().collect();
            for j in r {
                let x = slots.xs[j];
                let total: f64 = shown.iter().filter_map(|&s| self.stacks[s].as_ref()).map(|st| (st.hi[j] - st.lo[j]).max(0.0)).sum();
                // The stack's top: its last series' bar there.
                let Some(top) = shown.iter().rev().find_map(|&s| {
                    let data = &self.data.series[s];
                    let k = data.xs.partition_point(|&v| v < x);
                    (data.xs.get(k) == Some(&x)).then_some(Pt { series: s, index: k })
                }) else {
                    continue;
                };
                if let (Some(span), Some(st)) = (self.bar_span(top), self.stacks[top.series].as_ref()) {
                    let (c0, c1, v0, _) = span;
                    let top_px = ax.val.px(shown.iter().filter_map(|&s| self.stacks[s].as_ref()).map(|st| st.hi[j]).fold(st.hi[j], f64::max));
                    label(c, ui, (c0, c1, v0, top_px), total);
                }
            }
            return;
        }
        for s in self.visible_series().filter(|&s| only.is_none_or(|o| o == s)) {
            let data = &self.data.series[s];
            for i in self.view_range(&data.xs) {
                if let (true, Some(span)) = (data.ys[i].is_finite(), self.bar_span(Pt { series: s, index: i })) {
                    label(c, ui, span, data.ys[i]);
                }
            }
        }
    }

    /// Whether bars have their values at their ends: up to [`BAR_VALUES`] bars in the range
    /// shown, side by side or stacked (a stack's total), not stretched to 100%.
    pub(super) fn bar_values_fit(&self) -> bool {
        if !self.data.kind.bars() || self.stack() == Stack::Percent {
            return false;
        }
        let Some(slots) = &self.model.slots else { return false };
        let per = if self.stack().on() { 1 } else { self.visible_series().count() };
        self.view_range(&slots.xs).len() * per <= BAR_VALUES
    }

    /// The widest value at a bar's end.
    pub(super) fn widest_bar_value(&self, ui: &mut Ui) -> i32 {
        let mut w = 0f32;
        for s in self.visible_series() {
            for &v in self.data.series[s].ys.iter().take(BAR_VALUES * 4) {
                w = w.max(ui.text.measure(&axis::grouped(v), NUM_FACE));
            }
        }
        if self.stack().on() {
            for st in self.stacks.iter().flatten() {
                for &v in st.hi.iter().take(BAR_VALUES * 4) {
                    w = w.max(ui.text.measure(&axis::grouped(v), NUM_FACE));
                }
            }
        }
        w.ceil() as i32
    }

    /// Bars: the slot under the pointer within the zoomed range, then the bar of it the pointer
    /// is over (or nearest).
    pub(super) fn pick_bar(&self, c: f64, v: f64) -> Option<Pt> {
        let slots = self.model.slots.as_ref()?;
        let r = self.view_range(&slots.xs);
        if r.is_empty() {
            return None;
        }
        let vis = &slots.xs[r.clone()];
        let l = &self.layout;
        let ax = l.axes();
        let x = ax.cat.value(c);
        let k = vis.partition_point(|&s| s < x);
        let local = if k == 0 {
            0
        } else if k == vis.len() || x - vis[k - 1] <= vis[k] - x {
            k - 1
        } else {
            k
        };
        let j = r.start + local;
        let sx = *slots.xs.get(j)?;
        let shown: Vec<usize> = self.visible_series().collect();
        let at = |s: usize| {
            let series = &self.data.series[s];
            exactly(&series.xs, &series.ys, sx).map(|index| Pt { series: s, index })
        };
        let want = if self.stack().on() {
            let stacks = &self.stacks;
            let value = ax.val.value(v);
            let over = shown.iter().copied().find(|&s| stacks[s].as_ref().is_some_and(|st| st.lo[j].min(st.hi[j]) <= value && value <= st.lo[j].max(st.hi[j])));
            over.or_else(|| {
                shown.iter().copied().filter(|&s| at(s).is_some()).min_by(|&a, &b| {
                    let d = |s: usize| stacks[s].as_ref().map_or(f64::INFINITY, |st| (st.hi[j] - value).abs());
                    d(a).total_cmp(&d(b))
                })
            })?
        } else {
            let (group, sub, _) = self.bar_group();
            let rank = ((c - (ax.cat.px(sx) - group / 2.0)) / sub.max(1e-9)).floor().clamp(0.0, (shown.len().max(1) - 1) as f64) as usize;
            *shown.get(rank)?
        };
        // The series asked for, or the nearest in the legend that has a bar there.
        let rank = shown.iter().position(|&s| s == want)?;
        let mut order: Vec<usize> = (0..shown.len()).collect();
        order.sort_by_key(|&r| r.abs_diff(rank));
        order.into_iter().find_map(|r| at(shown[r]))
    }

    /// The width of a slot's group of bars, of one bar in it, and how many bars it holds, in
    /// pixels along x: side by side unless stacked. Where a bar would be thinner than three
    /// pixels, the group fills its slot, as the room between slots would be most of what shows.
    pub(super) fn bar_group(&self) -> (f64, f64, usize) {
        let l = &self.layout;
        let ax = l.axes();
        let k = if self.stack().on() { 1 } else { self.visible_series().count().max(1) };
        let slot = ax.cat.len(self.model.slots.as_ref().map_or(1.0, |s| s.width));
        let mut group = (slot * 0.8).min(56.0 * self.scale as f64 * k as f64).max(slot.min(1.0));
        if group / (k as f64) < 3.0 * self.scale as f64 {
            group = slot.max(slot.min(1.0));
        }
        (group, group / k as f64, k)
    }

    /// The bar of point `p`, from its base to its value: x0, x1 along x and v0 (base), v1
    /// (value) along the values, in pixels.
    pub(super) fn bar_span(&self, p: Pt) -> Option<(f64, f64, f64, f64)> {
        let l = &self.layout;
        let ax = l.axes();
        let slots = self.model.slots.as_ref()?;
        let series = &self.data.series[p.series];
        let x = *series.xs.get(p.index)?;
        let (group, sub, _) = self.bar_group();
        let (v0, v1) = match self.stacks.get(p.series).and_then(Option::as_ref) {
            Some(stack) => {
                let j = slots.of[p.series][p.index] as usize;
                let (lo, hi) = (stack.lo[j], stack.hi[j]);
                if lo < 0.0 && self.data.kind != ChartKind::Area { (hi, lo) } else { (lo, hi) }
            }
            None => (self.base_value(), series.ys[p.index]),
        };
        let rank = if self.stack().on() { 0 } else { self.visible_series().position(|s| s == p.series)? };
        let c0 = ax.cat.px(x) - group / 2.0 + rank as f64 * sub;
        Some((c0, c0 + sub, ax.val.px(v0), ax.val.px(v1)))
    }

    /// A bar's span as a rectangle on whole pixels, the chart's way round.
    pub(super) fn bar_rect(&self, (c0, c1, v0, v1): (f64, f64, f64, f64)) -> Rect {
        let (a, b) = (whole_px(c0), whole_px(c1));
        let (lo, hi) = (whole_px(v0.min(v1)), whole_px(v0.max(v1)));
        let (cw, vw) = ((b - a).max(1), (hi - lo).max(1));
        self.layout.axes().rect(a, lo, cw, vw)
    }
}

/// A bar filled in `r`, its value end rounded by `radius`: the top (or, for a value below the
/// base, `down`, the bottom), or across, the right (left).
fn bar(c: &mut dyn Painter, r: Rect, radius: f32, across: bool, down: bool, color: u32) {
    let rad = radius.ceil() as i32;
    let long = if across { r.w } else { r.h };
    if rad == 0 || long <= rad * 2 {
        c.fill(r, color);
        return;
    }
    c.round_rect(r, radius, color);
    // The base end square again.
    let base = match (across, down) {
        (false, false) => Rect::new(r.x, r.bottom() - rad, r.w, rad),
        (false, true) => Rect::new(r.x, r.y, r.w, rad),
        (true, false) => Rect::new(r.x, r.y, rad, r.h),
        (true, true) => Rect::new(r.right() - rad, r.y, rad, r.h),
    };
    c.fill(base, color);
}
