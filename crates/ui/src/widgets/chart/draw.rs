//! Drawing a chart's picture: the title, the axes and their labels, the marks of every series
//! (with the run before under them), the names at the lines' ends, the values at the bars'
//! ends, the overview under a zoom and the legend. It is drawn into a buffer of its own when
//! what it shows changes (see `Chart::update`); what follows the pointer is drawn over a copy
//! of it each frame (see `overlay`). The marks of one series can be drawn on their own at an
//! offset, which the overlay does for a series singled out.
//!
//! Points are sorted by x once, when the data comes (`Chart::set_data`), so the pointer finds
//! the nearest point by binary search over the full series. What is drawn is reduced to at most
//! four points per pixel column (first, least, greatest, last), again only when the data, the
//! visible series, the zoom, the scales or the plot's width change; zoomed in, only the points
//! in the range shown (and one either side, where the line leaves the plot) are reduced, and
//! bars are drawn for those alone; a stacked chart's stacks are made again only when the data
//! or the series shown change, not the zoom. With panels the reduction is the same per series
//! (it depends on x alone) and each panel is drawn into the one picture with its own value
//! axis. The legend's figures are worked out with the view, over the points in the range shown.
//!
//! The axes, the marks and the legend are drawn into a picture of their own, drawn again only
//! when those or the theme or the size change; the legend's scroll draws the legend alone
//! again, over what lay under it. A frame copies that picture and draws over it what changes
//! with the pointer: the crosshair and its pills, the tooltip, the legend's values at the
//! crosshair, a zoom's band and its pill. Singling out a series copies instead the picture
//! washed with that series drawn again over it from its reduction, made once per picture and
//! series, so the pointer moving over 500,000 points costs a copy and a few lines; moving to
//! another series costs that series' marks once. The overview's line is reduced once per data
//! and series shown, not per zoom; a reference line's median or 95th percentile once per series
//! it is drawn for and view. A chart nobody hovers asks for no frames.

use super::clip::{self, Bounds};
use super::layout::{Body, END_NAME_INSET, LEGEND_FACE, LEGEND_NUM, Map, NUM_FACE, TICK_FACE, TICK_LEN};
use super::paint::Painter;
use super::{Chart, ChartKind, Reduced, Reduction, XScale, reduce};
use crate::canvas::{Canvas, Rect, blend};
use crate::metrics::{GAP, MARK_GAP};
use crate::text::Face;
use crate::theme::{SERIES_CONTRAST, contrast};
use crate::widgets::Ui;
use std::collections::HashMap;

/// Logical sizes: a series' line, a point's dot on a line with few points, a scatter chart's
/// dot (and when there are many), the run before's line.
pub(super) const LINE: f32 = 2.0;
const POINT: f32 = 6.0;
pub(super) const DOT: f32 = 7.0;
const SMALL_DOT: f32 = 3.0;
const PREVIOUS: f32 = 1.4;
/// How much thicker a series singled out is drawn.
pub(super) const EMPHASIS: f32 = 1.4;
/// A line with fewer points than one per this many pixels shows a dot on each.
const SPARSE: f32 = 12.0;
/// A scatter chart with more dots than this draws them small.
const MANY_DOTS: usize = 5_000;
/// The fill of an area over the background (of 255): from the line down to its base, so
/// areas that overlap stay apart; stacked, stronger, as stacks do not overlap.
const AREA_TOP: u32 = 95;
const AREA_BASE: u32 = 8;
const STACK_TOP: u32 = 210;
const STACK_BASE: u32 = 150;
/// A scatter chart's dots (of 255): see-through, so where they crowd the colour deepens.
pub(super) const SCATTER_ALPHA: u32 = 160;
/// The run before's line (of 255).
const PREVIOUS_ALPHA: u32 = 120;
/// How far the background washes over the plot under a series in focus (of 255).
const WASH: u32 = 175;
/// The contrast with the background that a colour of [`SERIES_CONTRAST`] keeps under a series the
/// caller chose, and how much more a stronger one keeps per step of its own above that: so the
/// others stay to be read (2.0 to 2.5 on Mocha and Latte), and none comes near the chosen one's
/// 3.0 or more. One wash for all would have to choose: enough of it to keep the strongest colours
/// back takes the weakest down to 1.7, and with those at 2.0 the strongest have 3.4.
const QUIET: f64 = 2.0;
const QUIET_MORE: f64 = 0.15;
/// The overview's line is reduced to this many columns, whatever its width, so a zoom of any
/// size finds it made.
const OVERVIEW_COLUMNS: i64 = 1024;

/// `msg` in the middle of `r`, in the quiet text colour: a chart that has nothing to draw.
pub(super) fn centered(c: &mut dyn Painter, ui: &mut Ui, r: Rect, msg: &str) {
    let face = Face::Sans;
    let w = (ui.text.measure(msg, face).ceil() as i32).min(r.w);
    let at = (r.x + (r.w - w) / 2, r.y + (r.h - ui.line_h(face)) / 2);
    c.text(ui.text, at, msg, face, ui.theme.fg_muted, r.w);
}

