//! The legend: at the right a header, a row per item (a series, or a pie's slice) with its
//! colour, name and figure, and a scrollbar when they do not all fit; or in one line over the
//! plot; or for one series its figure in the title line. Its layout, its drawing (a scroll
//! draws it again alone, over what lay under it), and the presses and the wheel over it.

use super::layout::{CHOOSING_FOOT, CHOOSING_FOOT_LINES, FOCUS_ROOM, LEGEND_FACE, LEGEND_FOOT, LEGEND_FOOT_LINES, LEGEND_NUM, Layout, SWATCH, TICK_FACE};
use super::paint::Painter;
use super::{Chart, ChartAction, Figure, Stack, XScale, axis};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{GAP, MARK_GAP};
use crate::text::Face;
use crate::widgets::scrollbar::{GUTTER, Scrollbar};
use crate::widgets::{Reply, Ui};

impl Chart {
    /// Lays out the legend at the right in `r`: its header, the note over its rows and the
    /// rows that fit.
    pub(super) fn lay_legend(&self, ui: &mut Ui, l: &mut Layout, r: Rect) {
        let items = self.items();
        l.legend = r;
        let head_h = ui.line_h(LEGEND_FACE) + ui.px(6.0);
        l.legend_head = Rect::new(r.x, r.y, r.w, head_h);
        // A pie's figure is the slices' shares, which no menu changes.
        if self.data.kind.has_axes() {
            let label = self.figure_label();
            let fw = ui.text.measure(&label, LEGEND_FACE).ceil() as i32;
            l.figure_at = Rect::new(r.right() - ui.px(GUTTER) - fw, r.y, fw, head_h);
        }
        let mut rows_top = l.legend_head.bottom() + ui.px(4.0);
        let shown = (0..items).filter(|&i| !self.is_hidden(i)).count();
        if shown < items {
            l.legend_note = Some(format!("{shown} of {items} shown"));
            rows_top += ui.line_h(TICK_FACE) + ui.px(MARK_GAP);
        }
        l.legend_row = ui.line_h(LEGEND_FACE) + ui.px(6.0);
        l.legend_top = rows_top;
        l.legend_rows = ((r.bottom() - rows_top) / l.legend_row.max(1)).max(1) as usize;
        let left = r.x + ui.px(FOCUS_ROOM);
        let room = r.right() - ui.px(GUTTER) - left;
        let fits = |ui: &mut Ui, s: &str| ui.text.measure(s, TICK_FACE).ceil() as i32 <= room;
        let (whole, parts) = if self.chooses { (CHOOSING_FOOT, &CHOOSING_FOOT_LINES[..]) } else { (LEGEND_FOOT, &LEGEND_FOOT_LINES[..]) };
        // One line where it fits; else each part on its own line, or its halves on two.
        let lines: Vec<&'static str> = if fits(ui, whole) {
            vec![whole]
        } else {
            let mut lines = Vec::new();
            for &(part, halves) in parts {
                if fits(ui, part) {
                    lines.push(part);
                } else {
                    lines.extend(halves);
                }
            }
            lines
        };
        let foot_h = lines.len() as i32 * ui.line_h(TICK_FACE);
        let foot_y = rows_top + items as i32 * l.legend_row + ui.px(MARK_GAP);
        if foot_y + foot_h <= r.bottom() && lines.len() <= parts.len() + 1 && lines.iter().all(|s| fits(ui, s)) {
            l.legend_foot = Rect::new(left, foot_y, room, foot_h);
            l.legend_foot_lines = lines;
        }
    }

    /// The legend in one line from (`x`, `y`): after the split column's name, each item's
    /// swatch, name and figure, then the figure's label.
    pub(super) fn lay_inline(&self, ui: &mut Ui, l: &mut Layout, mut x: i32, y: i32) {
        let row_h = ui.line_h(LEGEND_FACE) + ui.px(4.0);
        if !self.data.legend_title.is_empty() {
            x += ui.text.measure(&self.data.legend_title, Face::SmallBold).ceil() as i32 + ui.px(GAP);
        }
        for item in 0..self.items() {
            let w = self.inline_item_width(ui, item);
            l.inline.push((item, Rect::new(x, y, w, row_h)));
            x += w + ui.px(GAP * 2.0);
        }
        let label = self.figure_label();
        let fw = ui.text.measure(&label, LEGEND_FACE).ceil() as i32;
        l.figure_at = Rect::new(x, y, fw, row_h);
    }

    /// The width of item `item` in the legend in one line: swatch, name and figure.
    fn inline_item_width(&self, ui: &mut Ui, item: usize) -> i32 {
        let name = ui.text.measure(&self.item_label(item), LEGEND_FACE).ceil() as i32;
        let value = self.value_width(ui, item);
        ui.px(SWATCH + MARK_GAP + GAP) + name + value
    }

    /// The room a legend item's figure takes: its own, or a few digits' at least, so the
    /// values at the crosshair fit in its place.
    fn value_width(&self, ui: &mut Ui, item: usize) -> i32 {
        let own = ui.text.measure(&self.legend_value(item), LEGEND_NUM);
        own.max(ui.text.measure(self.common_value(), LEGEND_NUM)).ceil() as i32
    }

    /// The width the legend in one line takes.
    pub(super) fn inline_width(&self, ui: &mut Ui) -> i32 {
        if !(2..=4).contains(&self.items()) {
            return i32::MAX;
        }
        let mut w = (0..self.items()).map(|i| self.inline_item_width(ui, i) + ui.px(GAP * 2.0)).sum::<i32>();
        w += ui.text.measure(&self.figure_label(), LEGEND_FACE).ceil() as i32;
        if !self.data.legend_title.is_empty() {
            w += ui.text.measure(&self.data.legend_title, Face::SmallBold).ceil() as i32 + ui.px(GAP);
        }
        w
    }

    /// The width of the one series' figure in the title line ("Last 1,234"): a duration may be
    /// much shorter than one at the crosshair, so it takes the room of a common one at least.
    pub(super) fn heading_width(&self, ui: &mut Ui) -> i32 {
        let label = ui.text.measure(self.figure().label(), LEGEND_FACE).ceil() as i32;
        let mut value = ui.text.measure(&self.legend_value(0), LEGEND_NUM);
        if self.axis_ms().is_some() {
            value = value.max(ui.text.measure(self.common_value(), LEGEND_NUM));
        }
        label + ui.px(MARK_GAP) + value.ceil() as i32
    }

    /// The legend's width: a swatch, the longest name and the widest figure, and its header,
    /// within a third of the chart.
    pub(super) fn legend_width(&self, ui: &mut Ui, w: i32) -> i32 {
        let (mut names, mut figures) = (0f32, ui.text.measure(self.common_value(), LEGEND_NUM));
        // A long legend is measured by its first rows: enough to size it.
        for item in 0..self.items().min(200) {
            names = names.max(ui.text.measure(&self.item_label(item), LEGEND_FACE));
            figures = figures.max(ui.text.measure(&self.legend_value(item), LEGEND_NUM));
        }
        let head = ui.text.measure(&self.data.legend_title, Face::SmallBold) + ui.text.measure(&self.figure_label(), LEGEND_FACE);
        let room = ui.px(FOCUS_ROOM + SWATCH + MARK_GAP + GAP + GUTTER);
        let want = (names.ceil() as i32 + figures.ceil() as i32 + room).max(head.ceil() as i32 + ui.px(FOCUS_ROOM + GAP + GUTTER));
        want.clamp(ui.px(120.0).min(w / 3), (w * 35 / 100).max(1))
    }

    /// What the legend's header says of its figures: "Last ▾" ("Last" where the caller has no
    /// menu for it), or a pie's "Share".
    pub(super) fn figure_label(&self) -> String {
        if !self.data.kind.has_axes() {
            return "Share".into();
        }
        let name = self.figure_name(self.figure());
        if self.menus { format!("{name} ▾") } else { name.into() }
    }

    /// Legend item `item`'s figure as the legend says it: a value ([`Chart::value_text`]), a
    /// count of points, or a pie slice's share of those shown.
    pub(super) fn legend_value(&self, item: usize) -> String {
        let v = self.shown.figures.get(item).copied().unwrap_or(f64::NAN);
        if !self.data.kind.has_axes() {
            return self.slice_share(v);
        }
        // Stacked to 100 %, a series' total is said as its share of those shown.
        if self.figure() == Figure::Total && self.stack() == Stack::Percent {
            let total: f64 = self.visible_series().filter_map(|s| self.shown.figures.get(s)).filter(|v| v.is_finite() && **v > 0.0).sum();
            return if total > 0.0 && v.is_finite() && v > 0.0 { axis::percent(v / total) } else { "–".into() };
        }
        match self.figure() {
            // An average is worked out, not a value of the data.
            Figure::Avg => self.rounded_text(v),
            // How many points is a number, whatever the values measure.
            Figure::Count => axis::grouped(v),
            _ => self.value_text(v),
        }
    }

    /// The legend drawn again at its scroll, alone: what lay under it put back, and the legend
    /// over it, which is what drawing the whole picture would give.
    pub(super) fn paint_legend_again(&mut self, ui: &mut Ui) {
        let ((w, h), r) = (self.layout.size, self.legend_area());
        let mut image = std::mem::take(self.image.value_mut());
        let mut c = Canvas::new(&mut image, w, h);
        if !r.is_empty() {
            c.blit(r.x, r.y, r.w, r.h, &self.under_legend);
        }
        self.paint_legend(&mut c, ui);
        *self.image.value_mut() = image;
        self.legend_for = Some(self.pointer.legend_scroll);
    }

    /// The legend's place within the picture.
    pub(super) fn legend_area(&self) -> Rect {
        let (w, h) = self.layout.size;
        self.layout.legend.intersect(&Rect::new(0, 0, w, h))
    }

    /// The legend: at the right a header with the split column's name and the figure, then a
    /// row per item with its colour, its name and its figure; hidden items with their colour
    /// as a ring and their text faint; over the rows how many show when not all do; at the
    /// right a scrollbar when they do not all fit. Or the legend in one line over the plot.
    /// Nothing of the legend at the right is drawn outside its place, which a scroll draws
    /// again alone ([`Chart::paint_legend_again`]).
    pub(super) fn paint_legend(&self, c: &mut dyn Painter, ui: &mut Ui) {
        let (l, t) = (&self.layout, ui.theme);
        if !l.inline.is_empty() {
            let (_, first) = l.inline[0];
            if !self.data.legend_title.is_empty() {
                let x = ui.px(crate::metrics::PANE_PAD);
                c.text(ui.text, (x, ui.text_y(first, Face::SmallBold)), &self.data.legend_title, Face::SmallBold, t.fg_muted, first.x - x);
            }
            for &(item, r) in &l.inline {
                self.paint_legend_item(c, ui, item, r, (0, 0), false, None);
            }
            let f = l.figure_at;
            c.text(ui.text, (f.x, ui.text_y(f, LEGEND_FACE)), &self.figure_label(), LEGEND_FACE, t.fg_faint, f.w + 1);
            return;
        }
        let r = l.legend;
        if r.is_empty() {
            return;
        }
        let was = c.narrow_clip(r);
        self.paint_legend_head(c, ui, (0, 0), None);
        let left = r.x + ui.px(FOCUS_ROOM);
        if let Some(note) = &l.legend_note {
            c.text(ui.text, (left, l.legend_head.bottom() + ui.px(2.0)), note, TICK_FACE, t.fg_faint, r.right() - left);
        }
        let items = self.items();
        for row in 0..l.legend_rows {
            let item = self.pointer.legend_scroll + row;
            if item >= items {
                break;
            }
            let line = Rect::new(r.x, l.legend_top + row as i32 * l.legend_row, r.w, l.legend_row);
            self.paint_legend_item(c, ui, item, line, (0, 0), false, None);
        }
        let foot = l.legend_foot;
        for (k, line) in l.legend_foot_lines.iter().enumerate() {
            c.text(ui.text, (foot.x, foot.y + k as i32 * ui.line_h(TICK_FACE)), line, TICK_FACE, t.fg_faint, foot.w);
        }
        if items > l.legend_rows {
            let rh = l.legend_row as i64;
            let track = Rect::new(r.right() - ui.px(GUTTER), l.legend_top, ui.px(GUTTER), l.legend_rows as i32 * l.legend_row);
            let max = self.max_legend_scroll() as i64 * rh;
            if let Some(bar) = Scrollbar::new(true, track, track.h, items as i64 * rh, self.pointer.legend_scroll as i64 * rh, max, ui.scale) {
                c.scrollbar(&bar, t, ui.scale);
            }
        }
        c.set_clip(was);
    }

    /// The legend's header at `o`: the split column's name at the left, the figure's label at
    /// the right ("Last ▾"), or with the crosshair at x, x there (its time alone when the day
    /// does not fit); a line under it.
    pub(super) fn paint_legend_head(&self, c: &mut dyn Painter, ui: &mut Ui, o: (i32, i32), at: Option<f64>) {
        let (l, t) = (&self.layout, ui.theme);
        let h = l.legend_head;
        let h = Rect::new(h.x + o.0, h.y + o.1, h.w, h.h);
        let left = h.x + ui.px(FOCUS_ROOM);
        let right = h.right() - ui.px(GUTTER);
        let title_w = if self.data.legend_title.is_empty() { 0 } else { ui.text.measure(&self.data.legend_title, Face::SmallBold).ceil() as i32 + ui.px(GAP) };
        let (label, face, color) = match at {
            Some(x) => {
                let mut label = self.x_short(x);
                if let XScale::Time { base } = self.data.x
                    && ui.text.measure(&label, LEGEND_NUM).ceil() as i32 > right - left - title_w
                {
                    label = axis::clock(self.shown(base.saturating_add(x.round() as i64)));
                }
                (label, LEGEND_NUM, t.fg)
            }
            None => (self.figure_label(), LEGEND_FACE, t.fg_muted),
        };
        if at.is_some() {
            c.fill(Rect::new(h.x, h.y, h.w, h.h - ui.px(1.0).max(1)), t.bg);
        }
        let lw = (ui.text.measure(&label, face).ceil() as i32).min(right - left);
        if !self.data.legend_title.is_empty() {
            c.text(ui.text, (left, ui.text_y(h, Face::SmallBold)), &self.data.legend_title, Face::SmallBold, t.fg_muted, right - lw - ui.px(GAP) - left);
        }
        c.text(ui.text, (right - lw, ui.text_y(h, face)), &label, face, color, lw + 1);
        c.fill(Rect::new(left, h.bottom() - ui.px(1.0).max(1), right - left, ui.px(1.0).max(1)), t.line);
    }

    /// Legend item `item` in `r` at `o`: its swatch (a ring when hidden), its name and its
    /// figure (or `value` in its place); `strong`, on the hover colour with its name in bold.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_legend_item(&self, c: &mut dyn Painter, ui: &mut Ui, item: usize, r: Rect, o: (i32, i32), strong: bool, value: Option<&str>) {
        let t = ui.theme;
        let r = Rect::new(r.x + o.0, r.y + o.1, r.w, r.h);
        let inline = !self.layout.inline.is_empty();
        if strong {
            c.round_rect(if inline { r.inset(-ui.px(3.0), 0) } else { r }, 4.0 * ui.scale, t.hover);
        }
        let hidden = self.is_hidden(item);
        let side = ui.px(SWATCH);
        let left = if inline { r.x } else { r.x + ui.px(FOCUS_ROOM) };
        let sw = Rect::new(left, r.y + (r.h - side) / 2, side, side);
        let corner = 2.0 * ui.scale;
        c.round_rect(sw, corner, self.item_color(t, item));
        if hidden {
            let ring = ui.px(1.5).max(1);
            c.round_rect(sw.inset(ring, ring), (corner - ring as f32).max(0.0), if strong { t.hover } else { t.bg });
        }
        let right = if inline { r.right() } else { r.right() - ui.px(GUTTER) };
        let figure = value.map_or_else(|| self.legend_value(item), str::to_string);
        let fw = ui.text.measure(&figure, LEGEND_NUM).ceil() as i32;
        let lx = sw.right() + ui.px(MARK_GAP);
        let room = right - fw - ui.px(GAP) - lx;
        let face = if strong { Face::SmallBold } else { LEGEND_FACE };
        let color = if hidden {
            t.fg_faint
        } else if strong {
            t.fg
        } else {
            t.fg_muted
        };
        let name_end = lx + c.text(ui.text, (lx, ui.text_y(r, face)), &self.item_label(item), face, color, room);
        // In one line, the figure follows the name; in the column, the figures line up at the
        // right.
        let fx = if inline { name_end + ui.px(MARK_GAP) } else { right - fw };
        c.text(ui.text, (fx, ui.text_y(r, LEGEND_NUM)), &figure, LEGEND_NUM, if hidden { t.fg_faint } else { t.fg }, fw + 1);
    }

    /// A press on legend item `item`: with Ctrl the caller's filter, or where a plain click
    /// chooses, shown or hidden; with Alt, or the second of a double click, the item alone (what
    /// the first click changed undone first); else shown or hidden, or the caller's choice.
    pub(super) fn press_legend(&mut self, item: usize, clicks: u8, mods: crate::window::ModifiersState) -> Reply<ChartAction> {
        if mods.control_key() && (self.chooses || self.menus) {
            self.pointer.legend_click = None;
            if self.chooses {
                return Reply::changed(self.toggle(item));
            }
            return Reply::Action(ChartAction::Filter { item: Some(item), point: None });
        }
        if mods.alt_key() {
            self.pointer.legend_click = None;
            return Reply::changed(self.alone(item));
        }
        if clicks >= 2 {
            if let Some((was, hidden, alone)) = self.pointer.legend_click.take()
                && was == item
            {
                self.view.hidden = hidden;
                self.view.alone = alone;
                self.view.generation += 1;
            }
            return Reply::changed(self.alone(item) | true);
        }
        if self.chooses {
            // It hides nothing, so a second click has nothing to undo.
            self.pointer.legend_click = None;
            return Reply::Action(ChartAction::Chosen { item });
        }
        self.pointer.legend_click = Some((item, self.view.hidden.clone(), self.view.alone.clone()));
        Reply::changed(self.toggle(item))
    }

    /// The legend item at (x, y), in window pixels: a row of the legend at the right, or an
    /// item of the legend in one line over the plot.
    pub fn legend_item_at(&self, x: f64, y: f64) -> Option<usize> {
        let l = &self.layout;
        let (lx, ly) = (x - self.rect.x as f64, y - self.rect.y as f64);
        if let Some(&(item, _)) = l.inline.iter().find(|(_, r)| r.contains(lx, ly)) {
            return Some(item);
        }
        if l.legend.is_empty() || !l.legend.contains(lx, ly) || ly < l.legend_top as f64 {
            return None;
        }
        let row = ((ly - l.legend_top as f64) / l.legend_row.max(1) as f64) as usize;
        let item = self.pointer.legend_scroll + row;
        (row < l.legend_rows && item < self.items()).then_some(item)
    }

    /// Where the legend's row of item `item` is, in window pixels, as last drawn; None when it
    /// is scrolled out of the legend or there is none.
    pub fn legend_row(&self, item: usize) -> Option<Rect> {
        let l = &self.layout;
        if let Some(&(_, r)) = l.inline.iter().find(|(i, _)| *i == item) {
            return Some(Rect::new(self.rect.x + r.x, self.rect.y + r.y, r.w, r.h));
        }
        let row = item.checked_sub(self.pointer.legend_scroll).filter(|&r| r < l.legend_rows && item < self.items() && !l.legend.is_empty())?;
        Some(Rect::new(self.rect.x + l.legend.x, self.rect.y + l.legend_top + row as i32 * l.legend_row, l.legend.w, l.legend_row))
    }

    pub(super) fn over_legend(&self, x: f64, y: f64) -> bool {
        self.over(self.layout.legend, x, y)
    }

    pub(super) fn max_legend_scroll(&self) -> usize {
        if self.layout.legend.is_empty() || self.layout.legend_rows == 0 {
            return 0;
        }
        self.items().saturating_sub(self.layout.legend_rows)
    }

    /// Scrolls the legend by `rows`. Whether it moved.
    pub fn scroll_legend(&mut self, rows: i64) -> bool {
        let to = (self.pointer.legend_scroll as i64 + rows).clamp(0, self.max_legend_scroll() as i64) as usize;
        let moved = to != self.pointer.legend_scroll;
        self.pointer.legend_scroll = to;
        moved
    }
}
