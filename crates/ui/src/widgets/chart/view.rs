//! What shows of the data: the zoom along x and its steps, the extents of x and the values
//! over the series and the range shown, the stacks, the legend's figures and a reference
//! line's value over that range, and what a log axis sets aside.
//!
//! The values, and x when it holds numbers on a line, area or scatter chart, may be drawn on a
//! log scale (`ChartData::y_log`, `ChartData::x_log`): ticks at the powers of ten, with 2
//! and 5 between them while the range is small enough, and faint dotted lines at the other
//! steps of each decade where a decade is long enough to hold them apart. A log axis has no
//! place for zero and below, so those points are set aside while it shows: not drawn, not
//! picked, and counted on the title line.

use super::data::{crossing, finite_or, stack_series};
use super::{Chart, ChartKind, Figure, Reference, Shown, Stack, XScale, axis};

impl Chart {
    /// Zooms into `lo..hi` along x (in x as the data has it, either way round), cut to the
    /// range shown; categories are taken whole, at least one. The values' axis follows what
    /// shows of the data there, and the reduction is made for that range. Whether it zoomed.
    pub fn zoom_to(&mut self, lo: f64, hi: f64) -> bool {
        if !self.zoomable() || !lo.is_finite() || !hi.is_finite() {
            return false;
        }
        self.update_view();
        let (a, b) = self.shown.x_range;
        let (lo, hi) = self.whole_categories(lo.min(hi).max(a), lo.max(hi).min(b));
        if hi <= lo || (lo, hi) == (a, b) {
            return false;
        }
        self.view.zoom.push((lo, hi));
        self.zoomed();
        true
    }

    /// Whether the chart has an x to zoom along.
    pub(super) fn zoomable(&self) -> bool {
        self.data.kind.has_axes() && !self.data.series.is_empty() && self.message.is_none()
    }

    /// `lo..hi` with categories taken whole, at least one: from the first whose middle it
    /// spans to the last. Other x as it is.
    pub(super) fn whole_categories(&self, lo: f64, hi: f64) -> (f64, f64) {
        if !matches!(self.data.x, XScale::Category(_)) {
            return (lo, hi);
        }
        let (mut first, mut last) = (lo.ceil(), hi.floor());
        if first > last {
            first = ((lo + hi) / 2.0).round();
            last = first;
        }
        (first - 0.5, last + 0.5)
    }

    /// The zoom changed: the view is made again, the pointer's crosshair goes and the
    /// keyboard's goes when it is out of the range now shown.
    pub(super) fn zoomed(&mut self) {
        self.view.generation += 1;
        self.pointer.hover = None;
        if self.pointer.cursor.is_some_and(|p| !self.in_view(self.data.series[p.series].xs[p.index])) {
            self.set_cursor(None);
        }
    }

    /// Shows `lo..hi` in place of the innermost zoom (a first zoom when there is none), kept
    /// within the whole range at the same width: a wheel's zoom or pan, which should not add a
    /// step for Alt+Left at every turn. The whole range or more is no zoom. Whether it moved.
    pub(super) fn zoom_in_place(&mut self, lo: f64, hi: f64) -> bool {
        if !self.zoomable() || !(lo.is_finite() && hi.is_finite() && hi > lo) {
            return false;
        }
        self.update_view();
        let (a, b) = self.shown.full_x;
        let log = self.x_log();
        let (f, g) = if log {
            (f64::log10 as fn(f64) -> f64, (|v: f64| 10f64.powf(v)) as fn(f64) -> f64)
        } else {
            ((|v| v) as fn(f64) -> f64, (|v| v) as fn(f64) -> f64)
        };
        let (fa, fb, mut flo, mut fhi) = (f(a), f(b), f(lo), f(hi));
        if fhi - flo >= fb - fa {
            return self.zoom_reset();
        }
        if flo < fa {
            (flo, fhi) = (fa, fhi + fa - flo);
        }
        if fhi > fb {
            (flo, fhi) = (flo - (fhi - fb), fb);
        }
        let (lo, hi) = self.whole_categories(g(flo).max(a), g(fhi).min(b));
        if hi <= lo || (lo, hi) == (a, b) {
            return self.zoom_reset();
        }
        if self.view.zoom.last() == Some(&(lo, hi)) {
            return false;
        }
        match self.view.zoom.last_mut() {
            Some(z) => *z = (lo, hi),
            None => self.view.zoom.push((lo, hi)),
        }
        self.zoomed();
        true
    }

