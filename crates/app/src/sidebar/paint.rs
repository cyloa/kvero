//! How each kind of row of the sidebar's list is drawn, in the rect and light
//! [`Rows::draw_with`](kvero_ui::widgets::list::Rows::draw_with) gives it.

use std::collections::{BTreeSet, HashMap};
use std::time::SystemTime;

use kvero_core::config::Connection;
use kvero_engine::local_connection;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Dir, Icon};
use kvero_ui::metrics::{
    ACCENT_LINE, Bar, CHEVRON_BOX, DOT_SIZE, GAP, ICON_SIZE, INDENT, LABEL_GAP, LINE_GAP, MARK_GAP, PANE_PAD, ROW_RADIUS, SMALL_BUTTON, SMALL_DOT,
};
use kvero_ui::text::Face;
use kvero_ui::widgets::list::RowLit;
use kvero_ui::widgets::{Ui, chip, chip_width, dot};

use super::azure::{AzLook, AzNode, filter_row, told_apart};
use super::{Button, Group, Message, Note, Row, RowButtons, Section, SideContent, ZONE_GAP, coming};
use crate::colors::look;
use crate::fmt::ago;
use crate::pins::{describe, describe_progress, source};
use kvero_ui::widgets::ButtonKind;
use kvero_ui::widgets::buttons::{ButtonLook, ButtonRow, button_width, draw_button};

/// Where a hint starts, logical: in line with the rows around it, the pins' further in.
pub(super) const NOTE_INDENT: f32 = 18.0;
const PINS_NOTE_INDENT: f32 = 39.0;

/// A connection row's two buttons: the room after them at the row's end, between them, and
/// before them for the name.
const BUTTONS_END: f32 = 8.0;
const BUTTONS_GAP: f32 = 2.0;
const BUTTONS_ROOM: f32 = 6.0;

/// The tab's header: its two lines and the room between their parts and between the lines.
const HEADER_LINE: Bar = Bar { least: 14.0, face: Face::Small, pad: 0.0 };
const CONN_LINE: Bar = Bar { least: 16.0, face: Face::Bold, pad: 0.0 };
const HEADER_GAP: f32 = 6.0;

/// A connection's row: the connection, the name it shows (a database under its server shows
/// its own), its dot `indent` in and filled when `live`, its name faint when `greyed`.
pub(super) struct ConnLine<'c> {
    pub conn: &'c Connection,
    pub name: &'c str,
    pub live: bool,
    pub indent: f32,
    pub greyed: bool,
    /// What the right end says in place of the engine; nothing when empty.
    pub engine: Option<&'c str>,
    /// Room left between the name and the right end, for marks.
    pub marks: i32,
    /// How much of the name's start a row beside it has too ([`told_apart`]).
    pub shared: usize,
}

/// What the rows of a frame are drawn from.
pub(super) struct Painter<'a> {
    pub content: SideContent<'a>,
    pub rows: &'a [Row],
    pub folded: &'a BTreeSet<String>,
    /// The rows under the cursor and the pointer: a connection's shows its buttons there.
    pub hot: [Option<usize>; 2],
    /// The sidebar: the tab's zone spans it.
    pub side: Rect,
    pub pointer: (f64, f64),
    pub now: SystemTime,
    /// The buttons drawn, for a press to find.
    pub buttons: &'a mut Vec<RowButtons>,
    /// How each row of the Azure view looks, and which of its headers are open.
    pub azure: &'a HashMap<AzNode, AzLook>,
    pub opened: &'a BTreeSet<String>,
    /// The Azure view's filter, and its header's Refresh and menu as drawn, for a press to
    /// find: while a listing runs Refresh is Stop, and the header says so where it else says how
    /// old what is listed is. With them the button that empties the filter.
    pub filter: &'a str,
    pub refresh: &'a mut Rect,
    pub more: &'a mut Rect,
    pub clear: &'a mut Rect,
    pub listing: bool,
    pub listed_at: Option<SystemTime>,
    /// The list has the keyboard: what is typed goes to the filter.
    pub keys: bool,
    /// The button that stands as a row, as drawn, for a press to find.
    pub button: &'a mut Rect,
}