/// A line's pieces between its gaps, in pixels: in `f64`, as far off the plot as a zoom puts
/// them, until they are cut to it ([`clip`]).
pub(super) type Runs = Vec<Vec<(f64, f64)>>;

/// The points `at` gives for `indexes`, split into runs where a value is not finite (a gap).
pub(super) fn runs(indexes: &[u32], mut at: impl FnMut(usize) -> Option<(f64, f64)>) -> Runs {
    let mut out = vec![Vec::new()];
    for &i in indexes {
        match at(i as usize) {
            Some(p) => out.last_mut().expect("one run at least").push(p),
            None if out.last().is_some_and(|r| !r.is_empty()) => out.push(Vec::new()),
            None => {}
        }
    }
    out.retain(|r| !r.is_empty());
    out
}

/// `runs` cut into dashes of `on` pixels with `off` between, along their length: the run
/// before is drawn dashed.
fn dashes(runs: &[Vec<(f32, f32)>], on: f32, off: f32) -> Vec<Vec<(f32, f32)>> {
    let mut out = Vec::new();
    for run in runs {
        let mut dash: Vec<(f32, f32)> = Vec::new();
        // Where along the pattern of a dash and a gap the line is.
        let mut at = 0.0f32;
        for w in run.windows(2) {
            let (a, b) = (w[0], w[1]);
            let len = (b.0 - a.0).hypot(b.1 - a.1);
            let mut t = 0.0f32;
            while t < len {
                let drawing = at < on;
                let left = if drawing { on - at } else { on + off - at };
                let step = left.min(len - t);
                let p = |d: f32| if len > 0.0 { (a.0 + (b.0 - a.0) * d / len, a.1 + (b.1 - a.1) * d / len) } else { a };
                if drawing {
                    if dash.is_empty() {
                        dash.push(p(t));
                    }
                    dash.push(p(t + step));
                }
                t += step;
                at += step;
                if at >= on && drawing && !dash.is_empty() {
                    out.push(std::mem::take(&mut dash));
                }
                if at >= on + off {
                    at = 0.0;
                }
            }
        }
        if !dash.is_empty() {
            out.push(dash);
        }
    }
    out
}

impl Chart {
    /// The value axis series `s` is drawn on: its panel's, or the chart's.
    pub(super) fn val_of(&self, s: usize) -> &Map {
        self.layout.axes().panels.iter().find(|p| p.series == s).map_or(&self.layout.axes().val, |p| &p.val)
    }

    /// The series drawn: those shown, and with panels only those whose panel shows.
    pub(super) fn drawn_series(&self) -> Vec<usize> {
        let shown = self.visible_series();
        if self.layout.axes().panels.is_empty() {
            shown.collect()
        } else {
            shown.filter(|&s| self.layout.axes().panels.iter().any(|p| p.series == s)).collect()
        }
    }

    /// Where series `s`'s marks may go, from the chart's top left: the plot or its panel,
    /// grown by what a line or a dot reaches past it, except along x while zoomed, where the
    /// range shown ends.
    pub(super) fn marks_rect(&self, s: Option<usize>, ui: &Ui) -> Rect {
        let grow = ui.px(if self.data.kind == ChartKind::Scatter { DOT / 2.0 + 1.0 } else { LINE * EMPHASIS });
        let ax = self.layout.axes();
        let plot = s.and_then(|s| ax.panels.iter().find(|p| p.series == s)).map_or(self.layout.plot, |p| p.rect);
        let marks = plot.inset(-grow, -grow);
        if self.view.zoom.is_empty() {
            return marks;
        }
        let (from, len) = ax.span(plot);
        ax.band(marks, from, len)
    }

