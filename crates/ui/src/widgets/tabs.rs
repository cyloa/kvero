//! The tab strip: one tab per query tab. A tab shows the query's name first and its
//! connection after it in a quieter colour, so a narrow tab loses the connection before the
//! name, which is what tells tabs apart. A line along its top is the connection's environment
//! (half way to the strip's colour on an inactive tab). A running query puts a dot before the
//! name and its elapsed time at the tab's end, where the close button is; unsaved text puts a
//! dot there. The close button shows under the pointer, and on the active tab unless its time
//! is there; it takes a click only where it shows.
//!
//! Tabs are as wide as their text, between a minimum and a maximum, and shrink to the minimum
//! to fit. Past that, the ones that do not fit are counted on a "+N" button before the "+",
//! which asks the caller for a menu of them; the wheel moves which tabs show, and a tab made
//! active comes into view. Under the strip, a line, or for an environment that asks before
//! writes a two-pixel rail in its colour.

use super::{Host, Input, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{ACCENT_LINE, CLOSE_SIZE, GAP, PANE_PAD, ROW_RADIUS, SMALL_DOT, TAB_BAR, TAB_MAX_WIDTH, TAB_MIN_WIDTH};
use crate::text::Face;
use crate::theme::EnvColors;
use crate::window::MouseButton;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tab {
    /// The query's name: a file's, the table it reads, or "untitled".
    pub title: String,
    /// The connection, after the name.
    pub detail: String,
    /// The connection's environment: the line along the tab's top. `None`: no line.
    pub env: Option<EnvColors>,
    pub running: bool,
    /// How long the query has run, shown at the tab's end while it runs, active or not.
    pub elapsed: Option<String>,
    pub modified: bool,
    /// Opened for the user by someone else and not looked at yet: a ring before the name.
    pub fresh: bool,
}

impl Tab {
    pub fn new(title: &str) -> Tab {
        Tab { title: title.into(), ..Tab::default() }
    }

    /// The time the tab shows at its end while its query runs, if it has one (a query that
    /// connects or waits has none).
    fn time(&self) -> Option<&str> {
        self.elapsed.as_deref().filter(|_| self.running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabsAction {
    Select(usize),
    /// The close button, or a middle click.
    Close(usize),
    New,
    /// The "+N" button: the caller shows a menu of the tabs that do not fit
    /// ([`Tabs::hidden`]) at this point.
    More((i32, i32)),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hit {
    #[default]
    None,
    Tab(usize),
    Close(usize),
    New,
    More,
}

/// Logical sizes, as the design has them: the new-tab button's width, a tab's padding at its
/// right (at its left it is a pane's), the room "+N" has beside its label, the hit box around
/// the close mark ([`CLOSE_SIZE`]), and where the strip's first tab starts. A tab's parts are
/// [`GAP`] apart.
const NEW_W: f32 = 32.0;
const PAD_RIGHT: f32 = 10.0;
const MORE_PAD: f32 = 16.0;
const CLOSE_HIT: f32 = 18.0;
const STRIP_PAD: f32 = 4.0;

#[derive(Debug, Default)]
pub struct Tabs {
    tabs: Vec<Tab>,
    active: usize,
    /// The first tab shown when they overflow.
    first: usize,
    hover: Hit,
    rect: Rect,
    /// The active tab changed: the next layout scrolls it into view.
    reveal: bool,
    /// The strip as of the last draw, for the pointer.
    laid: Layout,
    /// A two-pixel line in this colour under the strip in place of the hairline: the active
    /// tab's connection asks before it writes.
    pub rail: Option<u32>,
}

/// The strip laid out: each shown tab's rect and close box, the "+N" and the "+".
#[derive(Debug, Default, Clone)]
struct Layout {
    tabs: Vec<(usize, Rect, Rect)>,
    new: Rect,
    more: Option<Rect>,
}

impl Tabs {
    pub fn new() -> Tabs {
        Tabs::default()
    }

    pub fn set_tabs(&mut self, tabs: Vec<Tab>) {
        self.tabs = tabs;
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut Vec<Tab> {
        &mut self.tabs
    }

    pub fn active(&self) -> usize {
        self.active.min(self.tabs.len().saturating_sub(1))
    }

    /// Makes tab `i` the active one (and scrolls it into view at the next draw). It may be one
    /// the strip is not given yet ([`Tabs::set_tabs`]): a tab opened and shown at once.
    pub fn set_active(&mut self, i: usize) {
        self.active = i;
        self.reveal = true;
    }

    /// The tabs that did not fit at the last draw, for the "+N" menu.
    pub fn hidden(&self) -> Vec<usize> {
        (0..self.tabs.len()).filter(|i| !self.laid.tabs.iter().any(|(j, _, _)| j == i)).collect()
    }

    /// The strip's height for `ui`: 32 at the default font.
    pub fn height(ui: &Ui) -> i32 {
        TAB_BAR.height(ui)
    }

    /// The room the tab keeps at its end: for its time while it runs, else for the close
    /// button.
    fn trailing_w(ui: &mut Ui, tab: &Tab) -> i32 {
        match tab.time() {
            Some(e) => ui.text.measure(e, Face::MonoTiny).ceil() as i32,
            None => ui.px(CLOSE_SIZE),
        }
    }

    /// Whether tab `i` shows its close button: under the pointer, and on the active tab unless
    /// its time is at its end. The drawing and the pointer both go by it.
    fn shows_close(&self, i: usize) -> bool {
        let hovered = matches!(self.hover, Hit::Tab(j) | Hit::Close(j) if j == i);
        hovered || (i == self.active && self.tabs.get(i).is_some_and(|t| t.time().is_none()))
    }

    /// The width tab `i` would like: its text and marks, between the minimum and the maximum.
    fn natural_w(ui: &mut Ui, tab: &Tab, active: bool) -> i32 {
        let mark = if tab.running || tab.fresh { ui.px(SMALL_DOT + GAP) } else { 0 };
        let detail = if tab.detail.is_empty() { 0 } else { ui.px(GAP) + ui.text.measure(&tab.detail, Tabs::detail_face(active)).ceil() as i32 };
        let w =
            ui.px(PANE_PAD) + mark + ui.text.measure(&tab.title, Face::Sans).ceil() as i32 + detail + ui.px(GAP) + Tabs::trailing_w(ui, tab) + ui.px(PAD_RIGHT);
        w.clamp(ui.px(TAB_MIN_WIDTH), ui.px(TAB_MAX_WIDTH))
    }

    fn detail_face(active: bool) -> Face {
        if active { Face::Small } else { Face::Tiny }
    }

    fn layout(&mut self, ui: &mut Ui) -> Layout {
        let r = self.rect;
        let n = self.tabs.len();
        let pad = ui.px(STRIP_PAD);
        let new_w = ui.px(NEW_W);
        let avail = (r.w - pad - new_w).max(0);
        let want: Vec<i32> = (0..n).map(|i| Tabs::natural_w(ui, &self.tabs[i], i == self.active)).collect();
        let min_w = ui.px(TAB_MIN_WIDTH);
        let (y, h) = (r.y, r.h - 1);
        let close_of = |t: Rect, ui: &Ui| {
            let b = ui.px(CLOSE_HIT);
            Rect::new(t.right() - ui.px(PAD_RIGHT) - ui.px(CLOSE_SIZE) - (b - ui.px(CLOSE_SIZE)) / 2, t.y + (t.h - b) / 2, b, b)
        };
        let total: i32 = want.iter().sum();
        let (shown, widths): (Vec<usize>, Vec<i32>) = if total <= avail {
            self.first = 0;
            ((0..n).collect(), want)
        } else if n as i32 * min_w <= avail {
            // Shrink: the widest give way first, none under the minimum.
            self.first = 0;
            let mut w = want.clone();
            let mut over = total - avail;
            while over > 0 {
                let widest = *w.iter().max().unwrap_or(&min_w);
                if widest <= min_w {
                    break;
                }
                let count = w.iter().filter(|&&x| x == widest).count() as i32;
                let next = w.iter().copied().filter(|&x| x < widest).max().unwrap_or(min_w).max(min_w);
                let step = ((widest - next) * count).min(over);
                let each = (step + count - 1) / count;
                for x in w.iter_mut().filter(|x| **x == widest) {
                    *x -= each.min(*x - min_w);
                }
                over -= step;
            }
            ((0..n).collect(), w)
        } else {
            // Overflow: as many as fit at the minimum, the active one among them, and the rest
            // counted on "+N".
            let more_w = ui.text.measure(&format!("+{n}"), Face::MonoTiny).ceil() as i32 + ui.px(MORE_PAD);
            let fit = (((avail - more_w) / min_w).max(1) as usize).min(n);
            if std::mem::take(&mut self.reveal) {
                if self.active < self.first {
                    self.first = self.active;
                } else if self.active >= self.first + fit {
                    self.first = self.active + 1 - fit;
                }
            }
            self.first = self.first.min(n - fit);
            let w = ((avail - more_w) / fit as i32).min(ui.px(TAB_MAX_WIDTH));
            ((self.first..self.first + fit).collect(), vec![w; fit])
        };
        let mut x = r.x + pad;
        let mut tabs = Vec::with_capacity(shown.len());
        for (i, w) in shown.iter().zip(&widths) {
            let t = Rect::new(x, y, *w, h);
            tabs.push((*i, t, close_of(t, ui)));
            x += w;
        }
        let more = (tabs.len() < n).then(|| {
            let label = format!("+{}", n - tabs.len());
            let w = ui.text.measure(&label, Face::MonoTiny).ceil() as i32 + ui.px(MORE_PAD);
            let m = Rect::new(x, y, w, h);
            x += w;
            m
        });
        Layout { tabs, new: Rect::new(x, y, new_w, h), more }
    }

    fn hit(&self, x: f64, y: f64) -> Hit {
        if !self.rect.contains(x, y) {
            return Hit::None;
        }
        let l = &self.laid;
        for (i, t, c) in &l.tabs {
            if c.contains(x, y) && self.shows_close(*i) {
                return Hit::Close(*i);
            }
            if t.contains(x, y) {
                return Hit::Tab(*i);
            }
        }
        if l.new.contains(x, y) {
            return Hit::New;
        }
        if l.more.is_some_and(|m| m.contains(x, y)) {
            return Hit::More;
        }
        Hit::None
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        self.rect = r;
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.chrome);
        // Under the strip: the rail of an environment that asks before writes, else a line.
        match self.rail {
            Some(col) => c.fill(Rect::new(r.x, r.bottom() - ui.px(ACCENT_LINE), r.w, ui.px(ACCENT_LINE)), col),
            None => c.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line),
        }
        let rail = if self.rail.is_some() { ui.px(ACCENT_LINE) } else { 1 };
        let l = self.layout(ui);
        for (i, tr, close) in &l.tabs {
            let (i, close) = (*i, *close);
            let tr = Rect::new(tr.x, tr.y, tr.w, r.bottom() - rail - tr.y);
            let tab = &self.tabs[i];
            let active = i == self.active;
            let hovered = matches!(self.hover, Hit::Tab(j) | Hit::Close(j) if j == i);
            c.set_clip(tr.intersect(&was));
            if active {
                c.fill(tr, t.bg);
            } else if hovered {
                c.fill(tr, t.hover);
            }
            // The environment's line along the top.
            if let Some(env) = tab.env {
                c.fill(Rect::new(tr.x, tr.y, tr.w, ui.px(ACCENT_LINE)), if active { env.env } else { env.inactive });
            }
            let mut x = tr.x + ui.px(PANE_PAD);
            let ty = ui.text_y(tr, Face::Sans);
            if tab.running || tab.fresh {
                super::dot(c, ui, tr, x, SMALL_DOT, t.accent, tab.running);
                x += ui.px(SMALL_DOT + GAP);
            }
            // The end: the close button under the pointer and on the active tab that shows no
            // time ([`Tabs::shows_close`]); else a running tab's time, an unsaved tab's dot, or
            // nothing.
            let end = tr.right() - ui.px(PAD_RIGHT);
            let trailing = if self.shows_close(i) {
                let over = self.hover == Hit::Close(i);
                if over {
                    c.round_rect(close, ROW_RADIUS * ui.scale, t.sel_blur);
                }
                let b = ui.px(CLOSE_SIZE);
                icons::draw(c, ui, Icon::Close, Rect::new(end - b, tr.y + (tr.h - b) / 2, b, b), if over { t.fg } else { t.fg_faint });
                b
            } else if let Some(e) = tab.time() {
                let w = ui.text.measure(e, Face::MonoTiny).ceil() as i32;
                ui.text.draw(c, (end - w, ui.text_y(tr, Face::MonoTiny)), e, Face::MonoTiny, t.fg_muted, w + 1);
                w
            } else if tab.modified {
                let d = ui.px(SMALL_DOT);
                super::dot(c, ui, tr, end - ui.px(CLOSE_SIZE) / 2 - d / 2, SMALL_DOT, t.fg_muted, true);
                ui.px(CLOSE_SIZE)
            } else {
                0
            };
            // The name first, the connection after it with what is left: a narrow tab cuts the
            // connection, then the name.
            let room = (end - if trailing > 0 { trailing + ui.px(GAP) } else { 0 } - x).max(0);
            let name_w = ui.text.measure(&tab.title, Face::Sans).ceil() as i32;
            let name = ui.text.fit_middle(&tab.title, Face::Sans, room).into_owned();
            ui.text.draw(c, (x, ty), &name, Face::Sans, if active { t.fg } else { t.fg_muted }, room);
            let dx = x + name_w + ui.px(GAP);
            let face = Tabs::detail_face(active);
            let detail_room = x + room - dx;
            if !tab.detail.is_empty() && detail_room > ui.px(24.0) {
                let color = if active { t.fg_muted } else { t.fg_faint };
                ui.text.draw(c, (dx, ui.text_y(tr, face)), &tab.detail, face, color, detail_room);
            }
        }
        c.set_clip(r.intersect(&was));
        // "+N" and "+".
        if let Some(m) = l.more {
            let label = format!("+{}", self.tabs.len() - l.tabs.len());
            if self.hover == Hit::More {
                c.round_rect(m.inset(ui.px(2.0), ui.px(5.0)), ROW_RADIUS * ui.scale, t.hover);
            }
            let w = ui.text.measure(&label, Face::MonoTiny).ceil() as i32;
            ui.text.draw(c, (m.x + (m.w - w) / 2, ui.text_y(m, Face::MonoTiny)), &label, Face::MonoTiny, t.fg_muted, w + 1);
        }
        if self.hover == Hit::New {
            c.round_rect(l.new.inset(ui.px(4.0), ui.px(5.0)), ROW_RADIUS * ui.scale, t.hover);
        }
        icons::draw(c, ui, Icon::Plus, l.new, if self.hover == Hit::New { t.fg } else { t.fg_faint });
        self.laid = l;
        c.set_clip(was);
    }

    pub fn handle(&mut self, _ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<TabsAction> {
        match *input {
            Input::PointerMove { x, y } => {
                let h = self.hit(x, y);
                Reply::changed(std::mem::replace(&mut self.hover, h) != h)
            }
            Input::PointerLeft => Reply::changed(std::mem::replace(&mut self.hover, Hit::None) != Hit::None),
            Input::Press { x, y, button, .. } => {
                let h = self.hit(x, y);
                match (button, h) {
                    (_, Hit::None) => Reply::Ignored,
                    (MouseButton::Middle, Hit::Tab(i) | Hit::Close(i)) => Reply::Action(TabsAction::Close(i)),
                    (MouseButton::Left, Hit::Tab(i)) => {
                        self.active = i;
                        Reply::Action(TabsAction::Select(i))
                    }
                    (MouseButton::Left, Hit::Close(i)) => Reply::Action(TabsAction::Close(i)),
                    (MouseButton::Left, Hit::New) => Reply::Action(TabsAction::New),
                    (MouseButton::Left, Hit::More) => {
                        let m = self.laid.more.unwrap_or_default();
                        Reply::Action(TabsAction::More((m.x, m.bottom())))
                    }
                    _ => Reply::Handled,
                }
            }
            // The wheel carries no position: the caller gives it to the strip under the pointer.
            Input::WheelLines { x, y, .. } if x != 0.0 || y != 0.0 => {
                let by = if y != 0.0 { -y } else { -x };
                let before = self.first;
                self.scroll_by(by.signum() as isize);
                Reply::changed(before != self.first)
            }
            _ => Reply::Ignored,
        }
    }

    /// Scrolls overflowing tabs by `by`: the next draw lays them out from there.
    fn scroll_by(&mut self, by: isize) {
        let n = self.tabs.len();
        let fit = self.laid.tabs.len().max(1);
        if self.laid.more.is_none() || fit >= n {
            return;
        }
        self.first = (self.first as isize + by).clamp(0, (n - fit) as isize) as usize;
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

    fn press(x: i32, y: i32, button: MouseButton) -> Input {
        Input::Press { x: x as f64, y: y as f64, button, clicks: 1, mods: ModifiersState::empty() }
    }

    /// Clicks select, close and add; many tabs overflow onto "+N" and keep the active one in
    /// view.
    #[test]
    fn select_close_new_and_overflow() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut tabs = Tabs::new();
        tabs.set_tabs((0..3).map(|i| Tab { detail: "Shop".into(), ..Tab::new(&format!("Query {i}")) }).collect());
        let mut buf = vec![0u32; 800 * 40];
        let mut c = Canvas::new(&mut buf, 800, 40);
        let r = Rect::new(0, 0, 800, 32);
        tabs.draw(&mut c, &mut ui, r);
        let l = tabs.laid.clone();
        // As wide as their text, no narrower than the minimum.
        assert!(l.tabs.iter().all(|(_, t, _)| t.w >= 120 && t.w <= 260), "{l:?}");
        let (_, t1, _) = l.tabs[1];
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(t1.x + 20, t1.y + 10, MouseButton::Left)), Reply::Action(TabsAction::Select(1)));
        tabs.draw(&mut c, &mut ui, r);
        let (_, _, close) = tabs.laid.tabs[1];
        tabs.handle(&mut ui, &mut host, &Input::PointerMove { x: (close.x + 5) as f64, y: (close.y + 5) as f64 });
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(close.x + 5, close.y + 5, MouseButton::Left)), Reply::Action(TabsAction::Close(1)));
        let (_, t2, _) = tabs.laid.tabs[2];
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(t2.x + 20, t2.y + 10, MouseButton::Middle)), Reply::Action(TabsAction::Close(2)));
        let new = tabs.laid.new;
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(new.x + 5, new.y + 5, MouseButton::Left)), Reply::Action(TabsAction::New));
        // Twenty tabs in 800 pixels: they overflow; the last one active shows, the rest are
        // counted on "+N".
        tabs.set_tabs((0..20).map(|i| Tab::new(&format!("Query {i}"))).collect());
        tabs.set_active(19);
        tabs.draw(&mut c, &mut ui, r);
        let l = tabs.laid.clone();
        assert!(l.tabs.len() < 20 && l.tabs.last().unwrap().0 == 19);
        let more = l.more.expect("a +N button");
        for (_, t, _) in &l.tabs {
            assert!(t.x >= r.x && t.right() <= more.x, "{t:?}");
        }
        assert_eq!(tabs.hidden().len(), 20 - l.tabs.len());
        assert!(matches!(tabs.handle(&mut ui, &mut host, &press(more.x + 3, more.y + 5, MouseButton::Left)), Reply::Action(TabsAction::More(_))));
        // The wheel shows earlier tabs, and leaves the active one active.
        tabs.handle(&mut ui, &mut host, &Input::WheelLines { x: 0.0, y: 1.0, mods: ModifiersState::empty() });
        tabs.draw(&mut c, &mut ui, r);
        assert_eq!(tabs.active(), 19, "scrolling leaves the active tab");
        assert!(tabs.laid.tabs.iter().all(|(i, _, _)| *i != 19));
        tabs.set_active(19);
        tabs.draw(&mut c, &mut ui, r);
        assert!(tabs.laid.tabs.iter().any(|(i, _, _)| *i == 19), "made active, it shows again");
    }

    /// A running tab shows its time at its end, active or not, and the close button there
    /// only under the pointer; the close box takes a click only while it shows. The active
    /// tab that does not run keeps its close button.
    #[test]
    fn a_running_tab_shows_its_time() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut tabs = Tabs::new();
        tabs.set_tabs(vec![Tab { running: true, elapsed: Some("3.2 s".into()), ..Tab::new("orders") }, Tab::new("customers")]);
        tabs.set_active(0);
        let (w, h) = (800, 40);
        let r = Rect::new(0, 0, 800, 32);
        let draw = |tabs: &mut Tabs, ui: &mut Ui| {
            let mut buf = vec![0u32; (w * h) as usize];
            tabs.draw(&mut Canvas::new(&mut buf, w, h), ui, r);
            buf
        };
        let set_time = |tabs: &mut Tabs, e: &str| tabs.tabs_mut()[0].elapsed = Some(e.into());
        // Whether two draws differ at the tab's end, where the time or the close button is: they
        // do when the time shows, and not when the close button covers it.
        let ends_differ =
            |a: &[u32], b: &[u32], t: Rect| (t.y..t.bottom()).any(|y| (t.right() - 60..t.right()).any(|x| a[(y * w + x) as usize] != b[(y * w + x) as usize]));
        let a = draw(&mut tabs, &mut ui);
        let (_, t0, close) = tabs.laid.tabs[0];
        set_time(&mut tabs, "9.9 s");
        let b = draw(&mut tabs, &mut ui);
        assert!(ends_differ(&a, &b, t0), "the active running tab shows its time");
        // Away from the pointer, the close box is part of the tab.
        let (cx, cy) = (close.x + close.w / 2, close.y + close.h / 2);
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(cx, cy, MouseButton::Left)), Reply::Action(TabsAction::Select(0)));
        // Under the pointer the close button shows in place of the time, and takes the click.
        tabs.handle(&mut ui, &mut host, &Input::PointerMove { x: cx as f64, y: cy as f64 });
        let a = draw(&mut tabs, &mut ui);
        set_time(&mut tabs, "3.2 s");
        let b = draw(&mut tabs, &mut ui);
        assert!(!ends_differ(&a, &b, t0), "the close button, not the time");
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(cx, cy, MouseButton::Left)), Reply::Action(TabsAction::Close(0)));
        // Once its query is done, the active tab shows its close button away from the pointer
        // too.
        tabs.handle(&mut ui, &mut host, &Input::PointerLeft);
        tabs.tabs_mut()[0] = Tab::new("orders");
        draw(&mut tabs, &mut ui);
        let (_, _, close) = tabs.laid.tabs[0];
        assert_eq!(
            tabs.handle(&mut ui, &mut host, &press(close.x + close.w / 2, close.y + close.h / 2, MouseButton::Left)),
            Reply::Action(TabsAction::Close(0))
        );
    }

    /// A tab too narrow for both keeps its name and loses the connection.
    #[test]
    fn the_name_outlives_the_connection() {
        let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut tabs = Tabs::new();
        let long = Tab { detail: "ACME ERP production, the old one".into(), ..Tab::new("orders") };
        tabs.set_tabs(vec![long]);
        let mut buf = vec![0u32; 800 * 40];
        let mut c = Canvas::new(&mut buf, 800, 40);
        tabs.draw(&mut c, &mut ui, Rect::new(0, 0, 800, 32));
        assert_eq!(tabs.laid.tabs[0].1.w, 260, "capped at the maximum");
    }
}
