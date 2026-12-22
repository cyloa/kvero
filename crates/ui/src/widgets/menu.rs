//! A popup menu: items with an optional shortcut hint
//! at the right, check marks for choices, greyed-out items the pointer and keys skip (with a
//! dim line under one saying why, where the caller gives it), separators, and titles over
//! groups of items, and a line saying what the menu is about. It opens at a point and flips left or up to stay inside the area it is drawn in.
//!
//! Each item stands for a value of the menu's `T`, which choosing it hands back
//! ([`MenuAction::Chosen`]): a caller never counts its way to an item, so adding a separator or
//! moving an item cannot make another one do something else.
//!
//! Up and Down move the highlight (wrapping, skipping what cannot be chosen); Enter or Space
//! choose; Esc closes; a click outside closes. A menu taller than its area scrolls: the wheel
//! and its bar move it, and the highlight moved by a key is kept in sight.

use super::list::next_selectable;
use super::scroll::ScrollView;
use super::scrollbar::GUTTER;
use super::{Host, Input, Reply, Ui, panel};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{CHECKBOX_SIZE, ITEM_INSET, MENU_MIN_WIDTH, MENU_RADIUS, MENU_ROW, POPUP_PAD, ROW_RADIUS};
use crate::text::{Face, wrap};
use crate::window::{Key, MouseButton, NamedKey};

/// A line of a menu: an item and what it stands for, a separator between groups of items, a
/// group's title, or what the menu is about. All but an item have none of its parts and can
/// never be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry<T> {
    Item(MenuItem, T),
    Separator,
    /// A small dim heading over the items after it ("Fit this result").
    Title(String),
    /// What the title over it is about, a name mostly: dim, in its own letters (a title's are
    /// capitals), and wrapped, so that a long name does not make the menu wide.
    About(String),
}

