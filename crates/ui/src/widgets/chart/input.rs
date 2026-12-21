//! The input a chart takes: its keys, the pointer over its plot, its legend, its axis titles
//! and its overview, a zoom's drag and the overview's pan, and the wheel.

use super::layout::{self, Body};
use super::{Chart, ChartAction, Drag, Gesture, Pt, WHEEL_PAN, WHEEL_ZOOM, ZOOM_DRAG};
use crate::canvas::Rect;
use crate::widgets::{Host, Input, KeyInput, Reply, Ui};
use crate::window::{CursorIcon, Key, MouseButton, NamedKey};

impl Chart {
    /// Whether a zoom or a pan is being dragged: the caller sends the pointer's moves and its
    /// release here until it ends, wherever the pointer goes.
    pub fn dragging(&self) -> bool {
        self.gesture != Gesture::Idle
    }

    /// Ends a zoom or a pan being dragged without zooming, for a caller whose release will not
    /// come here: the chart was hidden or left, or a press came first (the release went to
    /// another window). The pointer leaving the window ends it too. Whether one was dragged.
    pub fn cancel_drag(&mut self) -> bool {
        std::mem::take(&mut self.gesture) != Gesture::Idle
    }

    /// Takes one input (see the module): the chart's keys, the pointer over it, presses on its
    /// legend, its axis titles and its plot, a zoom's drag, the overview's thumb, and the
    /// wheel over its legend, its plot and its panels.
    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<ChartAction> {
        self.take_ui(ui);
        if self.message.is_some() || self.data.series.is_empty() {
            return Reply::Ignored;
        }
        match *input {
            Input::Key(ref k) => {
                if let Some(d) = self.picking_key(k) {
                    return self.pick_by_key(d);
                }
                let alt = k.mods.alt_key();
                let moved = match &k.key {
                    Key::Named(NamedKey::ArrowLeft) if alt => self.zoom_out(),
                    Key::Character(c) if alt && !k.mods.control_key() && c.eq_ignore_ascii_case("s") => self.focus_item().is_some_and(|item| self.alone(item)),
                    _ if alt => return Reply::Ignored,
                    Key::Named(NamedKey::ArrowLeft) => self.step(-1),
                    Key::Named(NamedKey::ArrowRight) => self.step(1),
                    Key::Named(NamedKey::ArrowUp) => self.step_series(-1),
                    Key::Named(NamedKey::ArrowDown) => self.step_series(1),
                    Key::Named(NamedKey::Home) => self.home(),
                    Key::Named(NamedKey::End) => self.end(),
                    _ => return Reply::Ignored,
                };
                Reply::changed(moved)
            }
            Input::PointerMove { x, y } => {
                self.pointer_at = Some((x, y));
                if let Gesture::Pan { grab } = self.gesture {
                    return Reply::changed(self.pan_overview(x, y, grab));
                }
                let to = self.along(x, y);
                let inside = self.over_zoom_area(x, y);
                if let Gesture::Zoom(d) = &mut self.gesture {
                    let moved = d.to != to || d.inside != inside;
                    (d.to, d.inside) = (to, inside);
                    self.pointer.hover = None;
                    return Reply::changed(moved);
                }
                Reply::changed(self.hover(x, y))
            }
            // The pointer left the window: a drag's release will not come.
            Input::PointerLeft => Reply::changed(self.cancel_drag() | self.leave()),
            Input::Press { x, y, button: MouseButton::Left, clicks, mods } => {
                self.gesture = Gesture::Idle;
                if let Some(item) = self.legend_item_at(x, y) {
                    return self.press_legend(item, clicks, mods);
                }
                self.pointer.legend_click = None;
                self.pointer.anchor = None;
                if matches!(self.body(), Some(Body::Axes(_)))
                    && let Some(reply) = self.press_axes(x, y, clicks)
                {
                    return reply;
                }
                self.hover(x, y);
                let on_point = self.pointer.hover.filter(|&p| self.near_point(p, x, y));
                if mods.control_key()
                    && self.menus
                    && let Some(p) = on_point.filter(|_| self.data.kind.bars() || !self.data.kind.has_axes())
                {
                    self.gesture = Gesture::Idle;
                    self.set_cursor(Some(p));
                    return Reply::Action(ChartAction::Filter { item: Some(self.item_of(p)), point: self.point_ref(p) });
                }
                if clicks >= 2 {
                    return match on_point.and_then(|p| self.point_ref(p)) {
                        Some(point) => Reply::Action(ChartAction::Activate(point)),
                        None => Reply::changed(self.zoom_reset()),
                    };
                }
                match self.pointer.hover {
                    Some(p) => {
                        self.set_cursor(Some(p));
                        Reply::Redraw
                    }
                    None => Reply::Handled,
                }
            }
            Input::Release { x, y, button: MouseButton::Left } => {
                let d = match std::mem::take(&mut self.gesture) {
                    Gesture::Idle => return Reply::Ignored,
                    Gesture::Pan { .. } => return Reply::Redraw,
                    Gesture::Zoom(d) => d,
                };
                if (d.to - d.from).abs() < (ZOOM_DRAG * self.scale) as f64 {
                    return Reply::changed(d.to != d.from);
                }
                // Let go off the plot, the drag only measured.
                if self.over_zoom_area(x, y) {
                    let (lo, hi) = (self.layout.axes().cat.value(d.from), self.layout.axes().cat.value(d.to));
                    if self.picks {
                        return match self.picked_range(lo, hi) {
                            Some((from, to)) => Reply::Action(ChartAction::Picked { from, to }),
                            None => Reply::Redraw,
                        };
                    }
                    self.zoom_to(lo, hi);
                }
                Reply::Redraw
            }
            Input::Press { x, y, button: MouseButton::Right, .. } => {
                if self.rect.contains(x, y) {
                    Reply::Action(ChartAction::Menu { at: (x as i32, y as i32), item: self.legend_item_at(x, y) })
                } else {
                    Reply::Ignored
                }
            }
            Input::WheelLines { x: dx, y: dy, mods } => {
                let Some((px, py)) = self.pointer_at else { return Reply::Ignored };
                if self.over_legend(px, py) {
                    self.pointer.legend_wheel_rem = 0.0;
                    return Reply::changed(self.scroll_legend(-(dy * 3.0).round() as i64));
                }
                if !self.over_zoom_area(px, py) {
                    return Reply::Ignored;
                }
                if mods.control_key() && dy != 0.0 {
                    let factor = WHEEL_ZOOM.powf(f64::from(dy));
                    return Reply::changed(self.zoom_around(self.along(px, py), factor));
                }
                if mods.shift_key() || (dx != 0.0 && dy == 0.0) {
                    let d = if dy != 0.0 { -dy } else { -dx };
                    return Reply::changed(self.pan_by(f64::from(d.signum()) * WHEEL_PAN));
                }
                if self.panels_on() {
                    return Reply::changed(self.scroll_panels(-(dy.signum() as i64)));
                }
                Reply::Ignored
            }
            Input::WheelPixels { x: dx, y: dy } => {
                let Some((px, py)) = self.pointer_at else { return Reply::Ignored };
                if self.over_legend(px, py) {
                    let row_h = self.layout.legend_row.max(1) as f64;
                    self.pointer.legend_wheel_rem -= dy;
                    let rows = (self.pointer.legend_wheel_rem / row_h).trunc() as i64;
                    if rows != 0 {
                        self.pointer.legend_wheel_rem -= rows as f64 * row_h;
                        return Reply::changed(self.scroll_legend(rows));
                    }
                    return Reply::Handled;
                }
                if !self.over_zoom_area(px, py) {
                    return Reply::Ignored;
                }
                // A sideways swipe pans a zoom by as many pixels.
                if dx.abs() > dy.abs() && self.zoom().is_some() {
                    let (_, len) = self.layout.axes().span(self.layout.plot);
                    return Reply::changed(self.pan_by(-dx / f64::from(len.max(1))));
                }
                Reply::Ignored
            }
            _ => Reply::Ignored,
        }
    }