    /// Zooms around `at` (pixels along x from the chart's top left) by `factor` of the range
    /// shown: under one in, over one out. Whether it moved.
    pub(super) fn zoom_around(&mut self, at: f64, factor: f64) -> bool {
        self.update_view();
        let (lo, hi) = self.shown.x_range;
        let m = &self.layout.axes().cat;
        if self.x_log() {
            let (a, b, c) = (lo.log10(), hi.log10(), m.value(at).log10());
            return self.zoom_in_place(10f64.powf(c - (c - a) * factor), 10f64.powf(c + (b - c) * factor));
        }
        let c = m.value(at);
        let (mut a, mut b) = (c - (c - lo) * factor, c + (hi - c) * factor);
        if matches!(self.data.x, XScale::Category(_)) && factor < 1.0 && (b - a).round() >= (hi - lo).round() {
            // Whole categories: at least one fewer each turn in.
            (a, b) = (lo + if c - lo > hi - c { 1.0 } else { 0.0 }, hi - if c - lo > hi - c { 0.0 } else { 1.0 });
        }
        self.zoom_in_place(a, b)
    }

    /// Moves the range shown by `share` of its width (negative to the left). Whether it moved.
    pub(super) fn pan_by(&mut self, share: f64) -> bool {
        let Some((lo, hi)) = self.zoom() else { return false };
        if self.x_log() {
            let d = (hi.log10() - lo.log10()) * share;
            return self.zoom_in_place(lo * 10f64.powf(d), hi * 10f64.powf(d));
        }
        let mut d = (hi - lo) * share;
        if matches!(self.data.x, XScale::Category(_)) {
            d = if d.abs() < 1.0 { d.signum() } else { d.round() };
        }
        self.zoom_in_place(lo + d, hi + d)
    }

    /// Zooms out a step: to the range zoomed into before, or the whole range after the first.
    /// Whether it was zoomed in.
    pub fn zoom_out(&mut self) -> bool {
        let out = self.view.zoom.pop().is_some();
        if out {
            self.view.generation += 1;
            self.pointer.hover = None;
        }
        out
    }

    /// The whole range again, however deep the zoom. Whether it was zoomed in.
    pub fn zoom_reset(&mut self) -> bool {
        let out = !self.view.zoom.is_empty();
        if out {
            self.view.zoom.clear();
            self.view.generation += 1;
            self.pointer.hover = None;
        }
        out
    }

    /// Puts back what a log axis set aside, then sets aside what the scales drawn now have no
    /// place for: values at zero or below on a log y, points whose x is at zero or below on a
    /// log x. They are gaps meanwhile, so nothing draws, picks or stacks them.
    pub(super) fn set_aside_for_log(&mut self) {
        let Chart { data, model, .. } = self;
        for (s, i, v) in model.set_aside.drain(..) {
            data.series[s as usize].ys[i as usize] = v;
        }
        let (x_log, y_log) = (self.x_log(), self.y_log());
        if !x_log && !y_log {
            return;
        }
        let Chart { data, model, .. } = self;
        let set_aside = &mut model.set_aside;
        for (s, series) in data.series.iter_mut().enumerate() {
            for (i, (&x, y)) in series.xs.iter().zip(series.ys.iter_mut()).enumerate() {
                if y.is_finite() && ((y_log && *y <= 0.0) || (x_log && x <= 0.0)) {
                    set_aside.push((s as u32, i as u32, *y));
                    *y = f64::NAN;
                }
            }
        }
    }

    /// Whether `x` is in the range shown along x.
    pub(super) fn in_view(&self, x: f64) -> bool {
        self.view.zoom.last().is_none_or(|&(lo, hi)| x >= lo && x <= hi)
    }

    /// The points of a series sorted by x (`xs`) in the range shown, as a range of indexes.
    pub(super) fn view_range(&self, xs: &[f64]) -> std::ops::Range<usize> {
        match self.view.zoom.last() {
            Some(&(lo, hi)) => xs.partition_point(|&x| x < lo)..xs.partition_point(|&x| x <= hi),
            None => 0..xs.len(),
        }
    }

