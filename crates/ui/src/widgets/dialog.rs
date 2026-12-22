//! The parts of a dialog: the header with the title (and a
//! close button), and a message wrapped to the panel's width ([`Body`]). A dialog itself is a
//! [`FormDialog`](super::form_dialog::FormDialog) whose form has buttons and no fields
//! ([`FormDialog::message`](super::form_dialog::FormDialog::message)).
//!
//! A message can hold more than prose ([`Block`]): a fingerprint or a command, each on a line
//! of its own in the monospace face, with a Copy button beside it; the hosts a connection goes
//! through; a listing of SQL; someone else's words. The panel grows wider for code up to a limit.
//! Past that a command wraps in a [`CodeBox`], which scrolls when it is long, so that whoever says
//! yes to it or runs it can read all of it; a fingerprint is cut in the middle on screen, and Copy
//! copies it whole.
//! The Copy buttons are Tab stops before the buttons that answer, and Ctrl+C copies the first
//! code block.

use std::time::Instant;

use super::buttons::{ButtonLook, close_button, draw_button, label_width};
use super::code_box::{CodeBox, code_lines};
use super::{ButtonKind, Host, Ui, chip};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Icon};
use crate::metrics::{
    BLOCK_GAP, CODE_PAD_X, CODE_PAD_Y, CONTROL, CONTROL_RADIUS, DIALOG_HEADER, EDITOR_LINE, GAP, ICON_SIZE, LABEL_GAP, LINE_GAP, PANE_PAD, PANEL_MAX_WIDTH,
    PANEL_PAD, TEXT_INSET, TITLE_GAP,
};
use crate::text::{self, Face, Text};
use crate::theme::Swatch;
use crate::window::Key;

/// Logical size: a hop's chip.
const HOP_H: f32 = 24.0;

/// The most lines of a [`Block::Quote`] that show. With them, the way over the box, a field and
/// the buttons fit a window of the size it opens with.
const QUOTE_LINES: usize = 16;

/// What a Copy button says: before a copy, after it, and when there was no clipboard.
const COPY_LABELS: [&str; 3] = ["Copy", "Copied", "Failed"];

/// A part of a dialog's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Prose, wrapped to the panel's width.
    Text(String),
    /// A command, to type exactly or to let run: all of it in the monospace face, wrapped, and
    /// scrolled when it is long, with a Copy button. Characters that do not show are the
    /// caller's to spell out.
    Code(String),
    /// A key's fingerprint to compare, in a box: a label over it ("Presented now"), a chip after
    /// the label ("changed"), the fingerprint in groups of four characters, and a Copy button
    /// that copies it as it is.
    Fingerprint { label: String, chip: Option<String>, text: String },
    /// The hosts a connection goes through, from this machine on, joined by arrows.
    Hops(Vec<Hop>),
    /// SQL to read before answering, not to copy: monospace lines on the field colour.
    Listing(String),
    /// Words that are not the app's (what a server says), in a box with a label over them that
    /// says whose they are, wrapped. Past [`QUOTE_LINES`] lines the rest is left out, and a line
    /// under them says so: however long they are, what is around the box stays in view.
    Quote { label: String, text: String },
}

/// A host on the way to the database, as [`Block::Hops`] shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    pub host: String,
    /// Under it, in the tiny face ("jump host · asking").
    pub caption: String,
    pub state: HopState,
}

/// What a hop is to the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopState {
    /// This machine, where the way starts.
    Here,
    /// A hop before the one asking, reached already: drawn as this machine is.
    Passed,
    /// The hop asking the question: an accent border on the selection colour.
    Asking,
    /// The hop whose key changed: an error border on the error box.
    Changed,
    /// A hop past the one asking, not reached yet.
    Ahead,
}

/// `fingerprint` as the design shows one: after its `SHA256:` the characters in groups of four,
/// so two can be compared a group at a time. Other forms (MD5's pairs) stay as they are.
pub fn in_groups(fingerprint: &str) -> String {
    let Some(rest) = fingerprint.strip_prefix("SHA256:") else { return fingerprint.to_string() };
    let chars: Vec<char> = rest.chars().collect();
    let groups: Vec<String> = chars.chunks(4).map(|g| g.iter().collect()).collect();
    format!("SHA256:{}", groups.join(" "))
}

