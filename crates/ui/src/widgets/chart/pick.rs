//! Which point the crosshair is on: the one nearest the pointer, found by binary search on x
//! over the full series (not the reduced one drawn), and the moves of the keys from point to
//! point and series to series. Also what the tooltip lists for a point, and where a point,
//! a bar or a wedge is drawn, which drawing shares. With panels, the pointer picks in the
//! panel it is over; on a pie, in the ring.

use super::axis;
use super::layout::Body;
use super::{Chart, ChartAction, ChartKind, PointRef, Pt, Stack, XScale};
use crate::widgets::Reply;

/// Pixels further off a chart than any chart is wide: a position beyond is drawn here, which
/// is as far off as it, and its sums stay far from overflowing an `i32`.
const FAR: f64 = 65_536.0;

/// A position in pixels (from the chart's top left) rounded to a whole one, within [`FAR`] of
/// the chart: zoomed in deep, a bar or a point may be billions of pixels off.
pub(super) fn whole_px(v: f64) -> i32 {
    if v.is_nan() { 0 } else { v.round().clamp(-FAR, FAR) as i32 }
}

/// Logical pixels: how near the pointer a scatter chart's dot is taken, and how near in x
/// another line's point is to share a tooltip with the one hovered.
const DOT_REACH: f32 = 12.0;
const SAME_X: f32 = 4.0;

/// A line of the tooltip: the legend item it is for (its colour), its name, its value as
/// shown and as a number (to sort by and add up), whether it is the series in focus, and
/// where its point is drawn (for a marker).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TipRow {
    pub item: usize,
    pub label: String,
    pub value: String,
    pub v: f64,
    pub focus: bool,
    pub at: Option<(f64, f64)>,
    /// With the run before drawn, the focused series' value there at the same x and the
    /// change since: `before 120 · +16 %`; for a run with a name, the series named with it:
    /// `web-6 (a day before) 120 · +16 %`.
    pub before: Option<String>,
}

/// At most `max` of `rows` (sorted), the one in focus always among them: in place of the last
/// one kept when it is further down. And how many were left out.
pub(super) fn capped(rows: &[TipRow], max: usize) -> (Vec<&TipRow>, usize) {
    if rows.len() <= max {
        return (rows.iter().collect(), 0);
    }
    let max = max.max(1);
    let mut kept: Vec<&TipRow> = rows[..max].iter().collect();
    if let Some(f) = rows[max..].iter().find(|r| r.focus) {
        kept[max - 1] = f;
    }
    (kept, rows.len() - max)
}

/// The index of the point nearest `x` among `xs` (sorted) whose y is finite: the nearer of the
/// two around `x`, then, when that one is a gap, the nearest finite one either way.
pub(super) fn nearest(xs: &[f64], ys: &[f64], x: f64) -> Option<usize> {
    if xs.is_empty() {
        return None;
    }
    let k = xs.partition_point(|&v| v < x);
    let i = if k == 0 {
        0
    } else if k == xs.len() || (x - xs[k - 1]) <= (xs[k] - x) {
        k - 1
    } else {
        k
    };
    if ys[i].is_finite() {
        return Some(i);
    }
    let after = (i + 1..xs.len()).find(|&j| ys[j].is_finite());
    let before = (0..i).rev().find(|&j| ys[j].is_finite());
    match (before, after) {
        (Some(b), Some(a)) => Some(if (x - xs[b]) <= (xs[a] - x) { b } else { a }),
        (b, a) => b.or(a),
    }
}

/// The index of a point at exactly `x` among `xs` (sorted) with a finite y.
pub(super) fn exactly(xs: &[f64], ys: &[f64], x: f64) -> Option<usize> {
    let k = xs.partition_point(|&v| v < x);
    (k..xs.len()).take_while(|&j| xs[j] == x).find(|&j| ys[j].is_finite())
}