    /// Reduces each series drawn to what its line, area or dots need at the plot's width (see
    /// [`reduce`]), or takes every point when the reduction is off; and the run before's
    /// series. Zoomed in, of the points in the range shown and one either side.
    pub(super) fn make_reduction(&self) -> Reduction {
        let l = &self.layout;
        let ax = l.axes();
        let plot = l.plot;
        let shown = self.drawn_series();
        let mut reduced = vec![Reduced::default(); self.data.series.len()];
        let column = |x: f64| ax.cat.px(x).floor() as i64;
        // Indexes into a part of a series, made indexes into all of it.
        let from = |out: &mut Vec<u32>, start: usize| out.iter_mut().for_each(|i| *i += start as u32);
        for &s in &shown {
            let series = &self.data.series[s];
            let r = &mut reduced[s];
            let part = self.drawn_range(&series.xs);
            let (xs, ys) = (&series.xs[part.clone()], &series.ys[part.clone()]);
            match (self.data.kind, self.stacks.get(s).and_then(Option::as_ref), &self.model.slots) {
                (ChartKind::Area, Some(stack), Some(slots)) => {
                    let part = self.drawn_range(&slots.xs);
                    if self.reduce {
                        reduce::line(&slots.xs[part.clone()], &stack.hi[part.clone()], column, &mut r.points);
                        reduce::line(&slots.xs[part.clone()], &stack.lo[part.clone()], column, &mut r.lo);
                        from(&mut r.points, part.start);
                        from(&mut r.lo, part.start);
                    } else {
                        r.points = (part.start as u32..part.end as u32).collect();
                        r.lo = r.points.clone();
                    }
                }
                (k, ..) if k.lines() && self.reduce => {
                    reduce::line(xs, ys, column, &mut r.points);
                    from(&mut r.points, part.start);
                }
                (ChartKind::Scatter, ..) if self.reduce => {
                    let val = self.val_of(s);
                    let area = ax.panels.iter().find(|p| p.series == s).map_or(plot, |p| p.rect);
                    let mut seen = vec![false; (area.w.max(0) * area.h.max(0)) as usize];
                    // A dot on the plot's edge (the axis's end) is drawn too: only those wholly
                    // off it are left out, found in f64, as zoomed in a dot may be billions of
                    // pixels off.
                    let reach = f64::from(DOT * self.scale / 2.0).ceil();
                    let pixel = |x: f64, y: f64| {
                        let (px, py) = ((ax.cat.px(x) - f64::from(area.x)).floor(), (val.px(y) - f64::from(area.y)).floor());
                        let near = px >= -reach && px < f64::from(area.w) + reach && py >= -reach && py < f64::from(area.h) + reach;
                        near.then(|| ((px as i32).clamp(0, area.w - 1), (py as i32).clamp(0, area.h - 1)))
                    };
                    reduce::dots(xs, ys, pixel, area.w, &mut seen, &mut r.points);
                    from(&mut r.points, part.start);
                }
                (k, ..) if k.has_x_scale() => r.points = (part.start as u32..part.end as u32).collect(),
                _ => {}
            }
        }
        let mut previous = Vec::new();
        if self.previous_shown() {
            previous = vec![Vec::new(); self.data.series.len()];
            for &s in &shown {
                if let Some(Some(p)) = self.model.previous.series.get(s) {
                    let part = self.drawn_range(&p.xs);
                    reduce::line(&p.xs[part.clone()], &p.ys[part.clone()], column, &mut previous[s]);
                    from(&mut previous[s], part.start);
                }
            }
        }
        Reduction { series: reduced, previous }
    }

    /// The overview's line: the first series shown over the whole range, reduced to a fixed
    /// number of columns once per data, series and whole range, not per zoom; none while none
    /// shows. Hiding or showing another series that reaches further along x changes the whole
    /// range, and with it where the line's points fall.
    pub(super) fn make_overview(&mut self) {
        let s = self.visible_series().next();
        let key = (self.model.generation, s, self.shown.full_x);
        if !self.overview.is_for(&key) {
            let line = s.map_or_else(Vec::new, |s| self.overview_line(s));
            self.overview.set(key, line);
        }
    }