/// A message of prose and code blocks, laid out within a panel. It remembers where its Copy
/// buttons were drawn, for clicks.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub blocks: Vec<Block>,
    /// The box of each [`Block::Code`], by the block's index; the other blocks' stay unused.
    boxes: Vec<CodeBox>,
    /// Where the pointer is, for the wheel over a code box.
    pointer: (f64, f64),
    /// Each code block's Copy button as of the last draw, with the block's index.
    copy_rects: Vec<(Rect, usize)>,
    hover: Option<usize>,
    /// The block whose Copy button has the keyboard focus.
    pub focus: Option<usize>,
    /// The block copied last, whose button says so, and whether that failed (no clipboard
    /// tool): the button says that instead.
    copied: Option<usize>,
    failed: bool,
}

impl Body {
    pub fn new(blocks: Vec<Block>) -> Body {
        Body { blocks, ..Body::default() }
    }

    /// Prose alone; nothing for an empty text.
    pub fn text(s: &str) -> Body {
        Body::new(if s.is_empty() { Vec::new() } else { vec![Block::Text(s.to_string())] })
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The indexes of the blocks with a Copy button (commands and fingerprints), in order.
    pub fn codes(&self) -> Vec<usize> {
        self.blocks.iter().enumerate().filter(|(_, b)| matches!(b, Block::Code(_) | Block::Fingerprint { .. })).map(|(i, _)| i).collect()
    }

    /// The text of block `i`: what it says, or for a fingerprint what Copy copies. None for
    /// the hops.
    pub fn block_text(&self, i: usize) -> Option<&str> {
        match self.blocks.get(i)? {
            Block::Text(s) | Block::Code(s) | Block::Listing(s) | Block::Fingerprint { text: s, .. } | Block::Quote { text: s, .. } => Some(s),
            Block::Hops(_) => None,
        }
    }

    fn text_of(b: &Block) -> String {
        match b {
            Block::Text(s) | Block::Code(s) | Block::Listing(s) => s.clone(),
            Block::Fingerprint { label, text, .. } | Block::Quote { label, text } => format!("{label}: {text}"),
            Block::Hops(hops) => hops.iter().map(|h| h.host.as_str()).collect::<Vec<_>>().join(" → "),
        }
    }

    /// What Copy puts on the clipboard for block `i`.
    fn copy_text(&self, i: usize) -> Option<&str> {
        match self.blocks.get(i)? {
            Block::Code(s) | Block::Fingerprint { text: s, .. } => Some(s),
            _ => None,
        }
    }

    /// The prose and code of the body as one text, for tests and for reading it out.
    pub fn plain(&self) -> String {
        self.blocks.iter().map(Self::text_of).collect::<Vec<_>>().join("\n")
    }

    fn copy_width(ui: &mut Ui) -> i32 {
        // As wide as its widest label, so the button keeps its size when its label changes;
        // with only the room a button's label keeps from its ends, less than a footer's
        // buttons have, as it sits beside a line.
        let widest = COPY_LABELS.iter().map(|l| label_width(ui, l, ButtonKind::Normal, None)).max().unwrap_or(0);
        widest + ui.px(2.0 * TEXT_INSET)
    }

    /// The text width the code blocks would like, each whole on its line with its button.
    pub fn wanted_width(&self, ui: &mut Ui) -> i32 {
        let copy = Self::copy_width(ui);
        let widest = |ui: &mut Ui, s: &str| s.lines().map(|l| ui.text.measure(l, Face::Mono).ceil() as i32).max().unwrap_or(0) + 2 * ui.px(CODE_PAD_X);
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Code(s) => Some(widest(ui, s) + ui.px(GAP) + copy),
                Block::Fingerprint { text, .. } => Some(ui.text.measure(&in_groups(text), Face::Mono).ceil() as i32 + 2 * ui.px(PANE_PAD) + ui.px(GAP) + copy),
                Block::Listing(s) => Some(widest(ui, s)),
                Block::Text(_) | Block::Hops(_) | Block::Quote { .. } => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// The logical width a panel of `text_w` logical text width plus `pad` on each side wants
    /// for this body, between `min` and the widest a panel gets.
    pub fn panel_width(&self, ui: &mut Ui, min: f32, pad: i32) -> i32 {
        let want = self.wanted_width(ui) + 2 * pad;
        want.clamp(ui.px(min), ui.px(PANEL_MAX_WIDTH).max(ui.px(min)))
    }

    /// Lays the blocks out from (x, y), `w` wide, drawing them when there is a canvas; the
    /// height they take. Measuring and drawing are this one walk, so they cannot disagree.
    pub fn lay(&mut self, mut c: Option<&mut Canvas>, ui: &mut Ui, (x, y0): (i32, i32), w: i32) -> i32 {
        let t = ui.theme;
        let lh = ui.line_h(Face::Sans);
        let copy_w = Self::copy_width(ui);
        let bh = ui.px(CONTROL.least);
        let mut y = y0;
        if c.is_some() {
            self.copy_rects.clear();
        }
        self.boxes.resize_with(self.blocks.len(), CodeBox::default);
        for (i, b) in self.blocks.iter().enumerate() {
            if i > 0 {
                y += ui.px(BLOCK_GAP);
            }
            let [copy, copied, failed] = COPY_LABELS;
            let label = if self.copied != Some(i) {
                copy
            } else if self.failed {
                failed
            } else {
                copied
            };
            let look = ButtonLook { hovered: self.hover == Some(i), focused: self.focus == Some(i), ..ButtonLook::plain(t.raised) };
            match b {
                Block::Text(s) => {
                    for l in wrap(ui.text, s, Face::Sans, w) {
                        if let Some(c) = c.as_deref_mut() {
                            ui.text.draw(c, (x, y), &l, Face::Sans, t.fg, w);
                        }
                        y += lh + ui.px(LINE_GAP);
                    }
                    y -= ui.px(LINE_GAP);
                }
                Block::Code(s) => {
                    let lines = code_lines(s, &[], |_| Vec::new());
                    let box_w = (w - copy_w - ui.px(GAP)).max(0);
                    y += match c.as_deref_mut() {
                        Some(c) => {
                            let h = self.boxes[i].draw(c, ui, (x, y, box_w), &lines);
                            // Beside the first row, however many there are.
                            let row_h = EDITOR_LINE.height(ui) + 2 * ui.px(CODE_PAD_Y);
                            let br = Rect::new(x + box_w + ui.px(GAP), y + (row_h - bh) / 2, copy_w, bh);
                            draw_button(c, ui, br, label, look);
                            self.copy_rects.push((br, i));
                            h
                        }
                        None => self.boxes[i].height(ui, box_w, &lines),
                    };
                }
                Block::Fingerprint { label: what, chip: mark, text } => {
                    let pad = ui.px(PANE_PAD);
                    let small = ui.line_h(Face::Small);
                    let box_h = 2 * pad + small + ui.px(LABEL_GAP) + bh;
                    if let Some(c) = c.as_deref_mut() {
                        let r = Rect::new(x, y, w, box_h);
                        c.round_rect(r, CONTROL_RADIUS * ui.scale, t.field);
                        let head = Rect::new(r.x + pad, r.y + pad, r.w - 2 * pad, small);
                        let lw = ui.text.draw(c, (head.x, head.y), what, Face::Small, t.fg_muted, head.w);
                        if let Some(m) = mark {
                            chip(c, ui, head, head.x + lw + ui.px(GAP), m, Face::Tiny, Swatch { fill: t.error_chip, fg: t.error });
                        }
                        let row = Rect::new(head.x, head.bottom() + ui.px(LABEL_GAP), head.w, bh);
                        let br = Rect::new(row.right() - copy_w, row.y, copy_w, bh);
                        let room = br.x - ui.px(GAP) - row.x;
                        let grouped = in_groups(text);
                        let shown = ui.text.fit_middle(&grouped, Face::Mono, room).into_owned();
                        ui.text.draw(c, (row.x, ui.text_y(row, Face::Mono)), &shown, Face::Mono, t.fg, room + 1);
                        draw_button(c, ui, br, label, look);
                        self.copy_rects.push((br, i));
                    }
                    y += box_h;
                }
                Block::Hops(hops) => {
                    let places = hop_places(ui, w, hops);
                    let rows = places.last().map_or(1, |p| p.row + 1) as i32;
                    if let Some(c) = c.as_deref_mut() {
                        draw_hops(c, ui, (x, y, w), hops, &places);
                    }
                    y += rows * hop_row_h(ui) + (rows - 1) * ui.px(GAP);
                }
                Block::Listing(s) => {
                    let pitch = ui.line_h(Face::Mono) + ui.px(LINE_GAP);
                    let lines: Vec<&str> = s.lines().collect();
                    let box_h = lines.len().max(1) as i32 * pitch + 2 * ui.px(CODE_PAD_Y);
                    if let Some(c) = c.as_deref_mut() {
                        let r = Rect::new(x, y, w, box_h);
                        c.round_rect(r, CONTROL_RADIUS * ui.scale, t.field);
                        let room = w - 2 * ui.px(CODE_PAD_X);
                        // Half the line gap lower, so the lines sit in the middle of the box.
                        let mut ly = y + ui.px(CODE_PAD_Y) + ui.px(LINE_GAP / 2.0);
                        for l in &lines {
                            ui.text.draw(c, (x + ui.px(CODE_PAD_X), ly), l, Face::Mono, t.fg, room);
                            ly += pitch;
                        }
                    }
                    y += box_h;
                }
                Block::Quote { label: whose, text } => {
                    let pad = ui.px(PANE_PAD);
                    let small = ui.line_h(Face::Small);
                    let room = (w - 2 * pad).max(1);
                    let pitch = lh + ui.px(LINE_GAP);
                    let lines = wrap(ui.text, text, Face::Sans, room);
                    let shown = lines.len().min(QUOTE_LINES);
                    let cut = lines.len() > shown;
                    let text_h = shown as i32 * pitch - ui.px(LINE_GAP) + if cut { ui.px(LABEL_GAP) + small } else { 0 };
                    let box_h = 2 * pad + small + ui.px(LABEL_GAP) + text_h;
                    if let Some(c) = c.as_deref_mut() {
                        c.round_rect(Rect::new(x, y, w, box_h), CONTROL_RADIUS * ui.scale, t.field);
                        let lx = x + pad;
                        let mut ly = y + pad;
                        ui.text.draw(c, (lx, ly), whose, Face::Small, t.fg_muted, room);
                        ly += small + ui.px(LABEL_GAP);
                        for l in &lines[..shown] {
                            ui.text.draw(c, (lx, ly), l, Face::Sans, t.fg, room);
                            ly += pitch;
                        }
                        if cut {
                            let rest = format!("The text goes on: only its first {QUOTE_LINES} lines are shown.");
                            ui.text.draw(c, (lx, ly - ui.px(LINE_GAP) + ui.px(LABEL_GAP)), &rest, Face::Small, t.fg_muted, room);
                        }
                    }
                    y += box_h;
                }
            }
        }
        y - y0
    }

    /// Puts block `i` on the clipboard; its button says whether that worked. Whether there is
    /// such a block.
    pub fn copy(&mut self, host: &mut dyn Host, i: usize) -> bool {
        let Some(s) = self.copy_text(i).map(str::to_string) else { return false };
        self.failed = host.copy_text(&s).is_err();
        self.copied = Some(i);
        true
    }

    /// A press at (x, y): a Copy button copies its block. Whether one was hit.
    pub fn press(&mut self, host: &mut dyn Host, x: f64, y: f64) -> bool {
        match self.copy_rects.iter().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i) {
            Some(i) => self.copy(host, i),
            None => false,
        }
    }

    /// Up or Down (`down`): the first command that has rows further that way goes one on.
    /// Whether one did.
    pub fn step(&mut self, down: bool, now: Instant) -> bool {
        self.boxes.iter_mut().any(|b| b.step(down, now))
    }

    /// The wheel, in lines: whether the command under the pointer scrolled.
    pub fn wheel(&mut self, dy: f32, now: Instant) -> bool {
        self.boxes.iter_mut().any(|b| b.wheel(self.pointer, dy, now))
    }

    /// A touchpad, in pixels: as [`Body::wheel`].
    pub fn wheel_pixels(&mut self, ui: &Ui, dy: f64) -> bool {
        self.boxes.iter_mut().any(|b| b.wheel_pixels(ui, self.pointer, dy))
    }

    /// The first row of block `i`, a command, that shows and how many it makes, for tests.
    pub fn code_rows(&self, i: usize) -> Option<(usize, usize)> {
        matches!(self.blocks.get(i)?, Block::Code(_)).then(|| self.boxes.get(i).map(CodeBox::rows))?
    }

    /// The pointer moved; whether a Copy button's hover changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        self.pointer = (x, y);
        let h = self.copy_rects.iter().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Ctrl+C: the first code block goes on the clipboard. Whether there was one.
    pub fn copy_first(&mut self, host: &mut dyn Host) -> bool {
        match self.codes().first() {
            Some(&i) => self.copy(host, i),
            None => false,
        }
    }

    /// Each code block's Copy button as of the last draw, with the block's index: for tests.
    pub fn copy_buttons(&self) -> &[(Rect, usize)] {
        &self.copy_rects
    }
}

/// The height of one row of hops: a chip and its caption under it.
fn hop_row_h(ui: &Ui) -> i32 {
    ui.px(HOP_H) + ui.px(LABEL_GAP) + ui.line_h(Face::Tiny)
}

/// Where a hop goes, from the left of the block and its row: the arrow before it (none for
/// the first), its chip and how wide the chip is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HopPlace {
    row: usize,
    arrow: Option<i32>,
    x: i32,
    chip_w: i32,
}