impl Chart {
    /// The pointer at (x, y), in window pixels: the crosshair goes to the point nearest it, or
    /// away off the plot. Whether that changed what shows.
    pub fn hover(&mut self, x: f64, y: f64) -> bool {
        self.pointer_at = Some((x, y));
        let p = self.pick(x - self.rect.x as f64, y - self.rect.y as f64);
        let row = self.legend_item_at(x, y);
        let changed = p != self.pointer.hover || row != self.pointer.legend_hover;
        self.pointer.hover = p;
        self.pointer.legend_hover = row;
        changed
    }

    /// The point a press at (x, y), in window pixels, is for, as the caller numbers it: the one
    /// nearest to it in the plot; none on the legend, the axes and their titles, which have
    /// presses of their own.
    pub fn point_at(&self, x: f64, y: f64) -> Option<PointRef> {
        if self.legend_item_at(x, y).is_some() {
            return None;
        }
        self.point_ref(self.pick(x - self.rect.x as f64, y - self.rect.y as f64)?)
    }

    /// The pointer left the chart: its crosshair goes (the keyboard's shows again). Whether it
    /// showed.
    pub fn leave(&mut self) -> bool {
        self.pointer_at = None;
        let row = self.pointer.legend_hover.take().is_some();
        self.pointer.hover.take().is_some() || row
    }

    /// Moves the crosshair `d` points along the series in focus (Left, Right), from where it
    /// shows, within the range shown; with none yet, to the first point (the last going left).
    /// Whether it moved.
    pub fn step(&mut self, d: isize) -> bool {
        let to = match self.pointer.hover.or(self.pointer.cursor) {
            None => self.end_point(d < 0, None),
            Some(p) if !self.data.kind.has_axes() => self.next_slice(p.index, d),
            Some(p) => {
                let (xs, ys) = (&self.data.series[p.series].xs, &self.data.series[p.series].ys);
                let mut i = p.index as isize;
                let mut to = None;
                for _ in 0..d.unsigned_abs() {
                    let mut next = (1..).map(|k| i + k * d.signum()).take_while(|&j| j >= 0 && (j as usize) < ys.len() && self.in_view(xs[j as usize]));
                    match next.find(|&j| ys[j as usize].is_finite()) {
                        Some(j) => {
                            i = j;
                            to = Some(Pt { series: p.series, index: j as usize });
                        }
                        None => break,
                    }
                }
                to
            }
        };
        self.go(to)
    }

    /// Puts the series `d` further down the legend in focus (Up, Down), on its point nearest
    /// the crosshair's x. Whether it moved.
    pub fn step_series(&mut self, d: isize) -> bool {
        self.pointer.anchor = None;
        // A pie's slices are one series.
        if !self.data.kind.has_axes() || d == 0 {
            return false;
        }
        let shown: Vec<usize> = self.visible_series().collect();
        let Some(p) = self.pointer.hover.or(self.pointer.cursor) else { return self.go(self.end_point(false, None)) };
        let Some(at) = shown.iter().position(|&s| s == p.series) else { return false };
        let x = self.data.series[p.series].xs[p.index];
        let step = d.signum();
        let mut idx = at as isize + step;
        while idx >= 0 && (idx as usize) < shown.len() {
            let s = shown[idx as usize];
            if self.model.has_finite.get(s).copied().unwrap_or(true) {
                let series = &self.data.series[s];
                let r = self.view_range(&series.xs);
                if let Some(local) = nearest(&series.xs[r.clone()], &series.ys[r.clone()], x) {
                    return self.go(Some(Pt { series: s, index: r.start + local }));
                }
            }
            idx += step;
        }
        false
    }

    /// The first point of the series in focus (Home).
    pub fn home(&mut self) -> bool {
        let focus = self.pointer.hover.or(self.pointer.cursor).map(|p| p.series);
        self.go(self.end_point(false, focus))
    }