    /// Which way a key picks on a chart that picks ([`Chart::set_picks`]): 0 for Space, the
    /// point under the crosshair, -1 and 1 for Shift with Left and Right. None for the other
    /// keys, which do what they do on every chart.
    fn picking_key(&self, k: &KeyInput) -> Option<isize> {
        if !self.picks || !self.data.kind.has_axes() || k.mods.alt_key() || k.mods.control_key() {
            return None;
        }
        match k.key {
            Key::Named(NamedKey::Space) => Some(0),
            Key::Named(NamedKey::ArrowLeft) if k.mods.shift_key() => Some(-1),
            Key::Named(NamedKey::ArrowRight) if k.mods.shift_key() => Some(1),
            _ => None,
        }
    }

    /// The places whose press the caller has a menu for, in the chart's pixels: the legend's
    /// figure, x's title and the values' title. Of no size where the caller has none
    /// ([`Chart::set_menus`]).
    fn menu_places(&self) -> [Rect; 3] {
        let ax = self.layout.axes();
        if self.menus { [self.layout.figure_at, ax.x_title_at, ax.y_title_at] } else { [Rect::default(); 3] }
    }

    /// A press on what only axes have: the legend's figure (its menu offers figures over a range
    /// of x), an axis title, the overview (its thumb pans). Over the plot, or beside it along
    /// x, a zoom's drag starts, and the press goes on to the point under it (None).
    fn press_axes(&mut self, x: f64, y: f64, clicks: u8) -> Option<Reply<ChartAction>> {
        let at = (x as i32, y as i32);
        let [figure, x_title, y_title] = self.menu_places();
        if self.over(figure, x, y) {
            return Some(Reply::Action(ChartAction::FigureMenu { at }));
        }
        if self.over(x_title, x, y) {
            return Some(Reply::Action(ChartAction::AxisTitle { at, x: true }));
        }
        if self.over(y_title, x, y) {
            return Some(Reply::Action(ChartAction::AxisTitle { at, x: false }));
        }
        if self.over(self.layout.axes().overview, x, y) {
            let grab = self.grab_overview(x);
            self.gesture = Gesture::Pan { grab };
            return Some(Reply::changed(self.pan_overview(x, y, grab)));
        }
        if clicks == 1 && self.over_zoom_area(x, y) {
            let at = self.along(x, y);
            self.gesture = Gesture::Zoom(Drag { from: at, to: at, inside: true });
        }
        None
    }