/// Lays the hops out `w` wide, one after the other with an arrow between: each takes the room
/// of its chip or of its caption, whichever is wider. A hop that does not fit after the one
/// before starts the next row, after an arrow at its start, so that a long jump chain shows
/// every host whole instead of losing the ones at the end. A chip wider than a row is cut.
fn hop_places(ui: &mut Ui, w: i32, hops: &[Hop]) -> Vec<HopPlace> {
    let (pad, gap) = (ui.px(TEXT_INSET), ui.px(GAP));
    let aw = ui.text.measure("→", Face::MonoSmall).ceil() as i32;
    let mut places = Vec::with_capacity(hops.len());
    let (mut row, mut at) = (0, 0);
    for (k, hop) in hops.iter().enumerate() {
        let chip_w = ui.text.measure(&hop.host, Face::MonoSmall).ceil() as i32 + 2 * pad;
        let room = chip_w.max(ui.text.measure(&hop.caption, Face::Tiny).ceil() as i32);
        let (arrow, x) = if k == 0 {
            (None, 0)
        } else if at + gap + aw + gap + room <= w {
            (Some(at + gap), at + gap + aw + gap)
        } else {
            row += 1;
            (Some(0), aw + gap)
        };
        places.push(HopPlace { row, arrow, x, chip_w: chip_w.min(w - x).max(0) });
        at = x + room;
    }
    places
}