    /// The points to draw of a series sorted by x: those in the range shown and, zoomed in,
    /// one either side, which a line leaves the plot towards.
    pub(super) fn drawn_range(&self, xs: &[f64]) -> std::ops::Range<usize> {
        let r = self.view_range(xs);
        if self.view.zoom.is_empty() { r } else { r.start.saturating_sub(1)..(r.end + 1).min(xs.len()) }
    }

    /// The points whose bars may show, of a series sorted by x: those [`Chart::drawn_range`]
    /// gives, with every point at the x either side, whose bars stand in one place and may
    /// reach into the plot.
    pub(super) fn bars_range(&self, xs: &[f64]) -> std::ops::Range<usize> {
        let r = self.drawn_range(xs);
        if self.view.zoom.is_empty() || r.is_empty() {
            return r;
        }
        let (first, last) = (xs[r.start], xs[r.end - 1]);
        xs[..r.start].partition_point(|&x| x < first)..r.end + xs[r.end..].partition_point(|&x| x <= last)
    }

    /// The ranges for the series shown, made again when the data, the series shown, the zoom
    /// or the scales changed; and the stacks, made again only when the data, the kind, the
    /// scales or the series shown changed: they hold every slot, whatever the zoom.
    pub(super) fn update_view(&mut self) {
        let key = (self.model.generation, self.view.generation);
        if self.shown.is_for(&key) {
            return;
        }
        let shown: Vec<usize> = self.visible_series().collect();
        let stacks_key = (self.model.generation, self.view.hidden.clone());
        if !self.stacks.is_for(&stacks_key) {
            let mut stacks = vec![None; self.data.series.len()];
            if let (stack @ (Stack::Sum | Stack::Percent), Some(slots)) = (self.stack(), &self.model.slots) {
                let split = self.data.kind.bars();
                for (s, layer) in stack_series(&self.data, slots, &shown, split, stack == Stack::Percent) {
                    stacks[s] = Some(layer);
                }
            }
            self.stacks.set(stacks_key, stacks);
        }
        let full_x = self.x_extent(&shown);
        let x_range = self.view.zoom.last().copied().unwrap_or(full_x);
        let y_range = self.y_extent(&shown);
        let left_out =
            self.model.set_aside.iter().filter(|&&(s, i, _)| !self.is_hidden(s as usize) && self.in_view(self.data.series[s as usize].xs[i as usize])).count();
        let figures = (0..self.items()).map(|i| self.figure_of(i)).collect();
        self.shown.set(key, Shown { x_range, y_range, full_x, left_out, figures });
    }

    /// The legend's figure of item `item` over the range shown: of a series' values there, or
    /// a pie slice's value.
    pub(super) fn figure_of(&self, item: usize) -> f64 {
        if !self.data.kind.has_axes() {
            return self.data.series[0].ys[item];
        }
        let s = &self.data.series[item];
        let mut values = s.ys[self.view_range(&s.xs)].iter().copied().filter(|v| v.is_finite());
        match self.figure() {
            Figure::Total => values.sum(),
            Figure::Count => values.count() as f64,
            Figure::Last => values.next_back().unwrap_or(f64::NAN),
            Figure::Min => values.fold(f64::NAN, f64::min),
            Figure::Max => values.fold(f64::NAN, f64::max),
            Figure::Avg => {
                let (n, sum) = values.fold((0usize, 0.0), |(n, sum), v| (n + 1, sum + v));
                if n == 0 { f64::NAN } else { sum / n as f64 }
            }
        }
    }