impl Painter<'_> {
    /// Row `i` in `rr`, lit as `lit` says.
    pub fn row(&mut self, c: &mut Canvas, ui: &mut Ui, i: usize, rr: Rect, lit: RowLit) {
        let t = ui.theme;
        let SideContent { conns, pins, pinning, history, .. } = self.content;
        let rows = self.rows;
        let folded = rows[i].fold_key().is_some_and(|k| self.folded.contains(&k));
        // Text and icons on the cursor's row in the focused pane are brighter.
        let ink = if lit.focused { t.fg } else { t.fg_muted };
        match &rows[i] {
            Row::Section(Section::Azure) => {
                let x = view_header(c, ui, rr, Section::Azure.label(), ink);
                // Refresh and the view's menu at the right; neither before the view is set up.
                (*self.refresh, *self.more) = (Rect::default(), Rect::default());
                if rows.contains(&Row::Button(Button::UseAzureCli)) {
                    return;
                }
                let b = ui.px(SMALL_BUTTON);
                let more = Rect::new(rr.right() - ui.px(BUTTONS_END) - b, rr.y + (rr.h - b) / 2, b, b);
                let refresh = Rect { x: more.x - ui.px(BUTTONS_GAP) - b, ..more };
                let act = if self.listing { Icon::Stop } else { Icon::Refresh };
                for (icon, r) in [(act, refresh), (Icon::More, more)] {
                    if r.contains(self.pointer.0, self.pointer.1) {
                        c.round_rect(r, ROW_RADIUS * ui.scale, t.lift_on(t.chrome));
                    }
                    icons::draw(c, ui, icon, r, t.fg_muted);
                }
                (*self.refresh, *self.more) = (refresh, more);
                // Beside Refresh what it is about: that a listing runs, or how old the last is;
                // left out where the sidebar is too narrow for all of it.
                let said = if self.listing { Some("listing…".to_string()) } else { self.listed_at.map(|at| ago(at, self.now)) };
                if let Some(said) = said {
                    let w = ui.text.measure(&said, Face::Tiny).ceil() as i32;
                    let at = refresh.x - ui.px(BUTTONS_ROOM) - w;
                    if at >= x + ui.px(GAP) {
                        let ink = if self.listing { t.fg_muted } else { t.fg_faint };
                        ui.text.draw(c, (at, ui.text_y(rr, Face::Tiny)), &said, Face::Tiny, ink, w + 1);
                    }
                }
            }
            Row::AzFilter => *self.clear = filter_row(c, ui, rr, self.filter, self.keys, self.pointer),
            Row::Az(row) => self.az_row(c, ui, i, rr, lit, row),
            Row::Section(s) => {
                let count = match s {
                    Section::Connections => conns.len() + 1,
                    Section::Azure | Section::History => history.len(),
                };
                header(
                    c,
                    ui,
                    rr,
                    Header { label: s.label(), folded, count: Some(count), ink, level: Level::Section { rule: *s == Section::History }, icon: None, shared: 0 },
                );
            }
            Row::Group(g) => {
                let (label, count) = match g {
                    Group::Named(g) => (g.as_str(), conns.iter().filter(|c| c.group.as_deref() == Some(g.as_str())).count()),
                    Group::Local => ("Local", 1 + pins.len() + coming(pins, pinning).count()),
                };
                header(c, ui, rr, Header { label, folded, count: Some(count), ink, level: Level::Group, icon: None, shared: 0 });
            }
            Row::Note(n) => {
                // A hint lines up with the names of the rows around it.
                let (text, indent) = match n {
                    Note::NoConnections => ("No connections yet: Ctrl+N", NOTE_INDENT),
                    Note::NoPins => ("Ctrl+Shift+P pins a result here", PINS_NOTE_INDENT),
                    Note::NoHistory => ("Nothing has run here yet", NOTE_INDENT),
                };
                let x = rr.x + ui.px(indent);
                ui.text.draw(c, (x, ui.text_y(rr, Face::Tiny)), text, Face::Tiny, t.fg_faint, rr.right() - ui.px(PANE_PAD) - x);
            }
            Row::Message(m) => {
                // As wide as its height was worked out for, with a scrollbar beside it or not.
                let (x, w) = (rr.x + ui.px(PANE_PAD), message_width(ui, self.side.w));
                let step = ui.line_h(Face::Small) + ui.px(LINE_GAP);
                let text = m.text();
                let ink = if m.is_error() { t.error } else { t.fg_muted };
                for (k, line) in kvero_ui::text::wrap(ui.text, text, Face::Small, w).into_iter().enumerate() {
                    ui.text.draw(c, (x, rr.y + ui.px(GAP) + k as i32 * step), &text[line], Face::Small, ink, w);
                }
            }
            // A button lit by the cursor as a focused button is, and under the pointer as any.
            Row::Button(b) => {
                let h = ButtonRow::<()>::height(ui);
                // The opt-in is what the view is for until it is pressed; the other only helps.
                let kind = if *b == Button::UseAzureCli { ButtonKind::Primary } else { ButtonKind::Normal };
                let w = button_width(ui, b.label(), kind, None, 0.0).min(rr.w - ui.px(2.0 * PANE_PAD));
                let r = Rect::new(rr.x + ui.px(PANE_PAD), rr.y + ui.px(GAP), w, h);
                let hovered = r.contains(self.pointer.0, self.pointer.1);
                *self.button = r;
                draw_button(c, ui, r, b.label(), ButtonLook { kind, hovered, focused: lit.focused, ..ButtonLook::plain(lit.under.unwrap_or(t.chrome)) });
            }
            row @ (Row::Conn { .. } | Row::Local) => self.conn(c, ui, i, rr, lit, row),
            Row::Pin(name) => self.pin(c, ui, rr, name, ink),
            Row::ThisTab => self.this_tab(c, ui, rr),
            Row::History(id) => {
                let Some(e) = history.iter().find(|e| e.run.id == *id) else { return };
                let right = rr.right() - ui.px(PANE_PAD);
                // The dot says how it went: red for a statement that failed.
                let x = dot(c, ui, rr, rr.x + ui.px(PANE_PAD), SMALL_DOT, if e.run.failed { t.error } else { t.fg_faint }, true) + ui.px(GAP);
                let when = ago(e.run.time, self.now);
                let ww = ui.text.measure(&when, Face::Tiny).ceil() as i32;
                ui.text.draw(c, (x, ui.text_y(rr, Face::MonoSmall)), &e.line, Face::MonoSmall, t.fg, right - ww - ui.px(GAP) - x);
                ui.text.draw(c, (right - ww, ui.text_y(rr, Face::Tiny)), &when, Face::Tiny, t.fg_faint, ww + 1);
            }
        }
    }

    /// A connection's row, or Local's: the dot (filled when a tab has a session on it), the
    /// name (bold for this tab's), a tab mark where a tab works on it, and at the right the
    /// engine, or the two buttons on the row under the cursor or the pointer.
    fn conn(&mut self, c: &mut Canvas, ui: &mut Ui, i: usize, rr: Rect, lit: RowLit, row: &Row) {
        let SideContent { conns, live, .. } = self.content;
        let local = local_connection();
        match row {
            Row::Conn { id, grouped } => {
                let Some(conn) = conns.iter().find(|c| c.id == *id) else { return };
                let line = ConnLine {
                    conn,
                    name: &conn.name,
                    live: live.contains(&id.as_str()),
                    indent: if *grouped { PANE_PAD + INDENT } else { PANE_PAD },
                    greyed: false,
                    engine: None,
                    marks: 0,
                    shared: 0,
                };
                self.conn_row(c, ui, (i, rr, lit), line);
            }
            _ => {
                self.conn_row(
                    c,
                    ui,
                    (i, rr, lit),
                    ConnLine { conn: &local, name: &local.name, live: true, indent: PANE_PAD + INDENT, greyed: false, engine: None, marks: 0, shared: 0 },
                );
            }
        }
    }

    /// A connection's row `i` in `rr`, as `line` says. Where the name's room ends, and that of
    /// the line's marks begins.
    pub(super) fn conn_row(&mut self, c: &mut Canvas, ui: &mut Ui, (i, rr, lit): (usize, Rect, RowLit), line: ConnLine) -> i32 {
        let ConnLine { conn, name, live, indent, greyed, engine, marks, shared } = line;
        let t = ui.theme;
        let SideContent { active, elsewhere, .. } = self.content;
        let (id, look) = (conn.id.as_str(), look(t, conn));
        let this_tab = active.is_some_and(|a| a.id == id);
        // The tab mark: bright when this tab works on the connection, faint when another does.
        let mark = if this_tab {
            Some(t.fg)
        } else if elsewhere.contains(&id) {
            Some(t.fg_faint)
        } else {
            None
        };
        let right = rr.right() - ui.px(PANE_PAD);
        let x = dot(c, ui, rr, rr.x + ui.px(indent), DOT_SIZE, look.dot(t.fg_faint), live) + ui.px(MARK_GAP);
        // The right end first: two buttons, or the engine.
        let engine = engine.unwrap_or(look.engine);
        let ew = if engine.is_empty() { 0 } else { ui.text.measure(engine, Face::MonoTiny).ceil() as i32 + ui.px(GAP) };
        let end = if self.hot.contains(&Some(i)) {
            let b = ui.px(SMALL_BUTTON);
            let edge = rr.right() - ui.px(BUTTONS_END);
            let new_tab = Rect::new(edge - b, rr.y + (rr.h - b) / 2, b, b);
            let here = Rect::new(new_tab.x - ui.px(BUTTONS_GAP) - b, new_tab.y, b, b);
            let back = lit.under.unwrap_or(t.chrome);
            for (r, icon) in [(here, Icon::OpenHere), (new_tab, Icon::NewTab)] {
                if r.contains(self.pointer.0, self.pointer.1) {
                    c.round_rect(r, ROW_RADIUS * ui.scale, t.lift_on(back));
                }
                icons::draw(c, ui, icon, r, t.fg);
            }
            self.buttons.push(RowButtons { row: i, here, new_tab });
            here.x - ui.px(BUTTONS_ROOM)
        } else {
            if ew > 0 {
                let w = ew - ui.px(GAP);
                ui.text.draw(c, (right - w, ui.text_y(rr, Face::MonoTiny)), engine, Face::MonoTiny, t.fg_faint, w + 1);
            }
            right - ew
        };
        let end = end - marks;
        let face = if this_tab { Face::Bold } else { Face::Sans };
        let mark_w = if mark.is_some() { ui.px(ICON_SIZE + MARK_GAP) } else { 0 };
        let ink = if greyed { greyed_ink(ui, lit) } else { t.fg };
        // Cut for the room beside the buttons of a lit row: its end is what tells it apart.
        let name = told_apart(ui, name, face, shared, end - mark_w - x);
        let w = ui.text.draw(c, (x, ui.text_y(rr, face)), &name, face, ink, (end - mark_w - x).max(0));
        if let Some(m) = mark {
            icons::draw_in(c, ui, Icon::Tab, rr, x + w + ui.px(MARK_GAP), m);
        }
        end
    }

    /// A pin's row, in two lines a line gap apart: the table and how much of it, then where it
    /// came from.
    fn pin(&mut self, c: &mut Canvas, ui: &mut Ui, rr: Rect, name: &str, ink: u32) {
        let t = ui.theme;
        let SideContent { pins, pinning, .. } = self.content;
        let x = rr.x + ui.px(PANE_PAD + INDENT);
        let right = rr.right() - ui.px(PANE_PAD);
        let lh = ui.line_h(Face::MonoSmall);
        let top = Rect::new(rr.x, rr.y + (rr.h - lh - ui.px(LINE_GAP) - ui.line_h(Face::Tiny)) / 2, rr.w, lh);
        icons::draw_in(c, ui, Icon::Table, top, x, ink);
        let (sec, from) = match pinning.iter().find(|j| j.name.eq_ignore_ascii_case(name)) {
            Some(j) => (describe_progress(j), format!("from {}", j.connection_name)),
            None => match pins.iter().find(|p| p.name == *name) {
                Some(p) => (describe(p, self.now), source(p)),
                None => return,
            },
        };
        let nx = x + ui.px(ICON_SIZE + MARK_GAP);
        let sw = ui.text.measure(&sec, Face::Tiny).ceil() as i32;
        let name_room = (right - sw - ui.px(GAP) - nx).max((right - nx) / 2);
        ui.text.draw(c, (nx, top.y), name, Face::MonoSmall, t.fg, name_room);
        let sx = (right - sw).max(nx + name_room + ui.px(GAP));
        ui.text.draw(c, (sx, ui.text_y(top, Face::Tiny)), &sec, Face::Tiny, t.fg_faint, right - sx);
        ui.text.draw(c, (nx, top.bottom() + ui.px(LINE_GAP)), &from, Face::Tiny, ink, right - nx);
    }

    /// The header of the tab's zone, under a line in the environment's colour: THIS TAB and
    /// the tab's name, then its connection, engine and environment.
    fn this_tab(&mut self, c: &mut Canvas, ui: &mut Ui, rr: Rect) {
        let t = ui.theme;
        let SideContent { active, tab_name, .. } = self.content;
        let look = active.map(|a| look(t, a));
        let env = look.as_ref().and_then(|l| l.colors);
        let zone = zone(ui, self.side, rr);
        if let Some(e) = env {
            c.fill(Rect::new(zone.x, zone.y, zone.w, ui.px(ACCENT_LINE)), e.env);
        }
        let inner = Rect::new(
            zone.x + ui.px(PANE_PAD),
            zone.y + ui.px(ACCENT_LINE) + ui.px(GAP),
            zone.w - ui.px(2.0 * PANE_PAD),
            zone.h - ui.px(ACCENT_LINE) - ui.px(2.0 * GAP),
        );
        // Line 1: the tab mark, THIS TAB and the tab's name.
        let l1 = Rect::new(inner.x, inner.y, inner.w, HEADER_LINE.height(ui));
        let mut x = icons::draw_in(c, ui, Icon::Tab, l1, inner.x, t.fg_muted) + ui.px(MARK_GAP);
        x += ui.text.draw(c, (x, ui.text_y(l1, Face::Caps)), "This tab", Face::Caps, t.fg_muted, inner.right() - x) + ui.px(HEADER_GAP);
        ui.text.draw(c, (x, ui.text_y(l1, Face::Small)), tab_name, Face::Small, t.fg, inner.right() - x);
        // Line 2: the connection, its engine and its environment.
        let l2 = Rect::new(inner.x, l1.bottom() + ui.px(HEADER_GAP), inner.w, CONN_LINE.height(ui));
        let (Some(a), Some(look)) = (active, look) else {
            ui.text.draw(c, (inner.x, ui.text_y(l2, Face::Sans)), "No connection", Face::Sans, t.fg_muted, inner.w);
            return;
        };
        let mut x = dot(c, ui, l2, inner.x, DOT_SIZE, look.dot(t.fg_faint), true) + ui.px(MARK_GAP);
        let chip_w = look.word.map_or(0, |w| chip_width(ui, w, Face::Tiny) + ui.px(HEADER_GAP));
        let ew = ui.text.measure(look.engine, Face::MonoTiny).ceil() as i32;
        let name_room = (inner.right() - chip_w - ew - ui.px(HEADER_GAP) - x).max(0);
        x += ui.text.draw(c, (x, ui.text_y(l2, Face::Bold)), &a.name, Face::Bold, t.fg, name_room) + ui.px(HEADER_GAP);
        ui.text.draw(c, (x, ui.text_y(l2, Face::MonoTiny)), look.engine, Face::MonoTiny, t.fg_faint, (inner.right() - chip_w - x).max(0));
        if let (Some(w), Some(e)) = (look.word, env) {
            chip(c, ui, l2, inner.right() - chip_w + ui.px(HEADER_GAP), w, Face::Tiny, e.tinted());
        }
    }
}