/// Draws the hops from (x, y), `w` wide, where [`hop_places`] put them: each host as a chip in
/// the small monospace face with its caption under it, joined by arrows in `fg_faint`.
fn draw_hops(c: &mut Canvas, ui: &mut Ui, (x, y, w): (i32, i32, i32), hops: &[Hop], places: &[HopPlace]) {
    let t = ui.theme;
    let chip_h = ui.px(HOP_H);
    let pad = ui.px(TEXT_INSET);
    let pitch = hop_row_h(ui) + ui.px(GAP);
    for (hop, p) in hops.iter().zip(places) {
        let top = y + p.row as i32 * pitch;
        if let Some(ax) = p.arrow {
            let aw = ui.text.measure("→", Face::MonoSmall).ceil() as i32;
            let r = Rect::new(x + ax, top, aw, chip_h);
            ui.text.draw(c, (r.x, ui.text_y(r, Face::MonoSmall)), "→", Face::MonoSmall, t.fg_faint, aw + 1);
        }
        let (edge, fill, fg, caption) = match hop.state {
            HopState::Here | HopState::Passed => (t.line_strong, Some(t.field), t.fg_muted, t.fg_faint),
            HopState::Asking => (t.accent, Some(t.sel), t.fg, t.accent_text),
            HopState::Changed => (t.error_border, Some(t.error_box), t.fg, t.error),
            HopState::Ahead => (t.line, None, t.fg_faint, t.fg_faint),
        };
        let r = Rect::new(x + p.x, top, p.chip_w, chip_h);
        let rad = CONTROL_RADIUS * ui.scale;
        c.round_rect(r, rad, edge);
        c.round_rect(r.inset(1, 1), rad - 1.0, fill.unwrap_or(t.raised));
        ui.text.draw(c, (r.x + pad, ui.text_y(r, Face::MonoSmall)), &hop.host, Face::MonoSmall, fg, p.chip_w - 2 * pad);
        ui.text.draw(c, (r.x, r.bottom() + ui.px(LABEL_GAP)), &hop.caption, Face::Tiny, caption, w - p.x);
    }
}