    /// The reference line's value for series `s`, over the range shown; worked out once per
    /// series, view and reference, as a median sorts the series' values.
    pub(super) fn reference_value(&mut self, s: usize) -> Option<f64> {
        let r = self.view.reference?;
        if let Reference::Value(v) = r {
            return v.is_finite().then_some(v);
        }
        let key = self.reference_key(r);
        if !self.reference_values.is_for(&key) {
            self.reference_values.set(key, Vec::new());
        }
        if let Some(&(_, v)) = self.reference_values.iter().find(|e| e.0 == s) {
            return v.is_finite().then_some(v);
        }
        let series = self.data.series.get(s)?;
        let mut values: Vec<f64> = series.ys[self.view_range(&series.xs)].iter().copied().filter(|v| v.is_finite()).collect();
        let v = if values.is_empty() {
            f64::NAN
        } else {
            match r {
                Reference::Mean => values.iter().sum::<f64>() / values.len() as f64,
                Reference::Median | Reference::P95 => {
                    let q = if r == Reference::Median { 0.5 } else { 0.95 };
                    let k = ((values.len() - 1) as f64 * q).round() as usize;
                    *values.select_nth_unstable_by(k, f64::total_cmp).1
                }
                Reference::Value(v) => v,
            }
        };
        self.reference_values.value_mut().push((s, v));
        v.is_finite().then_some(v)
    }

    /// What the reference line's values are worked out for: the data's and the view's
    /// generations, and reference `r`.
    pub(super) fn reference_key(&self, r: Reference) -> (u64, u64, Reference) {
        (self.model.generation, self.view.generation, r)
    }

    /// The extent of series `s`'s values in the range shown, for its own panel: from zero for
    /// areas, the ends the data fixes, rounded out by the panel's ticks later.
    pub(super) fn series_y_extent(&self, s: usize) -> (f64, f64) {
        let log = self.y_log();
        let series = &self.data.series[s];
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut take = |v: f64| {
            if v.is_finite() && (!log || v > 0.0) {
                (lo, hi) = (lo.min(v), hi.max(v));
            }
        };
        series.ys[self.view_range(&series.xs)].iter().for_each(|&v| take(v));
        if let Some(&(x0, x1)) = self.view.zoom.last()
            && self.data.kind != ChartKind::Scatter
        {
            take(crossing(series, x0));
            take(crossing(series, x1));
        }
        if self.data.kind == ChartKind::Area {
            take(0.0);
        }
        self.settle_y(lo, hi)
    }