/// How wide a paragraph's lines are in a sidebar `width` wide: inside the pane's padding, in
/// which a scrollbar fits.
fn message_width(ui: &Ui, width: i32) -> i32 {
    (width - ui.px(2.0 * PANE_PAD)).max(1)
}

/// A paragraph's height in a sidebar `width` wide: its lines, and the room above and under
/// them.
pub(super) fn message_height(ui: &mut Ui, m: &Message, width: i32) -> i32 {
    let w = message_width(ui, width);
    let lines = kvero_ui::text::wrap(ui.text, m.text(), Face::Small, w).len().max(1) as i32;
    lines * ui.line_h(Face::Small) + (lines - 1) * ui.px(LINE_GAP) + ui.px(2.0 * GAP)
}

/// A view's header in `r`: its name in small capitals where a section's chevron would be, as a
/// view's header does not fold. Where the name ends.
fn view_header(c: &mut Canvas, ui: &mut Ui, r: Rect, label: &str, ink: u32) -> i32 {
    let x = r.x + ui.px(PANE_PAD);
    x + ui.text.draw(c, (x, ui.text_y(r, Face::Caps)), label, Face::Caps, ink, r.right() - ui.px(PANE_PAD) - x)
}

/// The ink of a row nothing vouches for: faint, and where the row is lit brighter, as faint text
/// does not read on the highlight.
pub(super) fn greyed_ink(ui: &Ui, lit: RowLit) -> u32 {
    if lit.under.is_some() { ui.theme.fg_muted } else { ui.theme.fg_faint }
}