    /// Series `s` over the whole range, x and y from 0 to 1.
    fn overview_line(&self, s: usize) -> Vec<(f32, f32)> {
        let series = &self.data.series[s];
        let (a, b) = self.shown.full_x;
        let log = self.x_log();
        let f = |x: f64| if log { x.max(f64::MIN_POSITIVE).log10() } else { x };
        let (fa, fb) = (f(a), f(b));
        let span = (fb - fa).max(f64::MIN_POSITIVE);
        let mut kept = Vec::new();
        reduce::line(&series.xs, &series.ys, |x| ((f(x) - fa) / span * OVERVIEW_COLUMNS as f64).floor() as i64, &mut kept);
        let (lo, hi) =
            kept.iter().map(|&i| series.ys[i as usize]).filter(|v| v.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(v), h.max(v)));
        let range = if hi > lo { hi - lo } else { 1.0 };
        kept.iter()
            .map(|&i| (series.xs[i as usize], series.ys[i as usize]))
            .filter(|&(x, y)| x.is_finite() && y.is_finite())
            .map(|(x, y)| (((f(x) - fa) / span) as f32, ((y - lo) / range) as f32))
            .collect()
    }

    /// The picture washed towards the background over the plot (and the names at the lines'
    /// ends), with series `s` drawn again over it, a little thicker, and its name at its
    /// line's end in bold: made once per picture and series singled out, so a pointer moving
    /// along a series costs a copy of it. Under a series the caller chose the wash is lighter
    /// ([`quieten`]) than under the one in focus.
    pub(super) fn wash(&mut self, ui: &mut Ui, s: usize) {
        let (picture, focus) = (self.drawn, self.focus().is_some());
        if self.washed.is_for(&(picture, s, focus)) && self.washed.len() == self.image.len() {
            return;
        }
        let (w, h) = self.layout.size;
        // The wash alone, kept per picture: moving to another series copies it.
        if !self.wash_base.is_for(&(picture, focus)) || self.wash_base.len() != self.image.len() {
            let mut r = self.marks_rect(None, ui);
            if self.layout.axes().end_names > 0 {
                r.w = (self.layout.plot.right() + self.layout.axes().end_names - r.x).max(r.w);
            }
            let mut base = std::mem::take(self.wash_base.value_mut());
            base.clone_from(&self.image);
            if focus {
                Canvas::new(&mut base, w, h).fill_a(r, ui.theme.bg, WASH);
            } else {
                quieten(&mut base, w, r.intersect(&Rect::new(0, 0, w, h)), ui.theme.bg);
            }
            self.wash_base.set((picture, focus), base);
        }
        let mut washed = std::mem::take(self.washed.value_mut());
        washed.clone_from(&self.wash_base);
        let mut c = Canvas::new(&mut washed, w, h);
        let was = c.narrow_clip(self.marks_rect(Some(s), ui));
        match self.data.kind {
            k if k.bars() => self.paint_bars(&mut c, ui, &[s], (0.0, 0.0), None),
            ChartKind::Scatter => self.paint_dots(&mut c, ui, s, (0.0, 0.0), 255),
            _ => {
                self.paint_fill(&mut c, ui, s, (0.0, 0.0));
                self.paint_line(&mut c, ui, s, (0.0, 0.0), EMPHASIS);
            }
        }
        c.set_clip(was);
        // The values at the bars' ends again, unwashed: a stack's totals, or the values of the
        // series singled out, which would otherwise read faint against the background.
        if self.data.kind.bars() && self.layout.axes().bar_values {
            self.paint_bar_values(&mut c, ui, Some(s));
        }
        if let Some(&(_, y)) = self.end_names.iter().find(|e| e.0 == s) {
            let l = &self.layout;
            let ax = l.axes();
            let lh = ui.line_h(Face::SmallBold);
            c.fill(Rect::new(l.plot.right() + ui.px(2.0), y - lh / 2, ax.end_names - ui.px(2.0), lh), ui.theme.bg);
            self.paint_end_name(&mut c, ui, s, y, (0, 0), true);
        }
        self.washed.set((picture, s, focus), washed);
    }

    /// The chart's picture, the size of its rect, drawn in the buffer of the one before; what
    /// lies under the legend is kept for [`Chart::paint_legend_again`].
    pub(super) fn paint(&mut self, ui: &mut Ui) -> Vec<u32> {
        self.end_names = self.place_end_names(ui);
        let (w, h) = self.layout.size;
        let mut image = std::mem::take(self.image.value_mut());
        image.clear();
        image.resize((w.max(0) * h.max(0)) as usize, ui.theme.bg);
        self.paint_body(&mut Canvas::new(&mut image, w, h), ui);
        self.under_legend = pixels_of(&image, w, self.legend_area());
        self.paint_legend(&mut Canvas::new(&mut image, w, h), ui);
        self.legend_for = Some(self.pointer.legend_scroll);
        image
    }

    /// The picture but its legend: the title, the axes, the marks, the names at the lines'
    /// ends and the overview; or a pie's ring.
    pub(super) fn paint_body(&self, c: &mut dyn Painter, ui: &mut Ui) {
        self.paint_title(c, ui);
        match self.body() {
            Some(Body::Pie(_)) if self.wedges().is_empty() => return centered(c, ui, self.layout.plot, "Nothing to chart"),
            Some(Body::Pie(_)) => return self.paint_donut(c, ui, (0.0, 0.0), None),
            Some(Body::Axes(_)) => {}
            None => return,
        }
        self.paint_axes(c, ui);
        let drawn = self.drawn_series();
        match self.data.kind {
            k if k.bars() => {
                let was = c.narrow_clip(self.marks_rect(None, ui));
                self.paint_bars(c, ui, &drawn, (0.0, 0.0), None);
                c.set_clip(was);
                if self.layout.axes().bar_values {
                    self.paint_bar_values(c, ui, None);
                }
            }
            ChartKind::Scatter => {
                for &s in &drawn {
                    let was = c.narrow_clip(self.marks_rect(Some(s), ui));
                    self.paint_dots(c, ui, s, (0.0, 0.0), SCATTER_ALPHA);
                    c.set_clip(was);
                }
            }
            _ => {
                let was = c.narrow_clip(self.marks_rect(None, ui));
                self.paint_previous(c, ui);
                c.set_clip(was);
                for &s in &drawn {
                    let was = c.narrow_clip(self.marks_rect(Some(s), ui));
                    self.paint_fill(c, ui, s, (0.0, 0.0));
                    c.set_clip(was);
                }
                // The lines over every fill, so no area covers another series' line.
                for &s in &drawn {
                    let was = c.narrow_clip(self.marks_rect(Some(s), ui));
                    self.paint_line(c, ui, s, (0.0, 0.0), 1.0);
                    c.set_clip(was);
                }
            }
        }
        for &(s, y) in &self.end_names {
            self.paint_end_name(c, ui, s, y, (0, 0), false);
        }
        self.paint_overview(c, ui);
    }

    /// The title in bold; with one series its swatch and figure after it; and the note,
    /// quieter, with what a log axis left out.
    fn paint_title(&self, c: &mut dyn Painter, ui: &mut Ui) {
        let l = &self.layout;
        let r = l.title;
        if r.is_empty() {
            return;
        }
        let t = ui.theme;
        let mut x = r.x;
        if !self.data.title.is_empty() {
            x += c.text(ui.text, (x, r.y), &self.data.title, Face::Bold, t.fg, r.w) + ui.px(GAP);
        }
        let small_y = r.y + ui.text.metrics(Face::Bold).ascent - ui.text.metrics(Face::Small).ascent;
        if let Some(sw) = l.heading {
            c.round_rect(sw, 2.0 * ui.scale, self.item_color(t, 0));
            self.paint_heading_figure(c, ui, (0, 0), None);
            x = l.figure_at.right() + ui.px(GAP);
        }
        let note = self.note();
        if !note.is_empty() && x < r.right() {
            c.text(ui.text, (x, small_y), &note, Face::Small, t.fg_faint, r.right() - x);
        }
    }

    /// The one series' figure in the title line ("Last 1,234"), or `at` the crosshair its x
    /// and value there.
    pub(super) fn paint_heading_figure(&self, c: &mut dyn Painter, ui: &mut Ui, o: (i32, i32), at: Option<(String, String)>) {
        let (l, t) = (&self.layout, ui.theme);
        let r = l.figure_at;
        let y = r.y + o.1 + ui.text.metrics(Face::Bold).ascent - ui.text.metrics(LEGEND_FACE).ascent;
        let (label, value) = at.unwrap_or_else(|| (self.figure().label().to_string(), self.legend_value(0)));
        let mut x = r.x + o.0;
        x += c.text(ui.text, (x, y), &label, LEGEND_FACE, t.fg_muted, r.w) + ui.px(MARK_GAP);
        let num_y = y + ui.text.metrics(LEGEND_FACE).ascent - ui.text.metrics(LEGEND_NUM).ascent;
        c.text(ui.text, (x, num_y), &value, LEGEND_NUM, t.fg, (r.right() + o.0 - x).max(0) + ui.px(40.0));
    }

    /// The grid lines and labels of the values (per panel with panels, with the faint lines of
    /// a log axis), the axis line, the labels of x and the axes' titles.
    fn paint_axes(&self, c: &mut dyn Painter, ui: &mut Ui) {
        let (l, t) = (&self.layout, ui.theme);
        let ax = l.axes();
        let plot = l.plot;
        let nh = ui.line_h(NUM_FACE);
        let one = ui.px(1.0).max(1);
        let (w, _) = l.size;
        // The values: grid lines across the plot, labels beside or under it.
        for &v in &ax.val_minor {
            let p = ax.val.px(v).round() as i32;
            if ax.horizontal {
                c.dash(Rect::new(p, plot.y, one, plot.h), false, one, ui.px(3.0), t.grid_line, 255);
            } else {
                c.dash(Rect::new(plot.x, p, plot.w, one), true, one, ui.px(3.0), t.grid_line, 255);
            }
        }
        for (v, label) in &ax.val_ticks {
            let p = ax.val.px(*v).round() as i32;
            let lw = ui.text.measure(label, NUM_FACE).ceil() as i32;
            if ax.horizontal {
                c.fill(Rect::new(p, plot.y, one, plot.h), t.grid_line);
                let x = (p - lw / 2).clamp(0, (w - lw).max(0));
                c.text(ui.text, (x, plot.bottom() + ui.px(TICK_LEN)), label, NUM_FACE, t.fg_faint, lw + 1);
            } else {
                c.fill(Rect::new(plot.x, p, plot.w, one), t.grid_line);
                c.text(ui.text, (plot.x - ui.px(MARK_GAP) - lw, p - nh / 2), label, NUM_FACE, t.fg_faint, lw + 1);
            }
        }
        for panel in &ax.panels {
            let r = panel.rect;
            for (v, label) in &panel.ticks {
                let p = panel.val.px(*v).round() as i32;
                let lw = ui.text.measure(label, NUM_FACE).ceil() as i32;
                c.fill(Rect::new(r.x, p, r.w, one), t.grid_line);
                c.text(ui.text, (r.x - ui.px(MARK_GAP) - lw, p - nh / 2), label, NUM_FACE, t.fg_faint, lw + 1);
            }
            let base = panel.val.px(0f64.clamp(panel.val.d0.min(panel.val.d1), panel.val.d0.max(panel.val.d1))).round() as i32;
            c.fill(Rect::new(r.x, base.min(r.bottom() - one), r.w, one), t.line_strong);
            let name = self.item_label(panel.series);
            c.text(ui.text, (r.x + ui.px(MARK_GAP), r.y), &name, Face::SmallBold, t.fg, r.w);
        }
        if ax.panels.is_empty() {
            // The line the bars and areas stand on: zero, or the axis's end.
            let base = ax.val.px(self.base_value()).round() as i32;
            if ax.horizontal {
                c.fill(Rect::new(base, plot.y, one, plot.h), t.line_strong);
            } else {
                c.fill(Rect::new(plot.x, base.min(plot.bottom() - one), plot.w, one), t.line_strong);
            }
        } else {
            c.fill(Rect::new(plot.x, plot.bottom() - one, plot.w, one), t.line_strong);
        }
        // x: under the plot, or down its left side for bars across.
        let categories = matches!(self.data.x, XScale::Category(_));
        let th = ui.line_h(TICK_FACE);
        let face = if categories || ax.horizontal { TICK_FACE } else { NUM_FACE };
        let mut past = i32::MIN;
        for (x, label) in &ax.cat_ticks {
            let p = ax.cat.px(*x).round() as i32;
            if ax.cat_turned > 0 {
                // A small tick to the bar's middle, then the name drawn across on the
                // background on its own and turned to read upward, its end at the axis.
                c.fill(Rect::new(p, plot.bottom(), one, ui.px(TICK_LEN / 2.0)), t.line_strong);
                let len = (ui.text.measure(label, TICK_FACE).ceil() as i32).clamp(1, ax.cat_room.max(1));
                c.turned_text(ui.text, (p - th / 2, plot.bottom() + ui.px(TICK_LEN + 2.0)), label, TICK_FACE, t.fg_muted, t.bg, len, th);
                continue;
            }
            if ax.horizontal {
                let lw = (ui.text.measure(label, face).ceil() as i32).min(ax.cat_room);
                c.text(ui.text, (plot.x - ui.px(GAP) - lw, p - th / 2), label, face, t.fg_muted, ax.cat_room);
                continue;
            }
            let room = if categories { ax.cat_room.max(1) } else { w };
            let lw = (ui.text.measure(label, face).ceil() as i32).min(room);
            let lx = (p - lw / 2).clamp(0, (w - lw).max(0));
            if lx < past {
                continue;
            }
            if !categories {
                c.fill(Rect::new(p, plot.bottom(), one, ui.px(TICK_LEN)), t.line_strong);
            }
            c.text(ui.text, (lx, plot.bottom() + ui.px(TICK_LEN + 2.0)), label, face, t.fg_muted, room);
            // A category's name is cut to its slot less a gap already: the next one only has
            // to start past it. Times and numbers keep a gap between them.
            past = lx + lw + if categories { 1 } else { ui.px(GAP) };
        }
        let (under, over) = self.axis_titles();
        if !ax.title_under.is_empty() {
            let r = ax.title_under;
            let tw = (ui.text.measure(&under, Face::Small).ceil() as i32).min(r.w);
            c.text(ui.text, (r.x + (r.w - tw) / 2, r.y), &under, Face::Small, t.fg_muted, r.w);
        }
        if !ax.title_over.is_empty() {
            let r = ax.title_over;
            c.text(ui.text, (r.x, r.y), &over, Face::Small, t.fg_muted, r.w);
        }
    }

    /// Series `s`'s line as pixels from the chart's top left moved by `o`, in runs between
    /// gaps; and for a stacked area, the band between its stack's edges.
    pub(super) fn line_runs(&self, s: usize, o: (f64, f64)) -> (Option<Vec<(f64, f64)>>, Runs) {
        let l = &self.layout;
        let ax = l.axes();
        let r = &self.reduced.series[s];
        if let (Some(stack), Some(slots)) = (self.stacks.get(s).and_then(Option::as_ref), &self.model.slots) {
            let at = |v: &[f64], j: usize| (ax.cat.px(slots.xs[j]) + o.0, ax.val.px(v[j]) + o.1);
            let top: Vec<(f64, f64)> = r.points.iter().map(|&j| at(&stack.hi, j as usize)).collect();
            let mut band = top.clone();
            band.extend(r.lo.iter().rev().map(|&j| at(&stack.lo, j as usize)));
            return (Some(band), vec![top]);
        }
        let (series, val) = (&self.data.series[s], self.val_of(s));
        (None, runs(&r.points, |i| series.ys[i].is_finite().then(|| (ax.cat.px(series.xs[i]) + o.0, val.px(series.ys[i]) + o.1))))
    }

    /// The area under series `s`'s line (or its stacked band), at `o`: its colour strong at
    /// the line, fading towards the base.
    pub(super) fn paint_fill(&self, c: &mut dyn Painter, ui: &Ui, s: usize, o: (f64, f64)) {
        if self.data.kind != ChartKind::Area {
            return;
        }
        let color = self.item_color(ui.theme, s);
        let bounds = Bounds::around(c.clip(), f64::from(POINT.max(LINE) * ui.scale) + 2.0);
        let (band, runs) = self.line_runs(s, o);
        if let Some(band) = band {
            let p = self.layout.plot;
            let (top, bottom) = ((p.y as f64 + o.1) as f32, (p.bottom() as f64 + o.1) as f32);
            c.gradient_polygon(&clip::polygon(&band, bounds), color, (top, STACK_TOP), (bottom, STACK_BASE));
            return;
        }
        let val = self.val_of(s);
        let base = val.px(0f64.clamp(val.d0.min(val.d1), val.d0.max(val.d1))) + o.1;
        for run in &runs {
            let mut poly = Vec::with_capacity(run.len() + 2);
            poly.push((run[0].0, base));
            poly.extend_from_slice(run);
            poly.push((run[run.len() - 1].0, base));
            let top = run.iter().map(|p| p.1).fold(f64::INFINITY, f64::min).max(bounds.y0);
            c.gradient_polygon(&clip::polygon(&poly, bounds), color, (top as f32, AREA_TOP), (base.min(bounds.y1) as f32, AREA_BASE));
        }
    }

    /// Series `s`'s line at `o`, `thicker` times its width, with a dot on each point when they
    /// are few: cut to the clip in `f64` ([`clip`]) before the canvas draws it, so a zoom
    /// however deep draws it as it crosses the plot.
    pub(super) fn paint_line(&self, c: &mut dyn Painter, ui: &Ui, s: usize, o: (f64, f64), thicker: f32) {
        let color = self.item_color(ui.theme, s);
        let width = LINE * ui.scale * thicker;
        // Wider than a line or a point's dot reaches past its middle: what is cut off would draw
        // nothing within the clip.
        let bounds = Bounds::around(c.clip(), f64::from(POINT.max(LINE) * ui.scale * thicker) + 2.0);
        let (_, runs) = self.line_runs(s, o);
        let points: usize = runs.iter().map(Vec::len).sum();
        let sparse = (points as f32) * SPARSE * ui.scale <= self.layout.plot.w as f32;
        for run in &runs {
            c.lines(&clip::line(run, bounds), width, color, 255);
            if sparse || run.len() == 1 {
                for &(x, y) in run.iter().filter(|&&p| bounds.contains(p)) {
                    let p = (x as f32, y as f32);
                    c.dot(p, POINT * ui.scale * thicker.sqrt(), color, 255);
                }
            }
        }
    }

    /// The run before, dashed and faint in each series' colour, under the series.
    fn paint_previous(&self, c: &mut dyn Painter, ui: &Ui) {
        if !self.previous_shown() {
            return;
        }
        let l = &self.layout;
        let ax = l.axes();
        let bounds = Bounds::around(c.clip(), f64::from(LINE * ui.scale) + 2.0);
        for s in self.drawn_series() {
            let (Some(Some(p)), Some(kept)) = (self.model.previous.series.get(s), self.reduced.previous.get(s)) else { continue };
            let runs = runs(kept, |i| p.ys[i].is_finite().then(|| (ax.cat.px(p.xs[i]), ax.val.px(p.ys[i]))));
            let cut: Vec<Vec<(f32, f32)>> = runs.iter().flat_map(|r| clip::line(r, bounds)).collect();
            let dashed = dashes(&cut, 4.0 * ui.scale, 3.0 * ui.scale);
            c.lines(&dashed, PREVIOUS * ui.scale, self.item_color(ui.theme, s), PREVIOUS_ALPHA);
        }
    }

    /// Series `s`'s dots at `o`, small when there are many, at opacity `alpha`; those well off
    /// the clip are left out before they are made `f32`s.
    pub(super) fn paint_dots(&self, c: &mut dyn Painter, ui: &Ui, s: usize, o: (f64, f64), alpha: u32) {
        let l = &self.layout;
        let ax = l.axes();
        let count: usize = self.drawn_series().iter().map(|&s| self.reduced.series[s].points.len()).sum();
        let d = if count > MANY_DOTS { SMALL_DOT } else { DOT } * ui.scale;
        let bounds = Bounds::around(c.clip(), f64::from(d) + 2.0);
        let (color, series, val) = (self.item_color(ui.theme, s), &self.data.series[s], self.val_of(s));
        for &i in &self.reduced.series[s].points {
            let p = (ax.cat.px(series.xs[i as usize]) + o.0, val.px(series.ys[i as usize]) + o.1);
            if bounds.contains(p) {
                let p = (p.0 as f32, p.1 as f32);
                c.dot(p, d, color, alpha);
            }
        }
    }

    /// Where the series are named at their lines' last points in the range shown: moved apart
    /// so none overlap. Kept with the picture for the overlay, which draws the one singled
    /// out again.
    fn place_end_names(&self, ui: &Ui) -> Vec<(usize, i32)> {
        let l = &self.layout;
        let ax = l.axes();
        if ax.end_names == 0 {
            return Vec::new();
        }
        let gap = ui.line_h(LEGEND_FACE);
        let mut items: Vec<(usize, i32)> = self
            .visible_series()
            .filter_map(|s| {
                let series = &self.data.series[s];
                let r = self.view_range(&series.xs);
                let last = r.rev().find(|&i| series.ys[i].is_finite())?;
                Some((s, ax.val.px(series.ys[last]).round() as i32))
            })
            .collect();
        spread(&mut items, gap, l.plot.y + gap / 2, l.plot.bottom() - gap / 2);
        items
    }

    /// Series `s`'s name at a line's end, its middle at `y`, in the quiet text colour after a
    /// dash of its own; bold in the foreground when `strong`.
    pub(super) fn paint_end_name(&self, c: &mut dyn Painter, ui: &mut Ui, s: usize, y: i32, o: (i32, i32), strong: bool) {
        let (l, t) = (&self.layout, ui.theme);
        let ax = l.axes();
        let x = l.plot.right() + o.0 + ui.px(3.0);
        let y = y + o.1;
        let thick = ui.px(2.0).max(1);
        c.fill(Rect::new(x, y - thick / 2, ui.px(6.0), thick), self.item_color(t, s));
        let face = if strong { Face::SmallBold } else { LEGEND_FACE };
        let room = ax.end_names - ui.px(END_NAME_INSET);
        c.text(
            ui.text,
            (l.plot.right() + o.0 + ui.px(END_NAME_INSET), y - ui.line_h(face) / 2),
            &self.item_label(s),
            face,
            if strong { t.fg } else { t.fg_muted },
            room,
        );
    }

    /// The overview under a zoom: a track with the whole range's line of the first series
    /// shown, and over it the range shown, which a drag pans.
    fn paint_overview(&self, c: &mut dyn Painter, ui: &Ui) {
        let (l, t) = (&self.layout, ui.theme);
        let ax = l.axes();
        let r = ax.overview;
        if r.is_empty() {
            return;
        }
        let radius = 3.0 * ui.scale;
        c.round_rect(r, radius, t.line);
        c.round_rect(r.inset(1, 1), radius - 1.0, t.alt);
        let inner = r.inset(ui.px(2.0), 1);
        let pts: Vec<(f32, f32)> =
            self.overview.iter().map(|&(x, y)| (inner.x as f32 + x * inner.w as f32, inner.bottom() as f32 - 0.5 - y * (inner.h as f32 - 1.0))).collect();
        if pts.len() > 1 {
            let was = c.narrow_clip(r);
            c.lines(std::slice::from_ref(&pts), ui.scale.max(1.0), t.fg_faint, 255);
            c.set_clip(was);
        }
        let m = self.overview_map();
        let (a, b) = (m.px(self.shown.x_range.0).round() as i32, m.px(self.shown.x_range.1).round() as i32);
        let thumb = Rect::new(a, r.y - 1, (b - a).max(ui.px(4.0)), r.h + 2);
        c.round_rect_a(thumb, radius, t.accent, 48);
        let one = ui.px(1.0).max(1);
        for e in [Rect::new(thumb.x, thumb.y, thumb.w, one), Rect::new(thumb.x, thumb.bottom() - one, thumb.w, one)] {
            c.fill(e, t.accent);
        }
        for e in [Rect::new(thumb.x, thumb.y, one, thumb.h), Rect::new(thumb.right() - one, thumb.y, one, thumb.h)] {
            c.fill(e, t.accent);
        }
    }
}