/// Whether `k` is Ctrl+C.
pub fn is_copy_key(k: &super::KeyInput) -> bool {
    k.mods.control_key() && !k.mods.alt_key() && matches!(&k.key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
}

/// The header of a dialog: the title in the title face (wrapped when it is long), the
/// subtitle after it in the small face, the error icon before it on a danger dialog, and the
/// close button at the right; a rule under it. It remembers where its close button was drawn.
#[derive(Clone, Debug, Default)]
pub struct Header {
    close: Rect,
    hover: bool,
}

impl Header {
    /// The room the title has in a panel `w` wide.
    fn title_w(ui: &Ui, w: i32, danger: bool) -> i32 {
        let icon = if danger { ui.px(ICON_SIZE) + ui.px(TITLE_GAP) } else { 0 };
        (w - ui.px(PANEL_PAD) - icon - ui.px(PANE_PAD) - ui.px(CONTROL.least) - ui.px(GAP)).max(ui.px(60.0))
    }

    /// The header's height for `title` in a panel `w` wide: 48, or more for a long title.
    pub fn height(ui: &mut Ui, title: &str, w: i32, danger: bool) -> i32 {
        let lines = wrap(ui.text, title, Face::Title, Self::title_w(ui, w, danger)).len().max(1) as i32;
        ui.px(DIALOG_HEADER).max(lines * ui.line_h(Face::Title) + 2 * ui.px(PANE_PAD))
    }

    /// Draws the header at the top of panel `p`; its height.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, p: Rect, title: &str, subtitle: &str, danger: bool) -> i32 {
        let t = ui.theme;
        let h = Self::height(ui, title, p.w, danger);
        let tw = Self::title_w(ui, p.w, danger);
        let lines = wrap(ui.text, title, Face::Title, tw);
        let lh = ui.line_h(Face::Title);
        let mut x = p.x + ui.px(PANEL_PAD);
        let mut y = p.y + (h - lines.len().max(1) as i32 * lh) / 2;
        if danger {
            let s = icons::side(ui);
            icons::draw(c, ui, Icon::Error, Rect::new(x, y, s, lh), t.error);
            x += s + ui.px(TITLE_GAP);
        }
        for (k, l) in lines.iter().enumerate() {
            let drawn = ui.text.draw(c, (x, y), l, Face::Title, t.fg, tw);
            if k + 1 == lines.len() && !subtitle.is_empty() {
                let sx = x + drawn + ui.px(TITLE_GAP);
                let sy = y + ui.text.metrics(Face::Title).ascent - ui.text.metrics(Face::Small).ascent;
                ui.text.draw(c, (sx, sy), subtitle, Face::Small, t.fg_muted, (x + tw - sx).max(0));
            }
            y += lh;
        }
        // The close button is a control's height square.
        let b = ui.px(CONTROL.least);
        self.close = Rect::new(p.right() - ui.px(PANE_PAD) - b, p.y + (h - b) / 2, b, b);
        close_button(c, ui, self.close, self.hover);
        c.fill(Rect::new(p.x + 1, p.y + h - 1, p.w - 2, 1), t.line);
        h
    }

    /// Whether (x, y) is on the close button.
    pub fn on_close(&self, x: f64, y: f64) -> bool {
        self.close.contains(x, y)
    }

    /// The close button as of the last draw, for tests.
    pub fn close_rect(&self) -> Rect {
        self.close
    }

    /// The pointer moved; whether the close button's hover changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.close.contains(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }
}