    /// The last point of the series in focus (End).
    pub fn end(&mut self) -> bool {
        let focus = self.pointer.hover.or(self.pointer.cursor).map(|p| p.series);
        self.go(self.end_point(true, focus))
    }

    /// Puts the keyboard's crosshair on `to`, the pointer's going until the pointer moves.
    /// Whether that changed what shows.
    fn go(&mut self, to: Option<Pt>) -> bool {
        self.pointer.anchor = None;
        let Some(to) = to else { return false };
        let changed = self.pointer.cursor != Some(to) || self.pointer.hover.is_some();
        self.set_cursor(Some(to));
        self.pointer.hover = None;
        if self.panels_on() {
            self.show_panel_of(to.series);
        }
        changed
    }

    /// Picks with the keys on a chart that picks ([`Chart::set_picks`]): the point under the
    /// crosshair (`d` 0), or with the crosshair moved `d` points on, everything from where the
    /// first such move started, its own point with it, to there. The crosshair is the one that
    /// shows, but the keyboard's while a pick is extended, whatever the pointer has come over
    /// since. Without one the key only puts it where a plain arrow does.
    pub(super) fn pick_by_key(&mut self, d: isize) -> Reply<ChartAction> {
        let anchor = self.pointer.anchor;
        let from = if anchor.is_some() { self.pointer.cursor } else { self.pointer.hover.or(self.pointer.cursor) };
        let Some(from) = from else { return Reply::changed(self.step(if d < 0 { -1 } else { 1 })) };
        let x_of = |chart: &Chart, p: Pt| chart.data.series[p.series].xs[p.index];
        let anchor = anchor.filter(|_| d != 0).unwrap_or_else(|| x_of(self, from));
        self.go(Some(from));
        self.step(d);
        self.pointer.anchor = (d != 0).then_some(anchor);
        let to = x_of(self, self.pointer.cursor.unwrap_or(from));
        self.picked_range(anchor, to).map_or(Reply::Redraw, |(from, to)| Reply::Action(ChartAction::Picked { from, to }))
    }

    /// The first (or `last`) point with a value of `series`, or of the first series shown, in
    /// the range shown; a pie's first or last slice shown.
    fn end_point(&self, last: bool, series: Option<usize>) -> Option<Pt> {
        if !self.data.kind.has_axes() {
            return self.end_slice(last);
        }
        let find_in = |s: usize| -> Option<Pt> {
            if !self.model.has_finite.get(s).copied().unwrap_or(true) {
                return None;
            }
            let (xs, ys) = (&self.data.series[s].xs, &self.data.series[s].ys);
            let mut range = self.view_range(xs);
            let index = if last { range.rfind(|&i| ys[i].is_finite()) } else { range.find(|&i| ys[i].is_finite()) }?;
            Some(Pt { series: s, index })
        };
        if let Some(s) = series.filter(|&s| !self.is_hidden(s)) {
            return find_in(s);
        }
        self.visible_series().find_map(find_in)
    }

    /// The point under (x, y), in pixels from the chart's top left.
    pub(super) fn pick(&self, x: f64, y: f64) -> Option<Pt> {
        let l = &self.layout;
        let ax = match self.body()? {
            Body::Pie(ring) => return self.pick_slice(*ring, x, y),
            Body::Axes(ax) => ax,
        };
        if !l.plot.contains(x, y) {
            return None;
        }
        if !ax.panels.is_empty() {
            let panel = ax.panels.iter().find(|p| y >= p.rect.y as f64 && y < (p.rect.bottom() + self.px(8.0)) as f64)?;
            return match self.data.kind {
                ChartKind::Scatter => self.pick_dot(x, y, Some(panel.series)),
                _ => self.pick_line(x, y, Some(panel.series)),
            };
        }
        let (c, v) = ax.xy(x, y);
        match self.data.kind {
            k if k.bars() => self.pick_bar(c, v),
            ChartKind::Scatter => self.pick_dot(x, y, None),
            _ => self.pick_line(c, v, None),
        }
    }