    /// The extent along x of the series shown (all of them when none is): the data's ends for
    /// lines, areas and dots, the slots' with half a bar's room for bars, the categories with
    /// half of one for text. On a log x, from the first x above zero.
    pub(super) fn x_extent(&self, shown: &[usize]) -> (f64, f64) {
        if let XScale::Category(names) = &self.data.x {
            let n = self.model.slots.as_ref().map_or(0, |s| s.xs.len()).max(names.len()).max(1);
            return (-0.5, n as f64 - 0.5);
        }
        let log = self.x_log();
        let all: Vec<usize> = (0..self.data.series.len()).collect();
        let series = if shown.is_empty() { &all[..] } else { shown };
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        if let Some(slots) = self.model.slots.as_ref().filter(|_| self.data.kind.bars()) {
            if let (Some(&a), Some(&b)) = (slots.xs.first(), slots.xs.last()) {
                (lo, hi) = (a - slots.width / 2.0, b + slots.width / 2.0);
            }
        } else {
            for &s in series {
                let xs = &self.data.series[s].xs;
                let from = if log { xs.partition_point(|&x| x <= 0.0) } else { 0 };
                if let (Some(&a), Some(&b)) = (xs.get(from), xs.last()) {
                    (lo, hi) = (lo.min(a), hi.max(b));
                }
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return if log { (1.0, 10.0) } else { (0.0, 1.0) };
        }
        if log {
            // Padded by a share of the decades, as a linear axis is by a share of its length.
            let (a, b) = (lo.log10(), hi.log10());
            let pad = if b - a <= 0.0 {
                0.5
            } else if self.data.kind == ChartKind::Scatter {
                (b - a) * 0.03
            } else {
                0.0
            };
            return (10f64.powf(a - pad), 10f64.powf(b + pad));
        }
        if hi - lo <= 0.0 {
            // One x: an hour either side of a time, a unit either side of a number (kept finite).
            let pad = if matches!(self.data.x, XScale::Time { .. }) { axis::HOUR as f64 } else { (lo.abs() * 0.1).max(1.0) };
            return (finite_or(lo - pad, -f64::MAX), finite_or(hi + pad, f64::MAX));
        }
        if self.data.kind == ChartKind::Scatter {
            let pad = (hi - lo) * 0.03;
            if pad.is_finite() {
                return (finite_or(lo - pad, lo), finite_or(hi + pad, hi));
            }
        }
        (lo, hi)
    }

    /// The extent of the values shown in the range shown: the stacks' for a stacked chart, from
    /// zero for areas, columns and bars, and the ends the data fixes. Zoomed in, a line counts
    /// where it crosses the plot's ends too. On a log axis, the values above zero only.
    pub(super) fn y_extent(&self, shown: &[usize]) -> (f64, f64) {
        let log = self.y_log();
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut take = |v: f64| {
            if v.is_finite() && (!log || v > 0.0) {
                (lo, hi) = (lo.min(v), hi.max(v));
            }
        };
        if !self.data.kind.has_axes() {
            take(0.0);
        } else if let Some(slots) = self.model.slots.as_ref().filter(|_| self.stack().on()) {
            let r = self.drawn_range(&slots.xs);
            for stack in self.stacks.iter().flatten() {
                stack.lo[r.clone()].iter().chain(&stack.hi[r.clone()]).for_each(|&v| take(v));
            }
        } else {
            let lines = self.data.kind.lines();
            for &s in shown {
                let series = &self.data.series[s];
                series.ys[self.view_range(&series.xs)].iter().for_each(|&v| take(v));
                if let (true, Some(&(x0, x1))) = (lines, self.view.zoom.last()) {
                    take(crossing(series, x0));
                    take(crossing(series, x1));
                }
            }
        }
        if self.previous_shown() {
            for p in self.model.previous.series.iter().flatten() {
                p.ys[self.view_range(&p.xs)].iter().for_each(|&v| take(v));
            }
        }
        // Areas and bars stand on zero.
        if self.data.kind.stacks() {
            take(0.0);
        }
        self.settle_y(lo, hi)
    }

    /// The values' extent from what the data holds (`lo..hi`, infinite for nothing): a range
    /// when there is nothing, 100% stacked as 100% exactly, the ends the data fixes, and room
    /// around a single value.
    pub(super) fn settle_y(&self, mut lo: f64, mut hi: f64) -> (f64, f64) {
        let log = self.y_log();
        if !lo.is_finite() {
            (lo, hi) = if log { (1.0, 10.0) } else { (0.0, 1.0) };
        }
        // Stacked to 100%: the axis is 100% exactly, not a sum's rounding past it.
        if self.stack() == Stack::Percent {
            if !log {
                lo = if lo < -1e-6 { -100.0 } else { 0.0 };
            }
            hi = if hi > 1e-6 { 100.0 } else { 0.0 };
        }
        // A log axis cannot end at zero or below: such an end the data fixes is not taken.
        let fixed = |v: Option<f64>| v.filter(|v| v.is_finite() && (!log || *v > 0.0));
        let (fixed_lo, fixed_hi) = (fixed(self.data.y_min), fixed(self.data.y_max));
        if let Some(v) = fixed_lo {
            lo = v;
        }
        if let Some(v) = fixed_hi {
            hi = v;
        }
        if hi <= lo && !log && self.axis_ms().is_some() && fixed_lo.is_none() && fixed_hi.is_none() {
            // One duration: room by its size, as a second either side of 2 ms would hide it, and
            // none below zero, where there is no duration.
            (lo, hi) = if lo > 0.0 { (lo * 0.9, lo * 1.1) } else { (0.0, 1.0) };
        } else if hi <= lo && log {
            // One value: in the middle of a decade, unless an end is fixed.
            let half = 10f64.sqrt();
            match (fixed_lo, fixed_hi) {
                (None, Some(_)) => lo = hi / half,
                (Some(_), _) => hi = lo * half,
                (None, None) => (lo, hi) = (lo / half, hi * half),
            }
        } else if hi <= lo {
            // One value: in the middle, unless an end is fixed (kept finite near f64::MAX).
            let pad = (lo.abs() * 0.1).max(1.0);
            match (fixed_lo, fixed_hi) {
                (None, Some(_)) => lo = finite_or(hi - pad, -f64::MAX),
                (Some(_), _) => hi = finite_or(lo + pad, f64::MAX),
                (None, None) => (lo, hi) = (finite_or(lo - pad, -f64::MAX), finite_or(hi + pad, f64::MAX)),
            }
        }
        (lo, hi)
    }
}
