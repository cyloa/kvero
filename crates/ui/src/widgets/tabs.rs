//! The tab strip: one tab per query tab. A tab shows the query's name first and its
//! connection after it in a quieter colour, so a narrow tab loses the connection before the
//! name, which is what tells tabs apart. A line along its top is the connection's environment
//! (half way to the strip's colour on an inactive tab). A running query puts a dot before the
//! name and its elapsed time at the tab's end, where the close button is; unsaved text puts a
//! dot there. The close button shows under the pointer, and on the active tab unless its time
//! is there; it takes a click only where it shows.
//!
//! A badge the caller gives a tab (an open transaction's "TX") sits before the name on a chip
//! of its colour, so it shows on every tab, not only the active one.
//!
//! Tabs are as wide as their text, between a minimum and a maximum, and shrink to the minimum
//! to fit. Past that, the ones that do not fit are counted on a "+N" button before the "+",
//! which asks the caller for a menu of them; the wheel moves which tabs show, and a tab made
//! active comes into view. Under the strip, a line, or for an environment that asks before
//! writes a two-pixel rail in its colour.
//!
//! A dragged tab follows the pointer over the strip, its place left empty, and swaps places
//! with each neighbour whose middle the pointer crosses; the caller moves its own tab the same
//! way ([`TabsAction::Move`]). Held past either end of overflowing tabs, it steps on into those
//! that do not show. A double click asks for the tab's name to be typed ([`NameEdit`], over the
//! tab), a right click for the tab's menu. A badge on a tab that does not fit tints "+N".

use std::time::{Duration, Instant};

use super::textfield::TextField;
use super::{Host, Input, Overlay, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{ACCENT_LINE, CLOSE_SIZE, GAP, PANE_PAD, ROW_RADIUS, SMALL_DOT, TAB_BAR, TAB_MAX_WIDTH, TAB_MIN_WIDTH, TEXT_INSET};
use crate::text::Face;
use crate::theme::{EnvColors, lerp};
use crate::window::{Key, MouseButton, NamedKey};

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
    /// A short word before the name, in capitals on a chip of its colour, for what has to be
    /// seen on any tab, not only the active one (an open transaction). `None`: no chip.
    pub badge: Option<(String, u32)>,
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
    /// A double click on a tab: the caller lets its name be typed ([`NameEdit`]).
    Rename(usize),
    /// A right click on a tab: the caller shows the tab's menu at this point.
    Menu(usize, (i32, i32)),
    /// A tab dragged to another place: the strip moved its tab `from` to place `to`, and the
    /// caller moves its own the same way.
    Move {
        from: usize,
        to: usize,
    },
}

/// A press on a tab that may become a drag: where it started, and where the tab is now.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// The tab's place now.
    index: usize,
    /// Where the press was.
    from_x: f64,
    /// Where the pointer is now, and how far right of the tab's left edge it took the tab: the
    /// tab is drawn there while it moves.
    x: f64,
    grab: f64,
    /// The pointer went far enough from the press for a drag; until then a press that ends
    /// where it started is only a click.
    moving: bool,
    /// When the tab last stepped past an end of overflowing tabs.
    stepped: Option<Instant>,
}

