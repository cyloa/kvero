//! Where the text shows: the layout of the lines in the field's box, the scrolled view they lie
//! on (a [`crate::widgets::scroll::ScrollView`]), places under the pointer and on screen, the
//! vertical caret motion that needs them, and drawing.

use super::shown::{MASK, run_of, shown};
use super::{Deco, Ground, Mode, Pos, TextField};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{CONTROL_RADIUS, LINE_GAP, TEXT_INSET};
use crate::text::Text;
use crate::theme::Theme;
use crate::widgets::scroll::Bar;
use crate::widgets::scrollbar::{GUTTER, Scrollbar};
use crate::widgets::{Ui, visible_rows};
use crate::window::CursorIcon;
use std::time::Instant;

/// Logical width of the fade at a cut edge of a multi-line field.
const FADE: f32 = 22.0;
/// Logical sizes: how far inside a single-line field's box its text is drawn to (the text
/// scrolls on under the rest of its padding), and how far under the top of a multi-line field's
/// box its first line is.
const CLIP_INSET: f32 = 4.0;
const LINES_TOP: f32 = 6.0;
/// The caret's width, and the line under a preedit or an error: its width, and how far under
/// the baseline it lies.
const CARET_W: f32 = 2.0;
const UNDERLINE_W: f32 = 1.0;
const UNDERLINE_DROP: f32 = 2.0;

impl TextField {
    /// The x of a caret at `p` within its line, unscrolled.
    pub(crate) fn x_of(&mut self, text: &mut Text, p: Pos) -> f32 {
        let sh = shown(&self.ed, self.preedit.as_ref(), self.cursor, self.password, p.line);
        let d = sh.shown_at(p.index);
        let run = run_of(&mut self.runs, text, self.face, &sh.text);
        run.x_of(d, sh.text.len())
    }

    /// The byte of line `line` nearest to x (unscrolled).
    fn index_at(&mut self, text: &mut Text, line: usize, x: f32) -> usize {
        let sh = shown(&self.ed, self.preedit.as_ref(), self.cursor, self.password, line);
        let run = run_of(&mut self.runs, text, self.face, &sh.text);
        let d = run.index_at(x, sh.text.len());
        sh.line_at(d)
    }

    /// The caret's x within its line, inside the preedit when one shows.
    fn caret_x(&mut self, text: &mut Text) -> f32 {
        let Some(p) = &self.preedit else { return self.x_of(text, self.cursor) };
        let sh = shown(&self.ed, Some(p), self.cursor, self.password, self.cursor.line);
        let within = p.cursor.map_or(p.text.len(), |c| c.1.min(p.text.len()));
        let d = sh.shown_at(self.cursor.index) + if sh.mask { p.text[..within].chars().count() * MASK.len_utf8() } else { within };
        let run = run_of(&mut self.runs, text, self.face, &sh.text);
        run.x_of(d, sh.text.len())
    }

    /// The text place under window point (x, y).
    pub(super) fn hit(&mut self, text: &mut Text, x: f64, y: f64) -> Pos {
        let (sx, sy) = self.scroll.offset();
        let area = self.area();
        let lh = self.line_h.max(1) as i64;
        let row = ((y as i64 - area.y as i64 + sy).max(0) / lh) as usize;
        let line = row.min(self.line_count() - 1);
        let cx = (x - area.x as f64) as f32 + sx as f32;
        Pos::new(line, self.index_at(text, line, cx))
    }

    /// Up or down by `lines`, keeping to the x the run of moves started at.
    pub(super) fn vertical(&mut self, text: &mut Text, lines: i64, extend: bool) {
        let x = match self.goal_x {
            Some(x) => x,
            None => self.x_of(text, self.cursor),
        };
        let last = self.line_count() as i64 - 1;
        let target = self.cursor.line as i64 + lines;
        let to = if target < 0 {
            Pos::new(0, 0)
        } else if target > last {
            self.end()
        } else {
            let line = target as usize;
            Pos::new(line, self.index_at(text, line, x))
        };
        self.go(to, extend);
        self.goal_x = Some(x);
    }