    /// Lines and areas: of each series' point nearest the pointer's x, the nearest in x, and of
    /// those at about the same x the nearest in value. Zoomed in, a point off the range shown
    /// is not taken. With `only`, of that series alone (its panel).
    fn pick_line(&self, c: f64, v: f64, only: Option<usize>) -> Option<Pt> {
        let l = &self.layout;
        let ax = l.axes();
        let x = ax.cat.value(c);
        let mut best: Option<(f64, f64, Pt)> = None;
        for s in self.visible_series().filter(|&s| only.is_none_or(|o| o == s)) {
            if !self.model.has_finite.get(s).copied().unwrap_or(true) {
                continue;
            }
            let series = &self.data.series[s];
            let r = self.view_range(&series.xs);
            let Some(local) = nearest(&series.xs[r.clone()], &series.ys[r.clone()], x) else { continue };
            let i = r.start + local;
            let p = Pt { series: s, index: i };
            let dx = (ax.cat.px(series.xs[i]) - c).abs();
            let dv = (self.value_px(p) - v).abs();
            let better = match best {
                None => true,
                Some((bx, bv, _)) => dx < bx - 0.5 || (dx <= bx + 0.5 && dv < bv),
            };
            if better {
                best = Some((dx, dv, p));
            }
        }
        best.map(|(_, _, p)| p)
    }