/// Moves `items` (each a key and a y) apart to at least `gap` between neighbours, within `top`
/// and `bottom`, as little as that takes: down from the top first, then up from the bottom
/// where the last went past it.
pub(super) fn spread(items: &mut [(usize, i32)], gap: i32, top: i32, bottom: i32) {
    items.sort_by_key(|i| i.1);
    for i in 1..items.len() {
        items[i].1 = items[i].1.max(items[i - 1].1 + gap);
    }
    if let Some(last) = items.last() {
        let over = last.1 - bottom;
        if over > 0 {
            items.iter_mut().for_each(|i| i.1 -= over);
        }
    }
    for i in (0..items.len().saturating_sub(1)).rev() {
        items[i].1 = items[i].1.min(items[i + 1].1 - gap);
    }
    if let Some(first) = items.first() {
        let under = top - first.1;
        if under > 0 {
            items.iter_mut().for_each(|i| i.1 += under);
        }
    }
}

/// Takes the pixels of `r`, which lies within the `w` pixels wide `image`, towards the background
/// `bg`, each colour as far as [`quiet`] says.
fn quieten(image: &mut [u32], w: i32, r: Rect, bg: u32) {
    let mut made: HashMap<u32, u32> = HashMap::new();
    // Most pixels are the colour of the one before.
    let mut last = (bg, bg);
    for y in r.y..r.bottom() {
        for p in &mut image[(y * w + r.x) as usize..][..r.w.max(0) as usize] {
            if *p != last.0 {
                last = (*p, *made.entry(*p).or_insert_with(|| quiet(*p, bg)));
            }
            *p = last.1;
        }
    }
}