    /// The caret in window pixels, from the last layout.
    pub fn caret_rect(&mut self, text: &mut Text) -> Rect {
        let x = self.caret_x(text);
        self.caret_rect_at(x)
    }

    fn caret_rect_at(&self, x: f32) -> Rect {
        let w = self.px(CARET_W).max(1);
        Rect::new(self.screen_x(x), self.line_top(self.cursor.line), w, self.line_h)
    }

    /// The caret's rect without shaping (for focus, before any text is at hand): the start of
    /// its line when its x is not known.
    pub(super) fn caret_rect_cached(&self) -> Rect {
        self.caret_rect_at(0.0)
    }

    /// Where line `line` starts, in window pixels (scrolled).
    pub(crate) fn line_top(&self, line: usize) -> i32 {
        (self.area().y as i64 + line as i64 * self.line_h as i64 - self.scroll.offset().1) as i32
    }

    /// Window x of x `x` within a line (scrolled).
    pub(crate) fn screen_x(&self, x: f32) -> i32 {
        (self.area().x as i64 + x.round() as i64 - self.scroll.offset().0) as i32
    }

    pub fn line_height(&self) -> i32 {
        self.line_h
    }

    /// The text's area, as of the last draw.
    pub fn area(&self) -> Rect {
        self.scroll.view()
    }

    /// The scroll offsets shown, in pixels.
    pub fn scroll(&self) -> (i64, i64) {
        self.scroll.offset()
    }

    /// Where the pointer was last seen.
    pub fn pointer_pos(&self) -> (f64, f64) {
        self.scroll.pointer()
    }

    /// The vertical scrollbar as laid out.
    pub fn scrollbar(&self) -> Option<Scrollbar> {
        self.scroll.vbar()
    }

    /// Whether the scrollbar is hovered or its thumb dragged.
    pub fn scrollbar_active(&self) -> bool {
        self.scroll.active(Bar::Vertical)
    }

    /// Draws the scrollbar over the right edge of the text.
    pub(crate) fn draw_scrollbar(&self, c: &mut Canvas, theme: &Theme) {
        self.scroll.draw_bars(c, theme);
    }