/// `s` broken into lines that fit `max_w`: at spaces, and inside words too long for a line.
/// Line breaks in `s` are kept. The lines [`text::wrap`] gives, as text.
pub fn wrap(text: &mut Text, s: &str, face: Face, max_w: i32) -> Vec<String> {
    text::wrap(text, s, face, max_w).into_iter().map(|r| s[r].to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use std::time::Instant;

    /// A Copy button keeps one width whatever it says, and that width holds each of its
    /// labels whole, after a copy too.
    #[test]
    fn copy_buttons_hold_every_label() {
        let theme = Theme::default();
        for scale in [1.0, 2.0] {
            let Some(mut text) = Text::for_test(14.0 * scale) else { return };
            let mut ui = Ui { text: &mut text, theme: &theme, scale, now: Instant::now(), glide: false };
            let mut body = Body::new(vec![Block::Code("ssh-keygen -R jump.acme.example".into())]);
            let mut buf = vec![0u32; 1200 * 200];
            let mut c = Canvas::new(&mut buf, 1200, 200);
            body.lay(Some(&mut c), &mut ui, (10, 10), 1000);
            let w = body.copy_rects[0].0.w;
            for (copied, failed, label) in [(None, false, "Copy"), (Some(0), false, "Copied"), (Some(0), true, "Failed")] {
                (body.copied, body.failed) = (copied, failed);
                body.lay(Some(&mut c), &mut ui, (10, 10), 1000);
                assert_eq!(body.copy_rects[0].0.w, w, "{label} at {scale}x");
                let need = ui.text.measure(label, Face::Sans).ceil() as i32;
                assert!(need <= w - ui.px(2.0 * TEXT_INSET), "{label:?} at {scale}x: {need} px in a button {w} wide");
            }
        }
    }

    /// The box of someone else's words is as tall as its text, up to a number of lines; past
    /// them it stays that tall, whatever comes, with the line that says so.
    #[test]
    fn a_quote_is_only_so_tall() {
        let theme = Theme::default();
        let Some(mut text) = Text::for_test(14.0) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut height = |n: usize| {
            let text = vec!["one more line"; n].join("\n");
            Body::new(vec![Block::Quote { label: "The server says".into(), text }]).lay(None, &mut ui, (0, 0), 400)
        };
        let line = height(3) - height(2);
        assert_eq!(height(QUOTE_LINES) - height(1), (QUOTE_LINES as i32 - 1) * line);
        let most = height(QUOTE_LINES + 1);
        assert!(most > height(QUOTE_LINES) && most < height(QUOTE_LINES) + 2 * line);
        assert_eq!(height(500), most);
    }

    /// Long words are cut, lines fit, line breaks stay.
    #[test]
    fn wrapping() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let lines = wrap(&mut text, "The host key for jump.acme.example is SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM\nAccept it?", Face::Sans, 200);
        assert!(lines.len() >= 4, "{lines:?}");
        for l in &lines {
            assert!(text.measure(l, Face::Sans) <= 200.01, "{l}");
        }
        assert_eq!(lines.last().unwrap(), "Accept it?");
        let src = "The host key for jump.acme.example is SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM\nAccept it?";
        assert_eq!(lines.concat().replace(' ', ""), src.replace([' ', '\n'], ""), "nothing lost");
    }

    /// A word of 8 KB (a JSON notice without spaces) is shaped once and cut at its advances, a
    /// few shapes a line rather than a search over the whole word for each line; every line
    /// fits, and right-to-left text cuts too.
    #[test]
    fn long_words_are_cut_in_one_pass() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let word: String = (0..500).map(|i| format!("{{\"id\":{i},\"ok\":true}}")).collect();
        assert!(word.len() > 8000);
        let before = text.shapes();
        let lines = wrap(&mut text, &format!("notice: {word} end"), Face::Sans, 300);
        let shapes = text.shapes() - before;
        assert!(shapes <= 4 * lines.len() as u64 + 8, "{shapes} shapes for {} lines", lines.len());
        for l in &lines {
            assert!(text.measure(l, Face::Sans) <= 300.01, "{l}");
        }
        assert_eq!(lines.concat().replace(' ', ""), format!("notice:{word}end"), "nothing lost");
        let arabic = "مرحبا".repeat(80);
        let lines = wrap(&mut text, &arabic, Face::Sans, 120);
        assert!(lines.len() > 1 && lines.iter().all(|l| text.measure(l, Face::Sans) <= 120.01));
        assert_eq!(lines.concat(), arabic);
    }

    /// Hops that fit on one row stay on it; a chain too long for the width goes on in a
    /// second row, after an arrow at its start, every host whole, and the block grows by
    /// that row. Before, the hosts at the end were cut off or left out.
    #[test]
    fn a_long_chain_of_hops_wraps() {
        let theme = Theme::default();
        let Some(mut text) = Text::for_test(14.0) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let hop = |host: &str, caption: &str| Hop { host: host.into(), caption: caption.into(), state: HopState::Ahead };
        let short = vec![hop("you", "this machine"), hop("jump", "jump host · asking")];
        let long = vec![
            hop("you", "this machine"),
            hop("bastion.acme.example:2222", "jump host"),
            hop("jump.acme.internal", "jump host"),
            hop("db1.acme.internal", "SSH host · new key"),
            hop("127.0.0.1:5432", "ACME ERP prod"),
        ];
        let w = 540;
        let places = hop_places(&mut ui, w, &short);
        assert!(places.iter().all(|p| p.row == 0));
        let places = hop_places(&mut ui, w, &long);
        assert!(places.last().unwrap().row >= 1, "{places:?}");
        for (h, p) in long.iter().zip(&places) {
            let whole = ui.text.measure(&h.host, Face::MonoSmall).ceil() as i32 + 2 * ui.px(TEXT_INSET);
            assert_eq!(p.chip_w, whole, "{} is whole", h.host);
            assert!(p.x + p.chip_w <= w, "{} fits", h.host);
        }
        let first_of_row: Vec<_> = places.windows(2).filter(|p| p[1].row > p[0].row).map(|p| p[1]).collect();
        assert!(first_of_row.iter().all(|p| p.arrow == Some(0)), "a row after the first starts with an arrow");

        let height = |blocks: Vec<Hop>, ui: &mut Ui| Body::new(vec![Block::Hops(blocks)]).lay(None, ui, (0, 0), w);
        let one = height(short, &mut ui);
        let rows = places.last().unwrap().row as i32 + 1;
        assert_eq!(height(long, &mut ui), rows * one + (rows - 1) * ui.px(GAP));
    }

    /// A fingerprint shows in groups of four after its `SHA256:`.
    #[test]
    fn fingerprints_in_groups() {
        assert_eq!(in_groups("SHA256:p2QAMXNIC1TJ"), "SHA256:p2QA MXNI C1TJ");
        assert_eq!(in_groups("SHA256:abcde"), "SHA256:abcd e");
        assert_eq!(in_groups("MD5:aa:bb"), "MD5:aa:bb");
    }
}