    /// Whether (x, y), in window pixels, is within `r`, a rect of the layout.
    pub(super) fn over(&self, r: Rect, x: f64, y: f64) -> bool {
        !r.is_empty() && r.contains(x - self.rect.x as f64, y - self.rect.y as f64)
    }

    /// Whether (x, y), in window pixels, is on point `p` itself, not only nearest it: within a
    /// dot's reach of it, on its bar, on its slice.
    pub(super) fn near_point(&self, p: Pt, x: f64, y: f64) -> bool {
        let (lx, ly) = (x - self.rect.x as f64, y - self.rect.y as f64);
        match self.body() {
            // A slice is picked only under the pointer.
            Some(Body::Pie(_)) => true,
            _ if self.data.kind.bars() => self.bar_span(p).is_some_and(|span| {
                let r = self.bar_rect(span).inset(-self.px(2.0), -self.px(2.0));
                r.contains(lx, ly)
            }),
            _ => self.point_px(p).is_some_and(|(px, py)| (px - lx).hypot(py - ly) <= f64::from(12.0 * self.scale)),
        }
    }

    /// `v` logical pixels in physical ones, as the last draw's scale has it.
    pub(super) fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// The pointer's shape at (x, y): a hand over what a click acts on (the legend's rows, the
    /// figure and the axis titles where the caller has menus for them, the overview); while a zoom is dragged, the one that resizes
    /// along x.
    pub fn cursor_icon(&self, x: f64, y: f64) -> CursorIcon {
        match self.gesture {
            Gesture::Zoom(_) if self.layout.axes().horizontal => return CursorIcon::RowResize,
            Gesture::Zoom(_) => return CursorIcon::ColResize,
            Gesture::Pan { .. } => return CursorIcon::Grabbing,
            Gesture::Idle => {}
        }
        match self.body() {
            Some(Body::Axes(ax)) => {
                if self.over(ax.overview, x, y) {
                    return CursorIcon::Grab;
                }
                let clickable = self.legend_item_at(x, y).is_some() || self.menu_places().iter().any(|&r| self.over(r, x, y));
                if clickable { CursorIcon::Pointer } else { CursorIcon::Default }
            }
            Some(Body::Pie(_)) => {
                if self.legend_item_at(x, y).is_some() {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                }
            }
            None => CursorIcon::Default,
        }
    }