/// `color` taken towards the background `bg` until it has the contrast with it that [`QUIET`]
/// and [`QUIET_MORE`] leave a series' colour; a fainter one, as the grid's or a mark's edge, half
/// of what it has above none, which meets a series' where those start.
pub(super) fn quiet(color: u32, bg: u32) -> u32 {
    let own = contrast(color, bg);
    let more = own - SERIES_CONTRAST;
    let keep = if more > 0.0 { QUIET + more * QUIET_MORE } else { 1.0 + (own - 1.0) * (QUIET - 1.0) / (SERIES_CONTRAST - 1.0) };
    // The furthest towards the background, in steps of the canvas's blend, that still has it.
    let (mut near, mut far) = (0, 255);
    while far - near > 1 {
        let mid = (near + far) / 2;
        if contrast(blend(color, bg, mid), bg) >= keep {
            near = mid;
        } else {
            far = mid;
        }
    }
    blend(color, bg, near)
}

/// The pixels of `r`, which lies within the `w` pixels wide `image`, row after row.
fn pixels_of(image: &[u32], w: i32, r: Rect) -> Vec<u32> {
    if r.is_empty() {
        return Vec::new();
    }
    (r.y..r.bottom()).flat_map(|y| image[(y * w + r.x) as usize..][..r.w as usize].iter().copied()).collect()
}