impl<T> Entry<T> {
    /// Whether the highlight may rest on it, and a click or Enter choose it.
    fn usable(&self) -> bool {
        matches!(self, Entry::Item(it, _) if it.enabled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    /// The key that does the same, shown dim at the right ("Ctrl+C").
    pub hint: String,
    pub enabled: bool,
    /// A choice that is on (check mark) or off; `None` for an action.
    pub checked: Option<bool>,
    /// It destroys something (Delete, Drop): in the error colour.
    pub danger: bool,
    /// A dim line under the label, wrapped within the menu: why a greyed-out item cannot be
    /// chosen, so it reads without the pointer resting on it. Empty for none.
    pub why: String,
}

impl MenuItem {
    pub fn new(label: &str, hint: &str) -> MenuItem {
        MenuItem { label: label.into(), hint: hint.into(), enabled: true, checked: None, danger: false, why: String::new() }
    }

    /// One that destroys something: drawn in the error colour, after a separator.
    pub fn danger(self) -> MenuItem {
        MenuItem { danger: true, ..self }
    }

    pub fn disabled(self) -> MenuItem {
        MenuItem { enabled: false, ..self }
    }

    pub fn checked(self, on: bool) -> MenuItem {
        MenuItem { checked: Some(on), ..self }
    }

    /// With `why` in a dim line under the label (see [`MenuItem::why`]).
    pub fn why(self, why: &str) -> MenuItem {
        MenuItem { why: why.into(), ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction<T> {
    /// The item standing for this value was chosen.
    Chosen(T),
    /// Esc or a click outside.
    Closed,
}

/// Logical sizes: a separator (a line with 4 above and below), a check mark's room, the least
/// room between the menu and the area's edges, the room between an item's label and its key,
/// and the room the menu's width keeps for a key and for its sides.
const SEP_H: f32 = 9.0;
const CHECK_W: f32 = 22.0;
const MARGIN: f32 = 4.0;
const HINT_GAP: f32 = 16.0;
const HINT_ROOM: f32 = 28.0;
const SIDES: f32 = 24.0;

/// Logical sizes of a title line's room above and below its text, and the widest a `why` line
/// makes the menu before it wraps.
const TITLE_PAD_TOP: f32 = 6.0;
const TITLE_PAD_BOTTOM: f32 = 2.0;
/// The room under what a menu is about, before its items.
const ABOUT_PAD_BOTTOM: f32 = 4.0;
const WHY_MAX_W: f32 = 320.0;

#[derive(Clone, Debug)]
pub struct Menu<T> {
    entries: Vec<Entry<T>>,
    /// Where it opens (its top-left), and where it flips to (its bottom-right) when it does not
    /// fit: a context menu flips around the pointer, a dropdown above its field.
    at: (i32, i32),
    flip: (i32, i32),
    hover: Option<usize>,
    /// The least width, physical pixels: a dropdown is as wide as its field.
    min_w: i32,
    rect: Rect,
    rects: Vec<Rect>,
    /// Per line as last laid out, the byte ranges of its `why`'s wrapped lines, or of what the
    /// menu is about.
    whys: Vec<Vec<std::ops::Range<usize>>>,
    /// The lines' view within the panel, for a menu taller than its area. It jumps, as a menu
    /// is drawn by whoever opened it, which runs no glide for it.
    scroll: ScrollView,
    /// A key moved the highlight, or the menu opened with one: the next layout scrolls it into
    /// sight.
    reveal: bool,
    /// The wheel or the bar scrolled the lines: the next layout highlights the line now under
    /// the pointer.
    rehover: bool,
    /// An item's height as last laid out: a line of the wheel.
    item_h: i32,
}

impl<T: Clone> Menu<T> {
    /// A menu opening at `at` (physical pixels), flipping around the same point.
    pub fn new(entries: Vec<Entry<T>>, at: (i32, i32)) -> Menu<T> {
        Menu::with_flip(entries, at, at)
    }

    /// A menu opening at `at` that flips to end at `flip` when it does not fit.
    pub fn with_flip(entries: Vec<Entry<T>>, at: (i32, i32), flip: (i32, i32)) -> Menu<T> {
        let mut scroll = ScrollView::new(true, false);
        scroll.set_glide(false);
        Menu {
            entries,
            at,
            flip,
            hover: None,
            min_w: 0,
            rect: Rect::default(),
            rects: Vec::new(),
            whys: Vec::new(),
            scroll,
            reveal: false,
            rehover: false,
            item_h: 1,
        }
    }

    /// At least `w` physical pixels wide.
    pub fn min_width(self, w: i32) -> Menu<T> {
        Menu { min_w: w, ..self }
    }

    /// Opened by the keyboard: the first item usable highlighted.
    pub fn highlight_first(mut self) -> Menu<T> {
        self.step(1);
        self
    }

    pub fn entries(&self) -> &[Entry<T>] {
        &self.entries
    }

    /// The line the highlight is on, counting separators.
    pub fn hovered(&self) -> Option<usize> {
        self.hover
    }

    /// Highlights line `i` (if it can be chosen).
    pub fn set_hovered(&mut self, i: Option<usize>) {
        self.hover = i.filter(|&i| self.entries.get(i).is_some_and(Entry::usable));
        self.reveal = self.hover.is_some();
    }

    /// The items, without the separators between them.
    fn items(&self) -> impl Iterator<Item = &MenuItem> {
        self.entries.iter().filter_map(|e| match e {
            Entry::Item(it, _) => Some(it),
            Entry::Separator | Entry::Title(_) | Entry::About(_) => None,
        })
    }

    /// The panel as last drawn.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Moves the highlight by `d`, wrapping and skipping what cannot be chosen.
    fn step(&mut self, d: isize) {
        let n = self.entries.len();
        let from = self.hover.map_or(if d > 0 { -1 } else { n as isize }, |h| h as isize) + d;
        if let Some(i) = next_selectable(n, from, d, true, &|i| self.entries[i].usable()) {
            self.hover = Some(i);
            self.reveal = true;
        }
    }

    /// What line `i` stands for, if it is an item that can be chosen.
    fn chosen(&self, i: usize) -> Reply<MenuAction<T>> {
        match self.entries.get(i) {
            Some(Entry::Item(it, value)) if it.enabled => Reply::Action(MenuAction::Chosen(value.clone())),
            _ => Reply::Handled,
        }
    }

    /// The pointer's wheel or the bar moved the lines (when `moved`): redrawn, with the
    /// highlight on the line that comes under the pointer.
    fn scrolled(&mut self, moved: bool) -> Reply<MenuAction<T>> {
        self.rehover |= moved;
        Reply::changed(moved)
    }

    fn layout(&mut self, ui: &mut Ui, area: Rect) {
        let pad = ui.px(POPUP_PAD);
        let (item_h, sep_h, margin) = (MENU_ROW.height(ui), ui.px(SEP_H), ui.px(MARGIN));
        let check = if self.items().any(|it| it.checked.is_some()) { ui.px(CHECK_W) } else { 0 };
        let why_max = ui.px(WHY_MAX_W);
        let content = self
            .items()
            .map(|it| {
                let hint = if it.hint.is_empty() { 0 } else { ui.text.measure(&it.hint, Face::MonoTiny).ceil() as i32 + ui.px(HINT_ROOM) };
                let why = if it.why.is_empty() { 0 } else { check + (ui.text.measure(&it.why, Face::Small).ceil() as i32).min(why_max) };
                (check + ui.text.measure(&it.label, Face::Sans).ceil() as i32 + hint).max(why)
            })
            .max()
            .unwrap_or(0);
        let titles = self
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Title(s) => Some(ui.text.measure(s, Face::Caps).ceil() as i32),
                Entry::About(s) => Some((ui.text.measure(s, Face::Small).ceil() as i32).min(why_max)),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let content = content.max(titles);
        let w = (content + 2 * pad + ui.px(SIDES)).max(ui.px(MENU_MIN_WIDTH)).max(self.min_w).min(area.w - 2 * margin);
        // A why wraps within the label's room.
        let about_w = (w - 2 * pad - 2 * ui.px(ITEM_INSET)).max(1);
        let why_w = (about_w - check).max(1);
        let why_line = ui.line_h(Face::Small);
        self.whys = self
            .entries
            .iter()
            .map(|e| match e {
                Entry::Item(it, _) if !it.why.is_empty() => wrap(ui.text, &it.why, Face::Small, why_w),
                Entry::About(s) => wrap(ui.text, s, Face::Small, about_w),
                _ => Vec::new(),
            })
            .collect();
        let title_h = ui.line_h(Face::Caps) + ui.px(TITLE_PAD_TOP) + ui.px(TITLE_PAD_BOTTOM);
        let heights: Vec<i32> = self
            .entries
            .iter()
            .zip(&self.whys)
            .map(|(e, whys)| match e {
                // The why's lines go under the label, the row keeping its own room below them.
                Entry::Item(..) if !whys.is_empty() => item_h + whys.len() as i32 * why_line,
                Entry::Item(..) => item_h,
                Entry::Separator => sep_h,
                Entry::Title(_) => title_h,
                Entry::About(_) => whys.len() as i32 * why_line + ui.px(ABOUT_PAD_BOTTOM),
            })
            .collect();
        let content_h: i32 = heights.iter().sum();
        let h = (2 * pad + content_h).min(area.h - 2 * margin);
        // A menu that scrolls is wider by its bar, which then stands beside the lines, not over
        // their keys.
        let bar = if 2 * pad + content_h > h { ui.px(GUTTER) } else { 0 };
        let w = (w + bar).min(area.w - 2 * margin);
        let x = if self.at.0 + w > area.right() - margin { self.flip.0 - w } else { self.at.0 };
        let y = if self.at.1 + h > area.bottom() - margin { self.flip.1 - h } else { self.at.1 };
        let x = x.min(area.right() - w - margin).max(area.x + margin);
        let y = y.min(area.bottom() - h - margin).max(area.y + margin);
        self.rect = Rect::new(x, y, w, h);
        self.item_h = item_h;
        // The lines show between the panel's padding, scrolled when they do not all fit.
        let view = Rect::new(x, y + pad, w, h - 2 * pad);
        self.scroll.layout(view, self.rect, (i64::from(w), i64::from(content_h)), ui.scale);
        let tops: Vec<i32> = heights.iter().scan(0, |top, eh| Some(std::mem::replace(top, *top + eh))).collect();
        if std::mem::take(&mut self.reveal)
            && let Some(i) = self.hover
        {
            let (top, bottom) = (i64::from(tops[i]), i64::from(tops[i] + heights[i]));
            self.scroll.reveal(None, Some((top, bottom)), false, ui.now);
        }
        let dy = self.scroll.offset().1 as i32;
        self.rects = tops.iter().zip(&heights).map(|(top, eh)| Rect::new(x + pad, view.y + top - dy, w - 2 * pad - bar, *eh)).collect();
        // What the pointer rests on moved under it: the highlight goes with the pointer, while
        // the pointer is over the lines.
        let (px, py) = self.scroll.pointer();
        if std::mem::take(&mut self.rehover) && view.contains(px, py) {
            self.hover = self.item_at(px, py);
        }
    }

    /// Draws the menu within `area` (the window).
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, area: Rect) {
        self.layout(ui, area);
        let t = ui.theme;
        let rad = MENU_RADIUS * ui.scale;
        let was = c.narrow_clip(area);
        panel(c, ui, self.rect, rad);
        c.narrow_clip(self.scroll.view().intersect(&self.rect.inset(1, 1)));
        let pad = ui.px(ITEM_INSET);
        let check = if self.items().any(|it| it.checked.is_some()) { ui.px(CHECK_W) } else { 0 };
        let item_h = MENU_ROW.height(ui);
        for (i, (e, r)) in self.entries.iter().zip(&self.rects).enumerate() {
            let it = match e {
                Entry::Item(it, _) => it,
                Entry::Separator => {
                    c.fill(Rect::new(r.x, r.y + r.h / 2, r.w, 1), t.line);
                    continue;
                }
                Entry::Title(s) => {
                    let line = Rect::new(r.x, r.y + ui.px(TITLE_PAD_TOP), r.w, ui.line_h(Face::Caps));
                    ui.text.draw(c, (r.x + pad, ui.text_y(line, Face::Caps)), s, Face::Caps, t.fg_faint, r.w - 2 * pad);
                    continue;
                }
                Entry::About(s) => {
                    for (k, l) in self.whys.get(i).into_iter().flatten().enumerate() {
                        let y = r.y + k as i32 * ui.line_h(Face::Small);
                        ui.text.draw(c, (r.x + pad, y), &s[l.clone()], Face::Small, t.fg_muted, r.w - 2 * pad);
                    }
                    continue;
                }
            };
            let full = *r;
            // The label's row; a why's lines go under it.
            let r = &Rect::new(full.x, full.y, full.w, item_h);
            let under = (self.hover == Some(i)).then_some(t.sel);
            if let Some(fill) = under {
                c.round_rect(full, ROW_RADIUS * ui.scale, fill);
            }
            let ink = t.ink(under);
            let dim = ink.faint;
            let fg = match (it.enabled, it.danger) {
                (false, _) => ink.faint,
                (true, true) => ink.error,
                (true, false) => ink.fg,
            };
            let ty = ui.text_y(*r, Face::Sans);
            let mut right = r.right() - pad;
            if !it.hint.is_empty() {
                // The key in small monospace, right-aligned.
                let w = ui.text.measure(&it.hint, Face::MonoTiny).ceil() as i32;
                ui.text.draw(c, (right - w, ui.text_y(*r, Face::MonoTiny)), &it.hint, Face::MonoTiny, dim, w + 1);
                right -= w + ui.px(HINT_GAP);
            }
            if it.checked == Some(true) {
                // Where a checkbox would sit, a little left of the label's inset.
                let s = ui.px(CHECKBOX_SIZE);
                icons::draw(c, ui, Icon::Check, Rect::new(r.x + pad - ui.px(3.0), r.y + (r.h - s) / 2, s, s), if it.enabled { t.accent } else { dim });
            }
            ui.text.draw(c, (r.x + pad + check, ty), &it.label, Face::Sans, fg, right - r.x - pad - check);
            // The why, close under the label, in the row's lower room.
            let why_line = ui.line_h(Face::Small);
            let mut wy = r.y + (r.h + ui.line_h(Face::Sans)) / 2;
            for l in self.whys.get(i).into_iter().flatten() {
                ui.text.draw(c, (r.x + pad + check, wy), &it.why[l.clone()], Face::Small, dim, full.w - 2 * pad - check);
                wy += why_line;
            }
        }
        c.set_clip(was);
        self.scroll.draw_bars(c, t);
    }

    /// The line at (x, y) if it can be chosen.
    fn item_at(&self, x: f64, y: f64) -> Option<usize> {
        self.line_at(x, y).filter(|&i| self.entries[i].usable())
    }

    /// The line at (x, y) as last drawn, counting separators, whether or not it can be chosen:
    /// for a tooltip saying why an item is greyed out.
    pub fn line_at(&self, x: f64, y: f64) -> Option<usize> {
        if !self.scroll.view().contains(x, y) || self.scroll.bar_at(x, y).is_some() {
            return None;
        }
        self.rects.iter().position(|r| r.contains(x, y))
    }

    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<MenuAction<T>> {
        match input {
            Input::Key(k) => match &k.key {
                Key::Named(NamedKey::ArrowDown) => {
                    self.step(1);
                    Reply::Redraw
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.step(-1);
                    Reply::Redraw
                }
                Key::Named(NamedKey::Home) => {
                    self.hover = None;
                    self.step(1);
                    Reply::Redraw
                }
                Key::Named(NamedKey::End) => {
                    self.hover = None;
                    self.step(-1);
                    Reply::Redraw
                }
                Key::Named(NamedKey::Escape) => Reply::Action(MenuAction::Closed),
                // A held key repeating since it opened the menu must not choose.
                Key::Named(NamedKey::Enter | NamedKey::Space) if !k.repeat => match self.hover {
                    Some(i) => self.chosen(i),
                    None => Reply::Handled,
                },
                // A menu takes every key while open.
                _ => Reply::Handled,
            },
            &Input::WheelLines { y, .. } => {
                let moved = self.scroll.wheel(0.0, y, false, self.item_h, ui.now);
                self.scrolled(moved)
            }
            &Input::WheelPixels { y, .. } => {
                let moved = self.scroll.wheel_pixels(0.0, y);
                self.scrolled(moved)
            }
            &Input::Release { .. } if self.scroll.dragging() => Reply::changed(self.scroll.release()),
            &Input::PointerMove { x, y } => {
                // The bar lights under the pointer, and a thumb being dragged follows it.
                let bar = self.scroll.drag(x, y);
                if self.scroll.dragging() {
                    return self.scrolled(bar);
                }
                let h = self.item_at(x, y);
                if h.is_none() && !self.rect.contains(x, y) {
                    return Reply::changed(bar);
                }
                Reply::changed(std::mem::replace(&mut self.hover, h) != h || bar)
            }
            &Input::Press { x, y, button, .. } => {
                if !self.rect.contains(x, y) {
                    return Reply::Action(MenuAction::Closed);
                }
                if self.scroll.bar_at(x, y).is_some() {
                    let page = i64::from(self.scroll.view().h);
                    let moved = self.scroll.press(x, y, (0, page), ui.now);
                    return self.scrolled(moved);
                }
                match self.item_at(x, y) {
                    Some(i) if button == MouseButton::Left => self.chosen(i),
                    _ => Reply::Handled,
                }
            }
            _ => Reply::Handled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;
    use crate::theme::Theme;
    use crate::widgets::MemoryHost;
    use crate::window::ModifiersState;
    use std::time::Instant;

    /// Keys skip separators and greyed-out items and wrap; it flips to stay in the window; a
    /// click chooses, a click outside closes. Choosing hands back what the item stands for,
    /// whatever the separators before it.
    #[test]
    fn keys_skip_and_wrap_clicks_choose() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let entries = vec![
            Entry::Item(MenuItem::new("Copy", "Ctrl+C"), "copy"),
            Entry::Item(MenuItem::new("Paste", "Ctrl+V").disabled(), "paste"),
            Entry::Separator,
            Entry::Item(MenuItem::new("Wrap", "").checked(true), "wrap"),
        ];
        let mut m = Menu::new(entries, (580, 380));
        let mut buf = vec![0u32; 600 * 400];
        let mut c = Canvas::new(&mut buf, 600, 400);
        let area = Rect::new(0, 0, 600, 400);
        m.draw(&mut c, &mut ui, area);
        assert!(m.rect().right() <= 600 && m.rect().bottom() <= 400 && m.rect().right() <= 580, "flipped: {:?}", m.rect());
        let k = |n| Input::named(n, ModifiersState::empty());
        m.handle(&mut ui, &mut host, &k(NamedKey::ArrowDown));
        assert_eq!(m.hovered(), Some(0));
        m.handle(&mut ui, &mut host, &k(NamedKey::ArrowDown));
        assert_eq!(m.hovered(), Some(3), "past the greyed-out item and the separator");
        assert_eq!(m.handle(&mut ui, &mut host, &k(NamedKey::Enter)), Reply::Action(MenuAction::Chosen("wrap")));
        m.handle(&mut ui, &mut host, &k(NamedKey::ArrowDown));
        assert_eq!(m.hovered(), Some(0), "wraps");
        assert_eq!(m.handle(&mut ui, &mut host, &k(NamedKey::Enter)), Reply::Action(MenuAction::Chosen("copy")));
        let r = m.rects[3];
        let press = |x: i32, y: i32| Input::Press { x: x as f64, y: y as f64, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(m.handle(&mut ui, &mut host, &press(r.x + 5, r.y + 5)), Reply::Action(MenuAction::Chosen("wrap")));
        let r = m.rects[1];
        assert_eq!(m.handle(&mut ui, &mut host, &press(r.x + 5, r.y + 5)), Reply::Handled, "greyed out");
        let r = m.rects[2];
        assert_eq!(m.handle(&mut ui, &mut host, &press(r.x + 5, r.y + r.h / 2)), Reply::Handled, "a separator");
        assert_eq!(m.handle(&mut ui, &mut host, &press(5, 5)), Reply::Action(MenuAction::Closed));
        assert_eq!(m.handle(&mut ui, &mut host, &k(NamedKey::Escape)), Reply::Action(MenuAction::Closed));
    }
    /// A menu taller than its area scrolls: a key keeps the highlight in sight, the wheel moves
    /// the lines, and a line out of sight is not under the pointer, also below the panel.
    #[test]
    fn a_menu_taller_than_its_area_scrolls() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let entries: Vec<Entry<usize>> = (0..40).map(|i| Entry::Item(MenuItem::new(&format!("Column {i}"), ""), i)).collect();
        let mut m = Menu::new(entries, (10, 10));
        let (w, h) = (400, 240);
        let mut buf = vec![0u32; (w * h) as usize];
        let area = Rect::new(0, 0, w, h);
        let mut draw = |m: &mut Menu<usize>, ui: &mut Ui| m.draw(&mut Canvas::new(&mut buf, w, h), ui, area);
        draw(&mut m, &mut ui);
        let view = m.scroll.view();
        assert!(m.rect().bottom() <= h && view.bottom() <= m.rect().bottom(), "{:?}", m.rect());
        let below = m.rects[39];
        assert!(below.y >= view.bottom(), "the last line is out of sight at first");
        assert_eq!(m.line_at(f64::from(below.x + 5), f64::from(below.y + 2)), None, "not under the pointer");

        let k = |n| Input::named(n, ModifiersState::empty());
        m.handle(&mut ui, &mut host, &k(NamedKey::End));
        draw(&mut m, &mut ui);
        let last = m.rects[39];
        assert_eq!(m.hovered(), Some(39));
        assert!(last.y >= view.y && last.bottom() <= view.bottom(), "End shows the last line: {last:?} in {view:?}");
        assert_eq!(m.line_at(f64::from(last.x + 5), f64::from(last.y + 2)), Some(39));
        assert_eq!(m.handle(&mut ui, &mut host, &k(NamedKey::Enter)), Reply::Action(MenuAction::Chosen(39)));

        m.handle(&mut ui, &mut host, &k(NamedKey::Home));
        draw(&mut m, &mut ui);
        assert_eq!(m.rects[0].y, view.y, "Home shows the first line again");
        let wheel = Input::WheelLines { x: 0.0, y: -2.0, mods: ModifiersState::empty() };
        assert_eq!(m.handle(&mut ui, &mut host, &wheel), Reply::Redraw);
        draw(&mut m, &mut ui);
        assert!(m.rects[0].y < view.y, "the wheel scrolled down: {:?}", m.rects[0]);

        // The rows stand clear of the bar, which lights under the pointer.
        let r = *m.rects.iter().find(|r| r.y >= view.y).expect("a line in sight");
        let (bx, by) = (f64::from(m.rect().right() - 2), f64::from(view.y + 5));
        assert_eq!(m.scroll.bar_at(f64::from(r.right() - 1), f64::from(r.y + 2)), None, "a row's end is not under the bar");
        assert!(m.scroll.bar_at(bx, by).is_some(), "the bar is at the panel's right edge");
        m.handle(&mut ui, &mut host, &Input::PointerMove { x: bx, y: by });
        assert!(m.scroll.active(crate::widgets::scroll::Bar::Vertical), "lit under the pointer");

        // After the wheel, the highlight is on the line under the pointer.
        let first = m.rects.iter().position(|r| r.y >= view.y).expect("a line in sight");
        let r = m.rects[first + 1];
        let (px, py) = (f64::from(r.x + 5), f64::from(r.y + r.h / 2));
        m.handle(&mut ui, &mut host, &Input::PointerMove { x: px, y: py });
        assert_eq!(m.hovered(), Some(first + 1));
        m.handle(&mut ui, &mut host, &wheel);
        draw(&mut m, &mut ui);
        let under = m.line_at(px, py);
        assert!(under.is_some_and(|i| i > first + 1), "scrolled: {under:?}");
        assert_eq!(m.hovered(), under, "the highlight follows the pointer");

        // A menu that opens with its choice highlighted shows it.
        let entries: Vec<Entry<usize>> = (0..40).map(|i| Entry::Item(MenuItem::new(&format!("Column {i}"), ""), i)).collect();
        let mut m = Menu::new(entries, (10, 10));
        m.set_hovered(Some(30));
        draw(&mut m, &mut ui);
        let r = m.rects[30];
        assert!(r.y >= view.y && r.bottom() <= view.bottom(), "the choice shows: {r:?} in {view:?}");
    }

    /// A title is a line of its own that the keys and the pointer skip; an item's why adds
    /// lines under its label, wrapping within the menu rather than widening it past its cap.
    #[test]
    fn titles_are_skipped_and_whys_wrap_under_the_label() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let long = "This result has no time column: a time chart takes x from a column of times, and none of these columns holds times.";
        let entries = vec![
            Entry::Title("Fit this result".into()),
            Entry::Item(MenuItem::new("Line chart", ""), "line"),
            Entry::Title("Do not fit".into()),
            Entry::Item(MenuItem::new("Time chart", "").disabled().why(long), "time"),
            Entry::Item(MenuItem::new("Pie chart", "").disabled().why("Needs one name per row."), "pie"),
        ];
        let mut m = Menu::new(entries, (10, 10));
        let mut buf = vec![0u32; 900 * 600];
        let mut c = Canvas::new(&mut buf, 900, 600);
        m.draw(&mut c, &mut ui, Rect::new(0, 0, 900, 600));
        let item_h = MENU_ROW.height(&ui);
        assert_eq!(m.rects[1].h, item_h, "no why, one row");
        assert!(m.rects[3].h >= item_h + 2 * ui.line_h(Face::Small), "the long why wraps: {:?}", m.rects[3]);
        assert_eq!(m.rects[4].h, item_h + ui.line_h(Face::Small), "the short why is one line");
        assert!(m.rect().w <= ui.px(WHY_MAX_W) + ui.px(CHECK_W) + 2 * ui.px(POPUP_PAD) + ui.px(SIDES) + 2, "capped: {:?}", m.rect());
        let k = |n| Input::named(n, ModifiersState::empty());
        m.handle(&mut ui, &mut host, &k(NamedKey::ArrowDown));
        assert_eq!(m.hovered(), Some(1), "past the title");
        m.handle(&mut ui, &mut host, &k(NamedKey::ArrowDown));
        assert_eq!(m.hovered(), Some(1), "only one item can be chosen");
        let r = m.rects[0];
        let press = Input::Press { x: (r.x + 5) as f64, y: (r.y + 3) as f64, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(m.handle(&mut ui, &mut host, &press), Reply::Handled, "a title");
    }

    /// What a menu is about wraps: a long name makes it taller, not as wide as the name, and the
    /// keys skip it.
    #[test]
    fn what_a_menu_is_about_wraps() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let name = "sql-contoso-retail-production-westeurope-01/sqldb-contoso-retail-billing-production-westeurope";
        let entries = vec![Entry::Title("MCP".into()), Entry::About(name.into()), Entry::Item(MenuItem::new("off", ""), 0)];
        let mut m = Menu::new(entries, (10, 10));
        let mut buf = vec![0u32; 1200 * 400];
        m.draw(&mut Canvas::new(&mut buf, 1200, 400), &mut ui, Rect::new(0, 0, 1200, 400));
        assert!(m.rect().w <= ui.px(WHY_MAX_W) + 2 * ui.px(POPUP_PAD) + ui.px(SIDES) + 2, "{:?}", m.rect());
        assert!(m.rects[1].h >= 2 * ui.line_h(Face::Small), "{:?}", m.rects[1]);
        m.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, ModifiersState::empty()));
        assert_eq!(m.hovered(), Some(2));
    }
}