    /// Whether a press at (x, y), in window pixels, starts a zoom's drag: over the plot, or
    /// beside it where x's labels are (under it, or left of it for bars across). A pie has no
    /// x to zoom.
    pub(super) fn over_zoom_area(&self, x: f64, y: f64) -> bool {
        let Some(Body::Axes(ax)) = self.body() else { return false };
        let (l, (lx, ly)) = (&self.layout, (x - self.rect.x as f64, y - self.rect.y as f64));
        if l.plot.is_empty() {
            return false;
        }
        let p = l.plot;
        if ax.horizontal {
            ly >= p.y as f64 && ly < p.bottom() as f64 && lx >= 0.0 && lx < p.right() as f64
        } else {
            let bottom = if ax.overview.is_empty() { l.size.1 } else { ax.overview.y };
            lx >= p.x as f64 && lx < p.right() as f64 && ly >= p.y as f64 && ly < bottom as f64
        }
    }

    /// Where (x, y), in window pixels, is along x in the chart, within the plot.
    pub(super) fn along(&self, x: f64, y: f64) -> f64 {
        let ax = self.layout.axes();
        let (from, len) = ax.span(self.layout.plot);
        let (along, _) = ax.xy(x - self.rect.x as f64, y - self.rect.y as f64);
        along.clamp(from as f64, (from + len) as f64)
    }

    /// The overview's map from the whole range to its pixels along x.
    pub(super) fn overview_map(&self) -> layout::Map {
        let o = self.layout.axes().overview;
        layout::Map { d0: self.shown.full_x.0, d1: self.shown.full_x.1, p0: o.x as f64, p1: o.right() as f64, log: self.x_log() }
    }

    /// Where along the overview's thumb a press at x (window pixels) took it, in pixels from
    /// its start: where it was pressed, or its middle for a press beside it, which moves the
    /// thumb there.
    pub(super) fn grab_overview(&self, x: f64) -> f64 {
        let (m, lx) = (self.overview_map(), x - self.rect.x as f64);
        let (lo, hi) = self.shown.x_range;
        let (a, b) = (m.px(lo), m.px(hi));
        if lx >= a && lx <= b { lx - a } else { (b - a) / 2.0 }
    }

    /// Pans so that the overview's thumb, taken `grab` pixels from its start, is under x.
    pub(super) fn pan_overview(&mut self, x: f64, _y: f64, grab: f64) -> bool {
        let m = self.overview_map();
        let (lo, hi) = self.shown.x_range;
        let lo2 = m.value(x - self.rect.x as f64 - grab);
        if self.x_log() {
            let w = hi.log10() - lo.log10();
            return self.zoom_in_place(lo2, 10f64.powf(lo2.log10() + w));
        }
        self.zoom_in_place(lo2, lo2 + (hi - lo))
    }

    /// Scrolls the panels by `n`, when they do not all fit. Whether they moved.
    pub(super) fn scroll_panels(&mut self, n: i64) -> bool {
        let shown = self.visible_series().count();
        let fit = self.layout.axes().panels.len().max(1);
        let to = (self.view.panel_scroll as i64 + n).clamp(0, shown.saturating_sub(fit) as i64) as usize;
        let moved = to != self.view.panel_scroll;
        if moved {
            self.view.panel_scroll = to;
            self.view.look += 1;
        }
        moved
    }

    /// Scrolls the panels so that series `s`'s shows.
    pub(super) fn show_panel_of(&mut self, s: usize) {
        let Some(rank) = self.visible_series().position(|v| v == s) else { return };
        let fit = self.layout.axes().panels.len().max(1);
        let to = if rank < self.view.panel_scroll {
            rank
        } else if rank >= self.view.panel_scroll + fit {
            rank + 1 - fit
        } else {
            return;
        };
        self.view.panel_scroll = to;
        self.view.look += 1;
    }
}