    /// Scatter: the dot nearest the pointer within reach (of series `only`, with panels).
    fn pick_dot(&self, x: f64, y: f64, only: Option<usize>) -> Option<Pt> {
        let l = &self.layout;
        let ax = l.axes();
        let reach = (DOT_REACH * self.scale) as f64;
        let (from, to) = (ax.cat.value(x - reach), ax.cat.value(x + reach));
        let mut best: Option<(f64, Pt)> = None;
        for s in self.visible_series().filter(|&s| only.is_none_or(|o| o == s)) {
            let series = &self.data.series[s];
            let val = self.val_of(s);
            let a = series.xs.partition_point(|&v| v < from.min(to));
            let b = series.xs.partition_point(|&v| v <= from.max(to));
            // A dense column of dots: the nearest by x is enough to search.
            for i in a..b.min(a + 50_000) {
                if !series.ys[i].is_finite() {
                    continue;
                }
                let (px, py) = (ax.cat.px(series.xs[i]), val.px(series.ys[i]));
                let d = (px - x).hypot(py - y);
                if d <= reach && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, Pt { series: s, index: i }));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Where point `p` is drawn along the values, in pixels: its value, or its stack's top.
    pub(super) fn value_px(&self, p: Pt) -> f64 {
        let l = &self.layout;
        let ax = l.axes();
        let series = &self.data.series[p.series];
        match (&self.model.slots, self.stacks.get(p.series).and_then(Option::as_ref)) {
            (Some(slots), Some(stack)) => ax.val.px(stack.hi[slots.of[p.series][p.index] as usize]),
            _ => self.val_of(p.series).px(series.ys[p.index]),
        }
    }

    /// The value bars and areas stand on: zero, or the axis's end nearest it.
    pub(super) fn base_value(&self) -> f64 {
        let v = &self.layout.axes().val;
        0f64.clamp(v.d0.min(v.d1), v.d0.max(v.d1))
    }

    /// Where the crosshair marks point `p`, in pixels from the chart's top left: on its line,
    /// at the end of its bar, in the middle of its wedge.
    pub(super) fn point_px(&self, p: Pt) -> Option<(f64, f64)> {
        let ax = match self.body()? {
            Body::Pie(ring) => return self.slice_middle(*ring, p.index),
            Body::Axes(ax) => ax,
        };
        match self.data.kind {
            k if k.bars() => {
                let (c0, c1, _, v1) = self.bar_span(p)?;
                let c = (c0 + c1) / 2.0;
                Some(ax.xy(c, v1))
            }
            _ => Some((ax.cat.px(*self.data.series[p.series].xs.get(p.index)?), self.value_px(p))),
        }
    }

    /// What the tooltip says for point `p`: its x as a heading (on an axis of numbers, after
    /// the axis's title), then a line per series shown with its value at that x (for lines, the
    /// point within a few pixels of it), the one in focus marked, the largest values first. A
    /// scatter chart's dot and a pie's slice have one line.
    pub(super) fn tooltip(&self, p: Pt) -> (String, Vec<TipRow>) {
        if !self.data.kind.has_axes() {
            return self.slice_tooltip(p.index);
        }
        let x = self.data.series[p.series].xs[p.index];
        let heading = match (&self.data.x, self.data.x_title.is_empty()) {
            (XScale::Number, false) => format!("{}: {}", self.data.x_title, self.x_label(x)),
            _ => self.x_label(x),
        };
        let row = |s: usize, i: usize| {
            let v = self.data.series[s].ys[i];
            let mut value = self.value_text(v);
            // Stacked to 100%, a series' share of its slot is its stack's height.
            if let (Stack::Percent, Some(slots), Some(stack)) = (self.stack(), &self.model.slots, self.stacks.get(s).and_then(Option::as_ref)) {
                let j = slots.of[s][i] as usize;
                value += &format!(" ({})", axis::percent((stack.hi[j] - stack.lo[j]).abs() / 100.0));
            }
            let q = Pt { series: s, index: i };
            let before = if q == p { self.before_at(s, x, v) } else { None };
            TipRow { item: s, label: self.item_label(s), value, v, focus: q == p, at: self.point_px(q), before }
        };
        if self.data.kind == ChartKind::Scatter {
            return (heading, vec![row(p.series, p.index)]);
        }
        let by_slot = self.data.kind.bars() || self.stack().on();
        let near = (SAME_X * self.scale) as f64;
        let mut rows: Vec<TipRow> = self
            .visible_series()
            .filter_map(|s| {
                let other = &self.data.series[s];
                let i = if s == p.series {
                    Some(p.index)
                } else if by_slot {
                    exactly(&other.xs, &other.ys, x)
                } else {
                    let l = &self.layout;
                    let ax = l.axes();
                    nearest(&other.xs, &other.ys, x).filter(|&i| (ax.cat.px(other.xs[i]) - ax.cat.px(x)).abs() <= near)
                };
                i.map(|i| row(s, i))
            })
            .collect();
        rows.sort_by(|a, b| b.v.total_cmp(&a.v));
        (heading, rows)
    }

    /// What the tooltip says of the run before for series `s` at `x`, where this run has `v`:
    /// its value at the same x (within a few pixels) and the change to this run, after the
    /// series' name where the run has one; None where the run before is not drawn or has no
    /// point there.
    fn before_at(&self, s: usize, x: f64, v: f64) -> Option<String> {
        if !self.previous_shown() {
            return None;
        }
        let prev = self.model.previous.series.get(s)?.as_ref()?;
        let l = &self.layout;
        let ax = l.axes();
        let near = (SAME_X * self.scale) as f64;
        let i = exactly(&prev.xs, &prev.ys, x).or_else(|| nearest(&prev.xs, &prev.ys, x).filter(|&i| (ax.cat.px(prev.xs[i]) - ax.cat.px(x)).abs() <= near))?;
        let was = prev.ys[i];
        let change = if was != 0.0 && v.is_finite() { format!(" · {}", axis::signed_percent((v - was) / was.abs() * 100.0)) } else { String::new() };
        if self.model.previous.name.is_some() {
            return Some(format!("{} {}{change}", self.previous_label(&prev.label), self.value_text(was)));
        }
        Some(format!("before {}{change}", self.value_text(was)))
    }
}