    fn gutter(&self) -> i32 {
        (GUTTER * self.scale).round() as i32
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// How wide the fade is where a line goes on past an edge of a multi-line field.
    fn fade_w(&self) -> i32 {
        self.px(FADE)
    }

    /// The content's size for the scrolled view: the widest line seen, with room for the caret
    /// past it (a gutter's in a multi-line field, whose scrollbar lies over the edge); and the
    /// lines, which only a multi-line field scrolls through.
    fn content(&self) -> (i64, i64) {
        let room = if self.mode == Mode::MultiLine { self.gutter() } else { self.px(CARET_W) };
        let h = if self.mode == Mode::MultiLine { self.line_count() as i64 * self.line_h as i64 } else { 0 };
        (self.widest.ceil() as i64 + room as i64, h)
    }

    /// Brings the view's content size up to date with the lines and the widest line seen:
    /// both change with edits and as lines are shaped.
    pub(super) fn sync_content(&mut self) {
        let content = self.content();
        self.scroll.set_content(content);
    }

    /// Lines in a page.
    pub(super) fn page_lines(&self) -> i64 {
        (self.area().h / self.line_h.max(1)).max(1) as i64
    }

    /// Scrolls so the caret shows, gliding there with `glide`. A multi-line field keeps the
    /// caret clear of the fade at its edges, and going left shows some of what is before it.
    pub(super) fn reveal(&mut self, text: &mut Text, glide: bool, now: Instant) {
        let x = self.caret_x(text) as i64;
        self.widest = self.widest.max(x as f32);
        self.sync_content();
        let margin = if self.mode == Mode::MultiLine { self.gutter().max(self.fade_w() + self.px(6.0)) as i64 } else { self.px(CARET_W) as i64 };
        let gx = self.scroll.goal().0;
        let w = self.area().w as i64;
        let to = if x < gx {
            (x - margin * 4).max(0)
        } else if x + margin > gx + w {
            x + margin - w
        } else {
            gx
        };
        self.scroll.go_x(to, glide, now);
        if self.mode == Mode::MultiLine {
            let lh = self.line_h as i64;
            let top = self.cursor.line as i64 * lh;
            self.scroll.reveal(None, Some((top, top + lh)), glide, now);
        }
    }

    /// Scrolls the caret into view at once (after edits a caller made).
    pub(crate) fn reveal_now(&mut self, ui: &mut Ui) {
        self.reveal(ui.text, false, ui.now);
    }

    /// Scrolls the view to line `line` at its top, at once.
    pub fn scroll_to_line(&mut self, line: usize) {
        self.sync_content();
        self.scroll.jump_y(line as i64 * self.line_h as i64);
    }

    /// Scrolls to pixel offsets at once.
    pub fn scroll_to(&mut self, x: i64, y: i64) {
        self.sync_content();
        self.scroll.scroll_to(x, y);
    }

    pub fn animating(&self) -> bool {
        self.scroll.animating()
    }

    /// Moves glides on to `now`; whether another frame is wanted.
    pub fn animate(&mut self, now: Instant) -> bool {
        self.sync_content();
        self.scroll.animate(now);
        self.animating()
    }

    /// The pointer shape over the field.
    pub fn cursor_icon(&self) -> CursorIcon {
        let (x, y) = self.scroll.pointer();
        if self.drag.is_some() || (self.clip.contains(x, y) && !self.scroll.over_bar()) { CursorIcon::Text } else { CursorIcon::Default }
    }

    // ----- drawing -----------------------------------------------------------------------

    /// Lays the field out in `frame` (its box), with the text in `area` and drawn within `clip`,
    /// whose right edge the scrollbar lies along.
    pub(crate) fn layout(&mut self, ui: &mut Ui, frame: Rect, clip: Rect, area: Rect, line_h: i32) {
        self.scale = ui.scale;
        self.frame = frame;
        self.clip = clip;
        let line_h_was = std::mem::replace(&mut self.line_h, line_h.max(1));
        let with = (ui.text.generation(), ui.text.space_width(self.face));
        if let Some(was) = self.laid_with.replace(with).filter(|was| was.0 != with.0) {
            self.follow_font(area, with.1 / was.1.max(1.0), line_h_was);
        }
        // A smaller text or a larger view: the offsets come back within their limits.
        let content = self.content();
        self.scroll.layout(area, clip, content, ui.scale);
        self.scroll.set_glide(ui.glide);
    }

    /// After the font or its size changed: the offsets are pixels of the old one, so they are
    /// scaled (`across` is how much wider the characters are now) and the view stays on the text
    /// it showed. A caret that was in it is in it still, also where it no longer would fit; one
    /// the user scrolled away from is left where it is.
    fn follow_font(&mut self, area: Rect, across: f32, line_h_was: i32) {
        let (x, y) = self.scroll.goal();
        self.widest *= across;
        let content = self.content();
        self.scroll.set_geometry(area, self.clip, content, self.scale);
        self.scroll.scroll_to((x as f64 * across as f64).round() as i64, y * self.line_h as i64 / line_h_was as i64);
        self.reveal_pending |= self.caret_shown;
    }

    /// Whether the view shows a caret at `x` in its line, once a glide under way has ended.
    fn shows_caret(&self, x: f32) -> bool {
        let (gx, gy) = self.scroll.goal();
        let (x, y, lh) = (x.round() as i64 - gx, self.cursor.line as i64 * self.line_h as i64 - gy, self.line_h as i64);
        let area = self.area();
        (0..=area.w as i64).contains(&x) && y + lh > 0 && y < area.h as i64
    }

    /// Draws the field into `r`: a box with the text, and the caret while it has the focus. The
    /// box is the field colour inside a `line_strong` border; with the focus, a ring outside it
    /// (a one-pixel gap, then two pixels of the accent), as a button's. A plain field draws no
    /// box.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        let rad = CONTROL_RADIUS * ui.scale;
        let back = match self.ground {
            Ground::Plain(surface) => surface,
            Ground::Boxed(surface) => {
                if self.focused {
                    crate::widgets::buttons::focus_ring(c, ui, r, rad, surface.unwrap_or(t.raised));
                }
                crate::widgets::buttons::control_box(c, ui, r, t.line_strong, t.field);
                t.field
            }
        };
        let mh = ui.line_h(self.face);
        match self.mode {
            Mode::SingleLine => {
                let pad = ui.px(TEXT_INSET);
                let area = Rect::new(r.x + pad, ui.text_y(r, self.face), (r.w - 2 * pad).max(0), mh);
                let clip = Rect::new(r.x + ui.px(CLIP_INSET), r.y + 1, (r.w - ui.px(2.0 * CLIP_INSET)).max(0), (r.h - 2).max(0));
                self.layout(ui, r, clip, area, mh);
            }
            Mode::MultiLine => {
                let area = r.inset(ui.px(TEXT_INSET), ui.px(LINES_TOP));
                self.layout(ui, r, r.inset(1, 1), area, mh + ui.px(LINE_GAP));
            }
        }
        let mut deco = Deco { bg: back, current_line: None, color: None, underline: None, line_bg: None };
        self.draw_lines(c, ui, &mut deco);
        self.draw_scrollbar(c, t);
    }