/// How far the pointer goes from a press on a tab before the tab moves with it (logical
/// pixels), and how often a tab held past an end of overflowing tabs steps on.
const DRAG_START: f32 = 4.0;
const DRAG_STEP: Duration = Duration::from_millis(150);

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
/// A badge's room either side of its word, and how much of its colour its chip takes over the
/// tab's.
const BADGE_PAD: f32 = 4.0;
const BADGE_TINT: f64 = 0.18;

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
    /// A tab pressed and maybe dragged, until the button is let go.
    drag: Option<Drag>,
    /// What the last press landed on: a double click renames only the tab both its clicks
    /// were on, not one that slid under the pointer when the first closed a tab.
    pressed: Hit,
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

    /// Where the strip was at the last draw.
    pub fn bounds(&self) -> Rect {
        self.rect
    }

    /// Where tab `i` was at the last draw, if it showed: for its name typed in place.
    pub fn tab_rect(&self, i: usize) -> Option<Rect> {
        self.laid.tabs.iter().find(|(j, _, _)| *j == i).map(|(_, r, _)| *r)
    }

    /// Whether a tab is held by a press: the pointer's moves and the release are the strip's
    /// until the button is let go, wherever the pointer goes.
    pub fn holds(&self) -> bool {
        self.drag.is_some()
    }

    /// The place of the tab held by a press, if one is.
    pub fn held(&self) -> Option<usize> {
        self.drag.map(|d| d.index)
    }

    /// Whether a held tab is being dragged: the pointer went far enough from the press.
    pub fn dragging(&self) -> bool {
        self.drag.is_some_and(|d| d.moving)
    }

    /// Lets go of a held tab where it is: something else takes the pointer (a dialog came up),
    /// or the tabs changed under it, and the release will not come here.
    pub fn let_go(&mut self) {
        self.drag = None;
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
        let mut mark = if tab.running || tab.fresh { ui.px(SMALL_DOT + GAP) } else { 0 };
        if let Some((word, _)) = &tab.badge {
            mark += Tabs::badge_w(ui, word) + ui.px(GAP);
        }
        let detail = if tab.detail.is_empty() { 0 } else { ui.px(GAP) + ui.text.measure(&tab.detail, Tabs::detail_face(active)).ceil() as i32 };
        let w =
            ui.px(PANE_PAD) + mark + ui.text.measure(&tab.title, Face::Sans).ceil() as i32 + detail + ui.px(GAP) + Tabs::trailing_w(ui, tab) + ui.px(PAD_RIGHT);
        w.clamp(ui.px(TAB_MIN_WIDTH), ui.px(TAB_MAX_WIDTH))
    }

    fn detail_face(active: bool) -> Face {
        if active { Face::Small } else { Face::Tiny }
    }

    /// The width of a badge's chip for `word`.
    fn badge_w(ui: &mut Ui, word: &str) -> i32 {
        ui.text.measure(word, Face::Caps).ceil() as i32 + 2 * ui.px(BADGE_PAD)
    }

    fn layout(&mut self, ui: &mut Ui) -> Layout {
        let r = self.rect;
        let n = self.tabs.len();
        let pad = ui.px(STRIP_PAD);
        let new_w = ui.px(NEW_W);
        let avail = (r.w - pad - new_w).max(0);
        let want: Vec<i32> = (0..n).map(|i| Tabs::natural_w(ui, &self.tabs[i], i == self.active)).collect();
        let min_w = ui.px(TAB_MIN_WIDTH);
        // As tall as they are drawn: down to the line under the strip, or its rail.
        let (y, h) = (r.y, r.h - if self.rail.is_some() { ui.px(ACCENT_LINE) } else { 1 });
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
        let dragged = self.drag.filter(|d| d.moving);
        for &(i, tr, close) in &l.tabs {
            if dragged.is_some_and(|d| d.index == i) {
                continue;
            }
            self.draw_tab(c, ui, i, Rect::new(tr.x, tr.y, tr.w, r.bottom() - rail - tr.y), close, was);
        }
        // The dragged tab over the others, under the pointer where it took the tab, within the
        // strip's tabs; its place shows empty.
        if let Some(d) = dragged
            && let Some(&(i, tr, close)) = l.tabs.iter().find(|(j, _, _)| *j == d.index)
        {
            let lo = r.x + ui.px(STRIP_PAD);
            let hi = (l.more.map_or(l.new.x, |m| m.x) - tr.w).max(lo);
            let x = ((d.x - d.grab).round() as i32).clamp(lo, hi);
            let (dx, h) = (x - tr.x, r.bottom() - rail - tr.y);
            let moved = Rect::new(x, tr.y, tr.w, h);
            self.draw_tab(c, ui, i, moved, Rect::new(close.x + dx, close.y, close.w, close.h), was);
            c.set_clip(r.intersect(&was));
            c.fill(Rect::new(moved.x, moved.y, 1, h), t.line);
            c.fill(Rect::new(moved.right() - 1, moved.y, 1, h), t.line);
        }
        c.set_clip(r.intersect(&was));
        // "+N", tinted by the badge of a tab it holds, and "+".
        if let Some(m) = l.more {
            let label = format!("+{}", self.tabs.len() - l.tabs.len());
            let flag = (0..self.tabs.len()).filter(|i| !l.tabs.iter().any(|(j, _, _)| j == i)).find_map(|i| self.tabs[i].badge.as_ref().map(|b| b.1));
            let chip = m.inset(ui.px(2.0), ui.px(5.0));
            if self.hover == Hit::More {
                c.round_rect(chip, ROW_RADIUS * ui.scale, t.hover);
            } else if let Some(col) = flag {
                c.round_rect(chip, ROW_RADIUS * ui.scale, lerp(t.chrome, col, BADGE_TINT));
            }
            let w = ui.text.measure(&label, Face::MonoTiny).ceil() as i32;
            ui.text.draw(c, (m.x + (m.w - w) / 2, ui.text_y(m, Face::MonoTiny)), &label, Face::MonoTiny, flag.unwrap_or(t.fg_muted), w + 1);
        }
        if self.hover == Hit::New {
            c.round_rect(l.new.inset(ui.px(4.0), ui.px(5.0)), ROW_RADIUS * ui.scale, t.hover);
        }
        icons::draw(c, ui, Icon::Plus, l.new, if self.hover == Hit::New { t.fg } else { t.fg_faint });
        self.laid = l;
        c.set_clip(was);
    }

    /// Draws tab `i` in `tr`, its close box at `close`, clipped to `tr` within `clip`.
    fn draw_tab(&self, c: &mut Canvas, ui: &mut Ui, i: usize, tr: Rect, close: Rect, clip: Rect) {
        let t = ui.theme;
        let was = clip;
        {
            let tab = &self.tabs[i];
            let active = i == self.active;
            let hovered = matches!(self.hover, Hit::Tab(j) | Hit::Close(j) if j == i);
            c.set_clip(tr.intersect(&was));
            let surface = if active {
                t.bg
            } else if hovered {
                t.hover
            } else {
                t.chrome
            };
            if surface != t.chrome {
                c.fill(tr, surface);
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
            if let Some((word, color)) = &tab.badge {
                let w = Tabs::badge_w(ui, word);
                let h = ui.line_h(Face::Caps) + ui.px(2.0);
                let chip = Rect::new(x, tr.y + (tr.h - h) / 2, w, h);
                c.round_rect(chip, ROW_RADIUS * ui.scale, lerp(surface, *color, BADGE_TINT));
                ui.text.draw(c, (x + ui.px(BADGE_PAD), ui.text_y(chip, Face::Caps)), word, Face::Caps, *color, w);
                x += w + ui.px(GAP);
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
    }

    pub fn handle(&mut self, ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<TabsAction> {
        match *input {
            Input::PointerMove { x, .. } if self.drag.is_some() => self.drag_to(ui, x),
            Input::PointerMove { x, y } => {
                let h = self.hit(x, y);
                Reply::changed(std::mem::replace(&mut self.hover, h) != h)
            }
            // A held tab stays held off the strip: the release ends it.
            Input::PointerLeft if self.drag.is_some() => Reply::Handled,
            Input::PointerLeft => Reply::changed(std::mem::replace(&mut self.hover, Hit::None) != Hit::None),
            // The hover follows the pointer again, which may have been let go off the strip.
            Input::Release { x, y, button: MouseButton::Left } => match self.drag.take() {
                Some(_) => {
                    self.hover = self.hit(x, y);
                    Reply::Redraw
                }
                None => Reply::Ignored,
            },
            Input::Press { x, y, button, clicks, .. } => {
                // A press while a tab is held: the release went elsewhere, and the hold ends.
                self.drag = None;
                let h = self.hit(x, y);
                let before = std::mem::replace(&mut self.pressed, if button == MouseButton::Left { h } else { Hit::None });
                match (button, h) {
                    (_, Hit::None) => Reply::Ignored,
                    (MouseButton::Middle, Hit::Tab(i) | Hit::Close(i)) => Reply::Action(TabsAction::Close(i)),
                    (MouseButton::Right, Hit::Tab(i) | Hit::Close(i)) => Reply::Action(TabsAction::Menu(i, (x as i32, y as i32))),
                    (MouseButton::Left, Hit::Tab(i)) if clicks >= 2 && before == h => Reply::Action(TabsAction::Rename(i)),
                    (MouseButton::Left, Hit::Tab(i)) => {
                        self.active = i;
                        let grab = x - self.tab_rect(i).map_or(x, |r| f64::from(r.x));
                        self.drag = Some(Drag { index: i, from_x: x, x, grab, moving: false, stepped: None });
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

    /// The pointer at `x` with a tab held. Once it went far enough from the press, the tab
    /// takes the place of the furthest neighbour whose middle the pointer crossed; past either
    /// end of overflowing tabs it steps on into those that do not show, one place each
    /// [`DRAG_STEP`] (while the pointer moves), and comes into view at the next draw.
    fn drag_to(&mut self, ui: &mut Ui, x: f64) -> Reply<TabsAction> {
        let Some(mut d) = self.drag else { return Reply::Ignored };
        d.x = x;
        if !d.moving {
            if (x - d.from_x).abs() < f64::from(ui.px(DRAG_START)) {
                self.drag = Some(d);
                return Reply::Handled;
            }
            d.moving = true;
        }
        let (cur, n) = (d.index, self.tabs.len());
        if cur >= n {
            self.drag = None;
            return Reply::Handled;
        }
        let l = &self.laid;
        let mid = |r: &Rect| f64::from(r.x) + f64::from(r.w) / 2.0;
        let right = l.tabs.iter().filter(|(j, r, _)| *j > cur && x > mid(r)).map(|(j, _, _)| *j).max();
        let left = l.tabs.iter().filter(|(j, r, _)| *j < cur && x < mid(r)).map(|(j, _, _)| *j).min();
        let mut to = right.or(left);
        if to.is_none()
            && l.more.is_some()
            && let (Some((_, first, _)), Some((_, last, _))) = (l.tabs.first(), l.tabs.last())
            && d.stepped.is_none_or(|at| ui.now.saturating_duration_since(at) >= DRAG_STEP)
        {
            if x > f64::from(last.right()) && cur + 1 < n {
                to = Some(cur + 1);
            } else if x < f64::from(first.x) && cur > 0 {
                to = Some(cur - 1);
            }
            if to.is_some() {
                d.stepped = Some(ui.now);
            }
        }
        // The pointer is over the held tab wherever it goes.
        let Some(to) = to.filter(|&to| to != cur && to < n) else {
            self.hover = Hit::Tab(cur);
            self.drag = Some(d);
            return Reply::Redraw;
        };
        let tab = self.tabs.remove(cur);
        self.tabs.insert(to, tab);
        self.active = to;
        self.reveal = true;
        self.hover = Hit::Tab(to);
        d.index = to;
        self.drag = Some(d);
        Reply::Action(TabsAction::Move { from: cur, to })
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

/// A tab's name typed in place: a field over the tab, with the name selected. Enter, or a
/// press anywhere off the field, keeps what was typed; Esc keeps the name the tab had. It is a
/// panel over the window, so it has every key while it shows; the caller puts it over the
/// tab each frame ([`NameEdit::place`]), where the strip drew the tab ([`Tabs::tab_rect`]).
pub struct NameEdit {
    field: TextField,
    /// The tab and the strip, as the strip last drew them.
    tab: Rect,
    strip: Rect,
    /// Where the field drew last: the tab, widened on a narrow one.
    rect: Rect,
}

/// What typing a tab's name ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameAction {
    /// Enter, or a press off the field: the name as typed, which may be empty.
    Done(String),
    /// Esc: the tab keeps its name.
    Cancel,
}

/// The field's room inside the tab, logical pixels: across, which puts its text where the tab's
/// name starts, and above and below, where its focus ring goes.
const NAME_INSET: (f32, f32) = (PANE_PAD - TEXT_INSET, 5.0);
/// The narrowest the field gets: over a tab narrower than this it covers its neighbours.
const NAME_MIN_W: f32 = 220.0;

impl NameEdit {
    /// A field holding `name`, all of it selected, so typing replaces it.
    pub fn new(name: &str) -> NameEdit {
        let mut field = TextField::single_line();
        field.set_text(name);
        field.select_all();
        NameEdit { field, tab: Rect::default(), strip: Rect::default(), rect: Rect::default() }
    }

    /// Puts the field over the tab at `tab`, in the strip at `strip`.
    pub fn place(&mut self, tab: Rect, strip: Rect) {
        self.tab = tab;
        self.strip = strip;
        if self.rect.w == 0 {
            self.rect = tab;
        }
    }

    /// The name as typed so far.
    pub fn text(&self) -> String {
        self.field.text()
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<NameAction> {
        // Text the input method is composing takes Enter and Esc itself.
        let composing = self.field.preedit().is_some();
        match input {
            Input::Key(k) if !composing && k.key == Key::Named(NamedKey::Enter) => Reply::Action(NameAction::Done(self.field.text())),
            Input::Key(k) if !composing && k.key == Key::Named(NamedKey::Escape) => Reply::Action(NameAction::Cancel),
            Input::Press { x, y, .. } if !self.rect.contains(*x, *y) => Reply::Action(NameAction::Done(self.field.text())),
            _ => self.field.handle(ui, host, input).forget(),
        }
    }
}

impl Overlay for NameEdit {
    fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.field.set_focused(host, focused);
    }

    /// Draws the field over the tab, on the active tab's surface under the line of its
    /// environment; nothing before it is placed.
    fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect) {
        let t = ui.theme;
        let mut r = self.tab;
        let min = ui.px(NAME_MIN_W).min(self.strip.w);
        if r.w < min {
            r.w = min;
            r.x = r.x.min(self.strip.right() - min).max(self.strip.x);
        }
        self.rect = r;
        let r = r.intersect(&window);
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let was = c.narrow_clip(r);
        let line = ui.px(ACCENT_LINE);
        c.fill(Rect::new(r.x, r.y + line, r.w, r.h - line), t.bg);
        self.field.set_surface(t.bg);
        self.field.draw(c, ui, r.inset(ui.px(NAME_INSET.0), ui.px(NAME_INSET.1)));
        c.set_clip(was);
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
        tabs.handle(&mut ui, &mut host, &Input::Release { x: cx as f64, y: cy as f64, button: MouseButton::Left });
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

    /// A tab dragged across a neighbour's middle takes its place, a step at a time and back;
    /// a press that does not move is only a click, and the release ends the hold.
    #[test]
    fn a_dragged_tab_takes_its_neighbours_place() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut tabs = Tabs::new();
        tabs.set_tabs(["a", "b", "c"].map(Tab::new).to_vec());
        let mut buf = vec![0u32; 800 * 40];
        let r = Rect::new(0, 0, 800, 32);
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        let rect = |tabs: &Tabs, i: usize| tabs.tab_rect(i).expect("shows");
        let at = |x: i32| Input::PointerMove { x: f64::from(x), y: 10.0 };
        let a = rect(&tabs, 0);
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(a.x + 10, 10, MouseButton::Left)), Reply::Action(TabsAction::Select(0)));
        assert!(tabs.holds());
        // Not yet past the start of a drag, nor past b's middle.
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(a.x + 12)), Reply::Handled);
        let b = rect(&tabs, 1);
        // Moving, the tab is drawn under the pointer where it was taken, its place empty.
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(a.x + 50)), Reply::Redraw);
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        let px = |buf: &[u32], x: i32| buf[(28 * 800 + x) as usize];
        assert_eq!(px(&buf, a.x + 5), theme.chrome, "its place");
        assert_eq!(px(&buf, a.right() + 30), theme.bg, "the tab, moved with the pointer");
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(b.x + b.w / 2 - 2)), Reply::Redraw);
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(b.x + b.w / 2 + 2)), Reply::Action(TabsAction::Move { from: 0, to: 1 }));
        assert_eq!(tabs.tabs().iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(tabs.active(), 1, "the dragged tab stays the active one");
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        // Past c and back to the start.
        let c = rect(&tabs, 2);
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(c.right() + 30)), Reply::Action(TabsAction::Move { from: 1, to: 2 }));
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        assert_eq!(tabs.handle(&mut ui, &mut host, &at(0)), Reply::Action(TabsAction::Move { from: 2, to: 0 }));
        assert_eq!(tabs.tabs().iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        // Let go off the strip: nothing is under the pointer there.
        assert_eq!(tabs.handle(&mut ui, &mut host, &Input::PointerLeft), Reply::Handled);
        assert_eq!(tabs.handle(&mut ui, &mut host, &Input::Release { x: 0.0, y: 300.0, button: MouseButton::Left }), Reply::Redraw);
        assert!(!tabs.holds());
        assert_eq!(tabs.hover, Hit::None, "the hover goes with the pointer");
        // A click that does not move moves nothing.
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        let b = rect(&tabs, 1);
        tabs.handle(&mut ui, &mut host, &press(b.x + 10, 10, MouseButton::Left));
        tabs.handle(&mut ui, &mut host, &Input::Release { x: f64::from(b.x + 10), y: 10.0, button: MouseButton::Left });
        assert_eq!(tabs.tabs().iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        // Over a rail the tabs end where it starts, so what is drawn over a tab leaves it.
        tabs.rail = Some(theme.warn);
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        assert_eq!(rect(&tabs, 0).bottom(), r.bottom() - ui.px(ACCENT_LINE));
    }

    /// Held past the end of overflowing tabs, a tab steps on into those that do not show, no
    /// faster than one place each step's time.
    #[test]
    fn a_tab_held_past_the_end_steps_into_the_hidden_ones() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let start = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: start, glide: true };
        let mut tabs = Tabs::new();
        tabs.set_tabs((0..20).map(|i| Tab::new(&format!("Query {i}"))).collect());
        let mut buf = vec![0u32; 800 * 40];
        let r = Rect::new(0, 0, 800, 32);
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        let last = *tabs.laid.tabs.last().expect("some show");
        let (i, t, _) = last;
        tabs.handle(&mut ui, &mut host, &press(t.x + 10, 10, MouseButton::Left));
        let beyond = Input::PointerMove { x: f64::from(r.right() - 2), y: 10.0 };
        assert_eq!(tabs.handle(&mut ui, &mut host, &beyond), Reply::Action(TabsAction::Move { from: i, to: i + 1 }));
        assert_eq!(tabs.handle(&mut ui, &mut host, &beyond), Reply::Redraw, "not again before a step's time");
        ui.now = start + DRAG_STEP;
        assert_eq!(tabs.handle(&mut ui, &mut host, &beyond), Reply::Action(TabsAction::Move { from: i + 1, to: i + 2 }));
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, r);
        assert_eq!(tabs.laid.tabs.last().map(|(j, _, _)| *j), Some(i + 2), "the held tab came into view");
    }

    /// A right click asks for a tab's menu, a double click for its name; neither on the "+".
    #[test]
    fn right_and_double_clicks() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut tabs = Tabs::new();
        tabs.set_tabs(["a", "b"].map(Tab::new).to_vec());
        let mut buf = vec![0u32; 800 * 40];
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, Rect::new(0, 0, 800, 32));
        let b = tabs.tab_rect(1).expect("shows");
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(b.x + 5, 12, MouseButton::Right)), Reply::Action(TabsAction::Menu(1, (b.x + 5, 12))));
        let second = |x: i32| Input::Press { x: f64::from(x), y: 12.0, button: MouseButton::Left, clicks: 2, mods: ModifiersState::empty() };
        let release = |x: i32| Input::Release { x: f64::from(x), y: 12.0, button: MouseButton::Left };
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(b.x + 5, 12, MouseButton::Left)), Reply::Action(TabsAction::Select(1)));
        tabs.handle(&mut ui, &mut host, &release(b.x + 5));
        assert_eq!(tabs.handle(&mut ui, &mut host, &second(b.x + 5)), Reply::Action(TabsAction::Rename(1)));
        assert!(!tabs.holds(), "a double click holds nothing");
        tabs.handle(&mut ui, &mut host, &release(b.x + 5));
        let new = tabs.laid.new;
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(new.x + 5, new.y + 5, MouseButton::Right)), Reply::Handled);
        // Two quick clicks on a close button: the first closes the tab, the second lands on the
        // one that slid under the pointer, and only selects it.
        tabs.set_active(1);
        tabs.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, Rect::new(0, 0, 800, 32));
        let (_, _, close) = tabs.laid.tabs[1];
        let at = close.x + close.w / 2;
        assert_eq!(tabs.handle(&mut ui, &mut host, &press(at, 12, MouseButton::Left)), Reply::Action(TabsAction::Close(1)));
        tabs.handle(&mut ui, &mut host, &release(at));
        let a = tabs.tab_rect(0).expect("shows");
        assert_eq!(tabs.handle(&mut ui, &mut host, &second(a.x + 5)), Reply::Action(TabsAction::Select(0)), "a double click across two tabs");
    }

    /// A badge on a tab that does not fit tints the "+N" that holds it.
    #[test]
    fn a_hidden_badge_tints_the_more_button() {
        let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let chip = lerp(theme.chrome, theme.warn, BADGE_TINT);
        let draw = |marked: usize, ui: &mut Ui| {
            let mut tabs = Tabs::new();
            let mut list: Vec<Tab> = (0..20).map(|i| Tab::new(&format!("Query {i}"))).collect();
            list[marked].badge = Some(("TX".into(), theme.warn));
            tabs.set_tabs(list);
            tabs.set_active(19);
            let mut buf = vec![0u32; 800 * 40];
            tabs.draw(&mut Canvas::new(&mut buf, 800, 40), ui, Rect::new(0, 0, 800, 32));
            let m = tabs.laid.more.expect("a +N button");
            (0..32).any(|y| (m.x..m.right()).any(|x| buf[(y * 800 + x) as usize] == chip))
        };
        assert!(draw(0, &mut ui), "the first tab does not show");
        assert!(!draw(19, &mut ui), "the active tab shows its own");
    }

    /// A badge widens its tab and draws on it, active or not.
    #[test]
    fn a_badge_shows_on_any_tab() {
        let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let plain = Tab { detail: "Shop".into(), ..Tab::new("orders") };
        let marked = Tab { badge: Some(("TX".into(), theme.warn)), ..plain.clone() };
        assert!(Tabs::natural_w(&mut ui, &marked, false) > Tabs::natural_w(&mut ui, &plain, false));
        let draw = |tab: Tab, ui: &mut Ui| {
            let mut tabs = Tabs::new();
            tabs.set_tabs(vec![Tab::new("first"), tab]);
            let mut buf = vec![0u32; 800 * 40];
            tabs.draw(&mut Canvas::new(&mut buf, 800, 40), ui, Rect::new(0, 0, 800, 32));
            buf
        };
        assert!(draw(marked, &mut ui).contains(&theme.warn), "the inactive tab's badge draws in its colour");
    }

    /// The name field keeps what was typed on Enter or a press off it, and nothing on Esc.
    #[test]
    fn a_name_typed_in_place() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let tab = Rect::new(40, 0, 160, 32);
        let mut edit = NameEdit::new("orders");
        edit.place(tab, Rect::new(0, 0, 800, 32));
        edit.handle(&mut ui, &mut host, &Input::typed("M"));
        assert_eq!(edit.text(), "M", "typing replaces the selected name");
        let enter = Input::named(NamedKey::Enter, ModifiersState::empty());
        assert_eq!(edit.handle(&mut ui, &mut host, &enter), Reply::Action(NameAction::Done("M".into())));
        assert_eq!(edit.handle(&mut ui, &mut host, &press(300, 300, MouseButton::Left)), Reply::Action(NameAction::Done("M".into())));
        assert_ne!(
            edit.handle(&mut ui, &mut host, &press(60, 10, MouseButton::Left)),
            Reply::Action(NameAction::Done("M".into())),
            "a press on the field places the caret"
        );
        let esc = Input::named(NamedKey::Escape, ModifiersState::empty());
        assert_eq!(edit.handle(&mut ui, &mut host, &esc), Reply::Action(NameAction::Cancel));
        edit.set_focused(&mut host, true);
        let mut buf = vec![0u32; 800 * 40];
        edit.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, Rect::new(0, 0, 800, 40));
        assert!(buf.contains(&theme.accent), "the focused field's ring draws over the tab");
        // Over a narrow tab at the strip's end the field widens to the left, within the strip.
        edit.place(Rect::new(700, 0, 100, 32), Rect::new(0, 0, 800, 32));
        edit.draw(&mut Canvas::new(&mut buf, 800, 40), &mut ui, Rect::new(0, 0, 800, 40));
        assert_ne!(edit.handle(&mut ui, &mut host, &press(600, 10, MouseButton::Left)), Reply::Action(NameAction::Done("M".into())), "on the field");
        assert_eq!(edit.handle(&mut ui, &mut host, &press(500, 10, MouseButton::Left)), Reply::Action(NameAction::Done("M".into())), "off it");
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