/// The tab's zone, from the row `rr` of its header across the sidebar `side`: the row but the
/// chrome at its top.
pub(super) fn zone(ui: &Ui, side: Rect, rr: Rect) -> Rect {
    Rect::new(side.x, rr.y + ui.px(ZONE_GAP), side.w, rr.h - ui.px(ZONE_GAP))
}

pub(super) enum Level {
    /// A section's header, in small capitals, ruled on top but the first.
    Section { rule: bool },
    /// A group's inside a section, quieter.
    Group,
}

pub(super) struct Header<'s> {
    pub label: &'s str,
    pub folded: bool,
    pub count: Option<usize>,
    pub ink: u32,
    pub level: Level,
    /// An icon before the label: what a row of the Azure view stands for.
    pub icon: Option<Icon>,
    /// How much of the label's start a row beside it has too ([`told_apart`]).
    pub shared: usize,
}

/// A header in `r`: the chevron, pointing down while the header is open and right while it is
/// folded, the label, and the count at the right.
pub(super) fn header(c: &mut Canvas, ui: &mut Ui, r: Rect, h: Header) {
    let t = ui.theme;
    let section = matches!(h.level, Level::Section { .. });
    if let Level::Section { rule: true } = h.level {
        c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
    }
    let x = r.x + ui.px(PANE_PAD);
    let chevron = Icon::Chevron(if h.folded { Dir::Right } else { Dir::Down });
    icons::draw(c, ui, chevron, Rect::new(x, r.y, ui.px(CHEVRON_BOX), r.h), if section { t.fg_muted } else { t.fg_faint });
    let right = r.right() - ui.px(PANE_PAD);
    let nw = match h.count {
        Some(n) => {
            let n = n.to_string();
            let w = ui.text.measure(&n, Face::MonoTiny).ceil() as i32;
            ui.text.draw(c, (right - w, ui.text_y(r, Face::MonoTiny)), &n, Face::MonoTiny, t.fg_faint, w + 1);
            w + ui.px(GAP)
        }
        None => 0,
    };
    // A section's label after the chevron's box as a tree's, a group's quieter one nearer.
    let (mut lx, face) = match section {
        true => (x + ui.px(CHEVRON_BOX + MARK_GAP), Face::Caps),
        false => (x + ui.px(CHEVRON_BOX + LABEL_GAP), Face::Small),
    };
    if let Some(icon) = h.icon {
        lx = icons::draw_in(c, ui, icon, r, lx, h.ink) + ui.px(MARK_GAP);
    }
    let label = told_apart(ui, h.label, face, h.shared, right - nw - lx);
    ui.text.draw(c, (lx, ui.text_y(r, face)), &label, face, h.ink, right - nw - lx);
}