    /// Draws the visible lines within the clip: current-line tint, selection, text, preedit,
    /// underline and caret.
    pub(crate) fn draw_lines(&mut self, c: &mut Canvas, ui: &mut Ui, deco: &mut Deco) {
        let t = ui.theme;
        if std::mem::take(&mut self.reveal_pending) {
            self.reveal(ui.text, false, ui.now);
        }
        let was = c.narrow_clip(self.clip);
        self.runs.frame += 1;
        let lh = self.line_h;
        let metrics = ui.text.metrics(self.face);
        let ty = (lh - metrics.height) / 2;
        let area = self.area();
        let (sx, sy) = self.scroll.offset();
        // Lines over the whole clip, padding included.
        let above = (area.y - self.clip.y).max(0) as i64;
        let rows = visible_rows(self.line_count(), lh, sy - above, self.clip.h);
        let sel = self.selection();
        let sel_color = t.sel_on(deco.bg);
        let caret_w = ui.px(CARET_W).max(1);
        let ax = area.x;
        let empty = self.is_empty() && self.preedit.is_none();
        let x_at = |x: f32| (ax as i64 + x.round() as i64 - sx) as i32;
        let fade_w = self.fade_w();
        for line in rows {
            let y = self.line_top(line);
            // The line's own background: the error's line, else the caret's tint.
            let line_back = match (deco.line_bg, deco.current_line) {
                (Some((l, bg)), _) if l == line => Some(bg),
                (_, Some(tint)) if sel.is_none() && line == self.cursor.line => Some(tint),
                _ => None,
            };
            if let Some(back) = line_back {
                c.fill(Rect::new(self.clip.x, y, self.clip.w, lh), back);
            }
            let sh = shown(&self.ed, self.preedit.as_ref(), self.cursor, self.password, line);
            let run = run_of(&mut self.runs, ui.text, self.face, &sh.text);
            self.widest = self.widest.max(run.width());
            let len = sh.text.len();
            // The selection: to the line's end and a little past it where it goes on below.
            if let Some((a, b)) = sel.filter(|(a, b)| a.line <= line && line <= b.line) {
                let x0 = if a.line == line { run.x_of(sh.shown_at(a.index), len) } else { 0.0 };
                let x1 = if b.line == line { run.x_of(sh.shown_at(b.index), len) } else { run.width() + metrics.height as f32 / 3.0 };
                let (l, r) = (x0.min(x1), x0.max(x1));
                c.fill(Rect::new(x_at(l), y, (r - l).round() as i32, lh), sel_color);
            }
            if empty && !self.placeholder.is_empty() {
                ui.text.draw(c, (ax - sx as i32, y + ty), &self.placeholder, self.face, t.fg_faint, i32::MAX / 2);
            } else {
                let pre = sh.at.map(|a| (sh.shown_at(a), sh.pre));
                let fg = t.fg;
                let mut color_of = |d: usize| -> u32 {
                    if pre.is_some_and(|(p, n)| d >= p && d < p + n) {
                        return fg;
                    }
                    match deco.color.as_mut() {
                        Some(f) => f(line, sh.line_at(d)).unwrap_or(fg),
                        None => fg,
                    }
                };
                ui.text.draw_run_styled(c, run, self.face, (ax - sx as i32, y + ty), &mut color_of);
                // The preedit, underlined.
                if let Some((p, n)) = pre {
                    let (x0, x1) = (run.x_of(p, len), run.x_of(p + n, len));
                    let uy = y + ty + metrics.ascent + ui.px(UNDERLINE_DROP);
                    c.fill(Rect::new(x_at(x0.min(x1)), uy, (x1 - x0).abs().round() as i32, ui.px(UNDERLINE_W).max(1)), t.fg);
                }
            }
            // A line that goes on past an edge fades into the background there, so a cut line
            // does not look like a whole one. The fade is drawn over what is there, in the
            // line's own background (the caret's line is tinted).
            if self.mode == Mode::MultiLine && run.width() > 0.0 {
                let back = line_back.unwrap_or(deco.bg);
                let fw = fade_w.min(self.clip.w / 4);
                if x_at(run.width()) > self.clip.right() {
                    fade(c, Rect::new(self.clip.right() - fw, y, fw, lh), back, false);
                }
                if x_at(0.0) < self.clip.x {
                    fade(c, Rect::new(self.clip.x, y, fw, lh), back, true);
                }
            }
            if let Some((a, b, color)) = deco.underline.filter(|(a, b, _)| a.line <= line && line <= b.line) {
                let x0 = if a.line == line { run.x_of(sh.shown_at(a.index), len) } else { 0.0 };
                let x1 = if b.line == line { run.x_of(sh.shown_at(b.index), len) } else { run.width() };
                // At least a character's width, so an error at the end of a line shows.
                let x1 = x1.max(x0 + metrics.height as f32 / 2.0);
                wavy(c, ui, x_at(x0), x_at(x1), y + ty + metrics.ascent + ui.px(UNDERLINE_DROP), color);
            }
        }
        let x = self.caret_x(ui.text);
        self.caret_shown = self.shows_caret(x);
        if self.focused {
            let r = self.caret_rect_at(x);
            c.fill(Rect::new(r.x, r.y + ty, caret_w, metrics.height), t.accent);
        }
        c.set_clip(was);
        self.trim_runs();
        // A run no edited line was shaped from by now is not going to be.
        self.runs.before_edit = None;
    }
}

/// Covers `r` with `color`, from nothing at one side to fully at the other: at the left side
/// with `left`, else at the right. A column at a time, so it costs a few hundred pixels a line.
fn fade(c: &mut Canvas, r: Rect, color: u32, left: bool) {
    let n = r.w.max(1);
    for i in 0..r.w {
        // Eased, so the text thins out rather than stopping at a visible line.
        let k = (i + 1) as f32 / n as f32;
        let k = if left { 1.0 - k + 1.0 / n as f32 } else { k };
        let a = (k * k * 255.0).round() as u32;
        c.fill_a(Rect::new(r.x + i, r.y, 1, r.h), color, a.min(255));
    }
}

/// A wavy line from x0 to x1 around y: the mark under an error.
fn wavy(c: &mut Canvas, ui: &Ui, x0: i32, x1: i32, y: i32, color: u32) {
    let step = 2.0 * ui.scale;
    let amp = 1.2 * ui.scale;
    let mut x = x0 as f32;
    let mut up = true;
    while x < x1 as f32 {
        let nx = (x + step).min(x1 as f32);
        let (ya, yb) = if up { (y as f32 + amp, y as f32 - amp) } else { (y as f32 - amp, y as f32 + amp) };
        c.line((x, ya), (nx, yb), 1.0 * ui.scale, color);
        x = nx;
        up = !up;
    }
}
