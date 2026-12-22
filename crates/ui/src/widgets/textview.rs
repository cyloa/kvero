//! A read-only text view: blocks of text, one after the other (the messages of a run, the lines
//! of a value), each wrapped to the view's width ([`crate::text::wrap`]) and scrolled on a
//! [`ScrollView`]. The text is selected with the mouse (Shift extends), across blocks; Ctrl+A
//! selects all of it and Ctrl+C copies the selection, or without one what the source says is
//! all of it ([`TextSource::all_text`]), and says whether the clipboard took it
//! ([`TextAction::Copied`]): the view has nowhere to show that, the caller does.
//!
//! The keys scroll: Up and Down a line, Page Up and Page Down (and Space) a page, Home and End
//! to the ends; so does the wheel, three lines a notch. While the button is held, a selection
//! that leaves the view scrolls it a line at a time.
//!
//! A block is wrapped when it comes near the view, and its lines are kept while it stays near;
//! one never shown is counted by an estimate of its lines. For every block the view keeps only
//! how many lines it takes, so a view of millions of blocks (the lines of a long value) costs
//! the few on screen and four bytes a block. Wrapping shapes the whole block, so a source with
//! long lines gives them as several blocks, each saying it goes on with the line before
//! ([`TextSource::continues`]). Positions in the text are a block and a byte in it ([`Spot`]).

use super::scroll::ScrollView;
use super::{Host, Input, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::metrics::SMALL_DOT;
use crate::text::{self, Face, Run, Span, Text};
use crate::theme::Theme;
use crate::window::{Key, MouseButton, NamedKey};
use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Instant;

/// The text a view shows, a block at a time.
pub trait TextSource {
    fn blocks(&self) -> usize;
    /// Block `i`'s text; line breaks in it are kept.
    fn block(&self, i: usize) -> &str;
    /// The colour block `i` is drawn in.
    fn color(&self, _i: usize, theme: &Theme) -> u32 {
        theme.fg
    }
    /// A dot before block `i`'s first line, in this colour: a warning or an error.
    fn mark(&self, _i: usize, _theme: &Theme) -> Option<u32> {
        None
    }
    /// The colour of byte `byte` of block `i` where it is not the block's colour.
    fn color_at(&self, _i: usize, _byte: usize, _theme: &Theme) -> Option<u32> {
        None
    }
    /// The stretches of block `i` set in bold, in order: its heading line, the marks under an
    /// error. A line wholly in bold is shaped in the bold face, a line partly in bold in spans.
    fn bold(&self, _i: usize) -> &[Range<usize>] {
        &[]
    }
    /// The number shown in the left margin before block `i`'s first line, small and faint: a
    /// value's lines in the cell viewer. `None` (the default) shows none.
    fn number(&self, _i: usize) -> Option<usize> {
        None
    }
    /// Whether block `i` goes on with the line of the block before it, as a piece of a long
    /// line: no gap comes between them, and a copied selection joins them without a break.
    fn continues(&self, _i: usize) -> bool {
        false
    }
    /// How many characters block `i` holds, where the source knows without counting them and
    /// the block is one line: the view estimates the lines of a block it has not wrapped from
    /// it, for every block when the text or its width is new. `None` (the default) counts them.
    fn chars(&self, _i: usize) -> Option<usize> {
        None
    }
    /// What Ctrl+C copies with nothing selected: all the text, a block a line; `None` for
    /// nothing to copy.
    fn all_text(&self) -> Option<String> {
        let n = self.blocks();
        (n > 0).then(|| (0..n).map(|i| self.block(i)).collect::<Vec<_>>().join("\n"))
    }
}

/// A place in the text: a block and a byte in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Spot {
    pub block: usize,
    pub index: usize,
}

impl Spot {
    pub const fn new(block: usize, index: usize) -> Spot {
        Spot { block, index }
    }
}

/// What a text view tells its caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextAction {
    /// Ctrl+C put text on the clipboard, or could not, and why: for the caller to say.
    Copied(Result<(), String>),
}

/// Logical sizes: the least width the text wraps to, how much taller than its text a line is
/// at least, and in the left margin, where a block's number ends and where its dot starts, both
/// short of the text.
const MIN_WIDTH: f32 = 40.0;
const LINE_PAD: f32 = 2.0;
const NUMBER_END: f32 = 10.0;
const DOT_X: f32 = 14.0;

/// A line laid out at the last draw: where it starts down the content, its block and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    y: i64,
    block: usize,
    range: Range<usize>,
}

/// How the view sets its text (see [`TextView::new`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextLook {
    pub face: Face,
    /// Logical pixels between the view's edges and the text: left, top, right, bottom. A dot
    /// before a block sits in the left margin.
    pub margins: [f32; 4],
    /// Logical pixels between two blocks.
    pub gap: f32,
    /// The least height of a line, in logical pixels; `0.0` for the text's own.
    pub line_h: f32,
}

pub struct TextView {
    look: TextLook,
    scroll: ScrollView,
    /// The lines of the blocks near the view at the last draw, as byte ranges, by block.
    wrapped: BTreeMap<usize, Vec<Range<usize>>>,
    /// How many lines each block takes: as wrapped, once it has been, else an estimate; 0 for
    /// a block not counted yet.
    rows: Vec<u32>,
    /// The text width and the fonts and sizes ([`crate::text::Text::generation`]) the lines and
    /// estimates are for.
    wrapped_for: Option<(i32, u64)>,
    /// The lines on screen at the last draw, for the pointer.
    drawn: Vec<Line>,
    /// The text's left edge and the height of a line, as of the last draw.
    text_x: i32,
    row_h: i32,
    anchor: Spot,
    caret: Spot,
    /// The button went down in the text: moving the pointer selects.
    selecting: bool,
    run: Run,
    /// The colour the caller draws the view on, which the selection is mixed into; the
    /// theme's background when not given.
    surface: Option<u32>,
}

impl TextView {
    pub fn new(look: TextLook) -> TextView {
        TextView {
            look,
            scroll: ScrollView::new(true, false),
            wrapped: BTreeMap::new(),
            rows: Vec::new(),
            wrapped_for: None,
            drawn: Vec::new(),
            text_x: 0,
            row_h: 18,
            anchor: Spot::default(),
            caret: Spot::default(),
            selecting: false,
            run: Run::default(),
            surface: None,
        }
    }

    /// The colour the view is drawn on, for the selection to be mixed into, as a text field's
    /// is; the theme's background when not given. The caller fills it.
    pub fn set_surface(&mut self, surface: u32) {
        self.surface = Some(surface);
    }

    /// New text: the lines, the selection and the scroll start over.
    pub fn reset(&mut self) {
        self.wrapped.clear();
        self.rows.clear();
        self.drawn.clear();
        self.scroll.reset();
        self.clear_selection();
    }

    /// The text changed in place (laid out again for another width): the lines start over, and
    /// a selection, which would now cover other text, goes.
    pub fn relaid(&mut self) {
        self.wrapped.clear();
        self.rows.clear();
        self.clear_selection();
    }

    pub fn clear_selection(&mut self) {
        self.anchor = Spot::default();
        self.caret = Spot::default();
        self.selecting = false;
    }

    /// The selection, start first, if any.
    pub fn selection(&self) -> Option<(Spot, Spot)> {
        (self.anchor != self.caret).then(|| (self.anchor.min(self.caret), self.anchor.max(self.caret)))
    }

    /// Selects from `anchor` to `caret`.
    pub fn select(&mut self, anchor: Spot, caret: Spot) {
        self.anchor = anchor;
        self.caret = caret;
    }

    pub fn select_all(&mut self, src: &dyn TextSource) {
        if let Some(last) = src.blocks().checked_sub(1) {
            self.select(Spot::default(), Spot::new(last, src.block(last).len()));
        }
    }

    /// The selected text, if any: the parts of the blocks it covers, a block a line, and a
    /// block that goes on with the line before it on that line.
    pub fn selected_text(&self, src: &dyn TextSource) -> Option<String> {
        let (a, b) = self.selection()?;
        let mut s = String::new();
        for i in a.block..=b.block.min(src.blocks().saturating_sub(1)) {
            let text = src.block(i);
            // Both ends within the text and on character boundaries, whatever happened to it.
            let floor = |mut o: usize| {
                o = o.min(text.len());
                while !text.is_char_boundary(o) {
                    o -= 1;
                }
                o
            };
            let from = if i == a.block { floor(a.index) } else { 0 };
            let to = if i == b.block { floor(b.index) } else { text.len() };
            if i > a.block && !src.continues(i) {
                s.push('\n');
            }
            s.push_str(&text[from..to.max(from)]);
        }
        (!s.is_empty()).then_some(s)
    }

    /// What Ctrl+C copies: the selection, else all of the text.
    pub fn copy_text(&self, src: &dyn TextSource) -> Option<String> {
        self.selected_text(src).or_else(|| src.all_text())
    }

    /// Where the view was drawn last.
    pub fn rect(&self) -> Rect {
        self.scroll.view()
    }

    /// The scroll offset down, in pixels.
    pub fn offset(&self) -> i64 {
        self.scroll.offset().1
    }

    /// The largest offset, as of the last draw.
    pub fn max_scroll(&self) -> i64 {
        self.scroll.max().1
    }

    /// The width the text is wrapped to, as of the last draw.
    pub fn wrap_width(&self) -> Option<i32> {
        self.wrapped_for.map(|(w, _)| w)
    }

    /// Block `i`'s lines, as byte ranges of it, if it is wrapped: near the view at the last draw.
    pub fn wrapped(&self, i: usize) -> Option<&[Range<usize>]> {
        self.wrapped.get(&i).map(Vec::as_slice)
    }

    /// How many blocks are wrapped for the width they were last drawn at, for tests.
    pub fn wrapped_count(&self) -> usize {
        self.wrapped.len()
    }

    /// The lines on screen at the last draw, as (top in window pixels, block, byte range).
    pub fn lines(&self) -> impl Iterator<Item = (i32, usize, Range<usize>)> + '_ {
        let (frame_y, off) = (self.scroll.view().y as i64, self.offset());
        self.drawn.iter().map(move |l| ((frame_y + l.y - off) as i32, l.block, l.range.clone()))
    }

    /// The line from the last draw at window height `y`, if one is there (not the gap between
    /// two blocks); its top in window pixels.
    fn line_at(&self, y: f64) -> Option<(i32, &Line)> {
        let (frame_y, off) = (self.scroll.view().y as i64, self.offset());
        self.drawn.iter().map(|l| ((frame_y + l.y - off) as i32, l)).find(|(top, _)| (*top as f64..(top + self.row_h) as f64).contains(&y))
    }

    /// The block drawn at (x, y), if any (not the gap between two).
    pub fn block_at(&self, x: f64, y: f64) -> Option<usize> {
        if !self.scroll.view().contains(x, y) {
            return None;
        }
        self.line_at(y).map(|(_, l)| l.block)
    }

    /// The place at (x, y), from the lines drawn last: above them the start of the first,
    /// below or between two blocks the line above.
    fn spot_at(&mut self, text: &mut Text, x: f64, y: f64, src: &dyn TextSource) -> Spot {
        let (frame_y, off) = (self.scroll.view().y as i64, self.offset());
        let top = |l: &Line| (frame_y + l.y - off) as f64;
        let Some(k) = self.drawn.iter().rposition(|l| top(l) <= y).or((!self.drawn.is_empty()).then_some(0)) else {
            return self.caret;
        };
        let (block, range, above) = {
            let l = &self.drawn[k];
            (l.block, l.range.clone(), y < top(l))
        };
        if above || block >= src.blocks() {
            return Spot::new(block, range.start);
        }
        let line = &src.block(block)[range.clone()];
        text.shape_line(line, self.look.face, &mut self.run);
        Spot::new(block, range.start + self.run.index_at((x - self.text_x as f64) as f32, line.len()))
    }

    /// A press at (x, y) (the caller decides it is the view's): on the scrollbar, the bar's;
    /// else the caret goes there, Shift extends the selection, and moving the pointer with the
    /// button held selects.
    pub fn press(&mut self, ui: &mut Ui, x: f64, y: f64, shift: bool, src: &dyn TextSource) -> bool {
        let page = self.page();
        if self.scroll.press(x, y, (0, page), ui.now) {
            return true;
        }
        let spot = self.spot_at(ui.text, x, y, src);
        self.caret = spot;
        if !shift {
            self.anchor = spot;
        }
        self.selecting = true;
        true
    }

    /// The pointer moved: the bar under it or its thumb dragged, and with the button held the
    /// selection, the view scrolling a line when the pointer leaves it. Whether anything shows
    /// differently.
    pub fn drag(&mut self, ui: &mut Ui, x: f64, y: f64, src: &dyn TextSource) -> bool {
        let mut redraw = self.scroll.drag(x, y);
        if !self.selecting {
            return redraw;
        }
        let r = self.scroll.view();
        let off = self.offset();
        if y < r.y as f64 {
            redraw |= self.scroll.jump_y(off - self.row_h as i64);
        } else if y > r.bottom() as f64 {
            redraw |= self.scroll.jump_y(off + self.row_h as i64);
        }
        let spot = self.spot_at(ui.text, x, y, src);
        (std::mem::replace(&mut self.caret, spot) != spot) || redraw
    }

    /// A release: the selection and a thumb's drag end. Whether either was under way.
    pub fn release(&mut self) -> bool {
        std::mem::take(&mut self.selecting) | self.scroll.release()
    }

    /// A page: the view less a line.
    fn page(&self) -> i64 {
        let row = self.row_h.max(1) as i64;
        (self.scroll.view().h as i64 - row).max(row)
    }

    /// A wheel over the view, in lines (positive is up). Whether it scrolled.
    pub fn wheel(&mut self, dy: f32, now: Instant) -> bool {
        self.scroll.wheel(0.0, dy, false, self.row_h, now)
    }

    /// A touchpad over the view, in pixels.
    pub fn wheel_pixels(&mut self, dy: f64) -> bool {
        self.scroll.wheel_pixels(0.0, dy)
    }

    /// A key: scrolling, Ctrl+A and Ctrl+C, which copies through `host`.
    pub fn key(&mut self, host: &mut dyn Host, key: &Key, ctrl: bool, now: Instant, src: &dyn TextSource) -> Reply<TextAction> {
        if ctrl && is_copy(key) {
            return match self.copy(host, src) {
                Some(r) => Reply::Action(TextAction::Copied(r)),
                None => Reply::Handled,
            };
        }
        match self.keys(key, ctrl, now, src) {
            Some(moved) => Reply::changed(moved),
            None => Reply::Ignored,
        }
    }

    /// The keys that need no clipboard: scrolling and Ctrl+A. Whether the view scrolled or
    /// selected; `None` for other keys.
    pub fn keys(&mut self, key: &Key, ctrl: bool, now: Instant, src: &dyn TextSource) -> Option<bool> {
        let row = self.row_h.max(1) as i64;
        let (goal, page, max) = (self.scroll.goal().1, self.page(), self.max_scroll());
        let to = match key {
            Key::Named(NamedKey::ArrowDown) => goal + row,
            Key::Named(NamedKey::ArrowUp) => goal - row,
            Key::Named(NamedKey::PageDown | NamedKey::Space) => goal + page,
            Key::Named(NamedKey::PageUp) => goal - page,
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => max,
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("a") => {
                self.select_all(src);
                return Some(true);
            }
            _ => return None,
        };
        Some(self.scroll.go_y(to, true, now))
    }

    /// Ctrl+C: the selection, else all of the text, onto the clipboard. Whether the clipboard
    /// took it, and if not why; `None` with nothing to copy.
    pub fn copy(&self, host: &mut dyn Host, src: &dyn TextSource) -> Option<Result<(), String>> {
        self.copy_text(src).map(|t| host.copy_text(&t))
    }

    /// Takes one input (see the module's protocol): keys, and the pointer and wheel over the
    /// view.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, src: &dyn TextSource) -> Reply<TextAction> {
        self.scroll.set_glide(ui.glide);
        let view = self.scroll.view();
        match *input {
            Input::Key(ref k) => self.key(host, &k.key, k.mods.control_key(), ui.now, src),
            Input::Press { x, y, button: MouseButton::Left, mods, .. } if view.contains(x, y) => Reply::changed(self.press(ui, x, y, mods.shift_key(), src)),
            Input::PointerMove { x, y } => Reply::changed(self.drag(ui, x, y, src)),
            Input::Release { .. } => Reply::changed(self.release()),
            Input::WheelLines { y, .. } if self.pointer_inside() => Reply::changed(self.wheel(y, ui.now)),
            Input::WheelPixels { y, .. } if self.pointer_inside() => Reply::changed(self.wheel_pixels(y)),
            Input::PointerLeft => Reply::changed(self.scroll.leave()),
            _ => Reply::Ignored,
        }
    }

    fn pointer_inside(&self) -> bool {
        let (x, y) = self.scroll.pointer();
        self.scroll.view().contains(x, y)
    }

    pub fn animating(&self) -> bool {
        self.scroll.animating()
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        self.scroll.animate(now);
        self.animating()
    }

    /// The width the text wraps to in a view `r`.
    pub fn text_width(&self, ui: &Ui, r: Rect) -> i32 {
        let [l, _, rt, _] = self.look.margins;
        (r.w - ui.px(l) - ui.px(rt)).max(ui.px(MIN_WIDTH))
    }

    /// Draws the text into `r`, within it: the lines on screen with the selection behind them,
    /// a dot before a block that has one, and the scrollbar. The caller fills the background,
    /// in the theme's background colour or the one it gave [`TextView::set_surface`].
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, src: &dyn TextSource) {
        let t = ui.theme;
        let face = self.look.face;
        let [left, top, _, bottom] = self.look.margins;
        let face_h = ui.line_h(face);
        let row_h = (face_h + ui.px(LINE_PAD)).max(ui.px(self.look.line_h));
        self.row_h = row_h;
        // The bold face of the look's, for a block's heading line and its bold stretches.
        let bold = face.bold();
        // The bold stretches of a line, from its start.
        let mut spans: Vec<Span> = Vec::new();
        let text_w = self.text_width(ui, r);
        let text_x = r.x + ui.px(left);
        self.text_x = text_x;
        let key = (text_w, ui.text.generation());
        if self.wrapped_for != Some(key) {
            self.wrapped.clear();
            self.rows.clear();
            self.wrapped_for = Some(key);
        }
        let n = src.blocks();
        self.rows.resize(n, 0);
        // The offset comes back within the content as last laid out; the content as this
        // frame lays it out is set for the next.
        let content = self.scroll.content();
        self.scroll.layout(r, r, content, ui.scale);
        self.scroll.set_glide(ui.glide);
        let off = self.offset();
        let sample = "the quick brown fox jumps over a lazy dog";
        let avg = ui.text.measure(sample, face) / sample.len() as f32;
        // About how many characters a line holds, for the blocks not wrapped yet.
        let per_line = (text_w as f32 / avg.max(1.0)).max(1.0);
        let (gap, dot) = (ui.px(self.look.gap) as i64, ui.px(SMALL_DOT));
        let ty = (row_h - face_h) / 2;
        let (sa, sb) = self.selection().unwrap_or_default();
        let selected = self.selection().is_some();
        let sel_color = t.sel_on(self.surface.unwrap_or(t.bg));
        // Blocks this near the view are wrapped too, so an estimate never cuts into it.
        let (near_top, near_bottom) = (off - r.h as i64, off + 2 * r.h as i64);
        self.drawn.clear();
        // The blocks near the view this frame, whose lines are kept.
        let mut near: Option<Range<usize>> = None;
        let was = c.narrow_clip(r);
        let mut y = ui.px(top) as i64;
        for i in 0..n {
            if i > 0 && gap > 0 && !src.continues(i) {
                y += gap;
            }
            if self.rows[i] == 0 {
                let lines = match src.chars(i) {
                    Some(n) => lines_of(n, per_line),
                    None => estimated_lines(src.block(i), per_line),
                };
                self.rows[i] = lines.clamp(1, u32::MAX as usize) as u32;
            }
            let h = self.rows[i] as i64 * row_h as i64;
            if y + h < near_top || y > near_bottom {
                y += h;
                continue;
            }
            near = Some(near.map_or(i, |n| n.start)..i + 1);
            let block = src.block(i);
            let color = src.color(i, t);
            let bolds = src.bold(i);
            if let Some(number) = src.number(i) {
                let sy = r.y as i64 + y - off;
                if sy + row_h as i64 >= r.y as i64 && sy <= r.bottom() as i64 {
                    let n = number.to_string();
                    let nw = ui.text.measure(&n, Face::MonoTiny).ceil() as i32;
                    let ny = sy as i32 + (row_h - ui.line_h(Face::MonoTiny)) / 2;
                    ui.text.draw(c, (text_x - ui.px(NUMBER_END) - nw, ny), &n, Face::MonoTiny, t.fg_faint, nw + 1);
                }
            }
            let lines = self.wrapped.entry(i).or_insert_with(|| text::wrap(ui.text, block, face, text_w));
            self.rows[i] = lines.len().clamp(1, u32::MAX as usize) as u32;
            for (k, range) in lines.iter().enumerate() {
                let sy = r.y as i64 + y - off;
                if sy + face_h as i64 >= r.y as i64 && sy <= r.bottom() as i64 {
                    let sy = sy as i32;
                    if k == 0
                        && let Some(mark) = src.mark(i, t)
                    {
                        c.round_rect(Rect::new(text_x - ui.px(DOT_X), sy + ty + (face_h - dot) / 2, dot, dot), dot as f32 / 2.0, mark);
                    }
                    let l = &block[range.clone()];
                    // The part of this line selected, and whether the selection goes on past it.
                    let (from, to) = (Spot::new(i, range.start), Spot::new(i, range.end));
                    let sel = (selected && sa <= to && sb > from).then(|| (sa.max(from).index - range.start, sb.min(to).index - range.start, sb > to));
                    spans.clear();
                    spans.extend(bolds.iter().filter_map(|b| {
                        let (from, to) = (b.start.max(range.start), b.end.min(range.end));
                        (from < to).then(|| Span::new(from - range.start..to - range.start, bold, 0))
                    }));
                    // A line in bold all through is a line in the bold face.
                    let whole = matches!(spans.as_slice(), [only] if only.range == (0..l.len()));
                    let lf = if whole { bold } else { face };
                    if whole {
                        spans.clear();
                    }
                    let start = range.start;
                    with_line(ui.text, &mut self.run, l, lf, &spans, |txt, run| {
                        if let Some((a, b, on)) = sel {
                            let xa = run.x_of(a, l.len());
                            let mut xb = run.x_of(b, l.len());
                            if on {
                                // Selected on past the line's end: a little room for the break.
                                xb += txt.measure(" ", face);
                            }
                            let (x0, x1) = (xa.min(xb), xa.max(xb));
                            c.fill(Rect::new(text_x + x0 as i32, sy, (x1 - x0).ceil() as i32, row_h), sel_color);
                        }
                        txt.draw_run_styled(c, run, lf, (text_x, sy + ty), &mut |b| src.color_at(i, start + b, t).unwrap_or(color));
                    });
                    self.drawn.push(Line { y, block: i, range: range.clone() });
                }
                y += row_h as i64;
            }
        }
        // The lines of blocks that left the view's neighbourhood go; their counts stay.
        self.wrapped.retain(|i, _| near.as_ref().is_some_and(|n| n.contains(i)));
        y += ui.px(bottom) as i64;
        self.scroll.set_content((0, y));
        self.scroll.draw_bars(c, t);
        c.set_clip(was);
    }
}

/// Whether `key` is the C of Ctrl+C.
pub fn is_copy(key: &Key) -> bool {
    matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
}

/// Calls `f` with `s` shaped as a line of the view in `face`, with `spans` in faces of their
/// own: a line without control characters (most) through the text's kept runs, others as the
/// text field shapes them (tabs at their stops).
fn with_line<R>(text: &mut Text, run: &mut Run, s: &str, face: Face, spans: &[Span], f: impl FnOnce(&mut Text, &Run) -> R) -> R {
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        text.shape_line_spans(s, face, spans, run);
        f(text, run)
    } else {
        text.with_spans_run(s, face, spans, f)
    }
}

/// The lines `text` takes with about `per_line` characters a line, without shaping it: for
/// blocks not shown yet.
fn estimated_lines(text: &str, per_line: f32) -> usize {
    text.split('\n').map(|p| lines_of(p.chars().count(), per_line)).sum()
}

/// The lines a line of `chars` characters takes with about `per_line` a line.
fn lines_of(chars: usize, per_line: f32) -> usize {
    ((chars as f32 / per_line).ceil() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::MemoryHost;
    use crate::window::ModifiersState;

    struct Blocks(Vec<String>);

    impl TextSource for Blocks {
        fn blocks(&self) -> usize {
            self.0.len()
        }
        fn block(&self, i: usize) -> &str {
            &self.0[i]
        }
    }

    fn look() -> TextLook {
        TextLook { face: Face::Sans, margins: [10.0, 8.0, 10.0, 8.0], gap: 6.0, line_h: 0.0 }
    }

    /// Text wrapped in one font wraps again in another of the same size, as a view that was
    /// never drawn in the first.
    #[test]
    fn another_font_wraps_again() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let src = Blocks(vec!["ill will still fill until ".repeat(20)]);
        let (w, h) = (300, 200);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        let mut lines = |text: &mut Text, v: &mut TextView| {
            let mut ui = Ui { text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
            v.draw(&mut c, &mut ui, Rect::new(0, 0, w, h), &src);
            v.wrapped(0).unwrap().to_vec()
        };
        let mut v = TextView::new(look());
        let before = lines(&mut text, &mut v);
        let fonts = kvero_platform::fonts::ui_fonts();
        assert!(text.set_fonts(&kvero_platform::fonts::UiFonts { sans: fonts.mono.clone(), sans_bold: fonts.mono_bold.clone(), ..fonts }));
        let after = lines(&mut text, &mut v);
        assert_ne!(after, before, "the monospace face is wider");
        assert_eq!(after, lines(&mut text, &mut TextView::new(look())));
    }

    /// The pointer selects across lines and blocks, Ctrl+C copies the selection (or all of it)
    /// and says what came of it, the keys and the wheel scroll and keep within the text.
    #[test]
    fn selects_copies_and_scrolls() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let t0 = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: false };
        let mut host = MemoryHost::default();
        let src = Blocks((0..40).map(|i| format!("block {i}: {}", "word ".repeat(20).trim_end())).collect());
        let mut v = TextView::new(look());
        let (w, h) = (300, 200);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        let r = Rect::new(0, 0, w, h);
        v.draw(&mut c, &mut ui, r, &src);
        let first = v.wrapped(0).unwrap().to_vec();
        assert!(first.len() > 1, "a block wraps: {first:?}");
        assert!(v.wrapped_count() < 20, "only blocks near the view are wrapped");
        // From the second line of block 0 to the first of block 1.
        let lines: Vec<(i32, usize, Range<usize>)> = v.lines().collect();
        let second = lines.iter().find(|l| l.1 == 0 && l.2 == first[1]).unwrap().0 as f64 + 4.0;
        let next = lines.iter().find(|l| l.1 == 1).unwrap().0 as f64 + 4.0;
        assert!(v.press(&mut ui, 0.0, second, false, &src));
        v.drag(&mut ui, w as f64, next, &src);
        assert!(v.release());
        let (a, b) = v.selection().unwrap();
        assert_eq!((a, b.block), (Spot::new(0, first[1].start), 1));
        let picked = v.selected_text(&src).unwrap();
        assert!(picked.starts_with(&src.0[0][first[1].start..]) && picked.contains('\n'), "{picked}");
        let copy = Key::Character("c".into());
        assert_eq!(v.key(&mut host, &copy, true, t0, &src), Reply::Action(TextAction::Copied(Ok(()))));
        assert_eq!(host.clipboard.as_deref(), Some(picked.as_str()));
        // A click selects nothing: Ctrl+C takes all of it.
        v.press(&mut ui, 0.0, second, false, &src);
        v.release();
        v.key(&mut host, &copy, true, t0, &src);
        assert_eq!(host.clipboard, src.all_text());
        // Keys scroll a line, a page, and to the ends, within the text.
        let down = Key::Named(NamedKey::ArrowDown);
        assert_eq!(v.key(&mut host, &down, false, t0, &src), Reply::Redraw);
        assert_eq!(v.offset(), v.row_h as i64);
        v.key(&mut host, &Key::Named(NamedKey::End), false, t0, &src);
        assert_eq!(v.offset(), v.max_scroll());
        assert_eq!(v.key(&mut host, &down, false, t0, &src), Reply::Handled, "at the end");
        v.draw(&mut c, &mut ui, r, &src);
        assert!(v.max_scroll() > 0 && v.offset() <= v.max_scroll());
        v.key(&mut host, &Key::Named(NamedKey::Home), false, t0, &src);
        v.scroll.set_pointer(10.0, 10.0);
        let wheel = Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() };
        assert_eq!(v.handle(&mut ui, &mut host, &wheel, &src), Reply::Redraw);
        assert_eq!(v.offset(), 3 * v.row_h as i64, "three lines a notch");
        // Ctrl+A selects all; a failed copy says why.
        v.key(&mut host, &Key::Character("a".into()), true, t0, &src);
        assert_eq!(v.selected_text(&src), src.all_text());
        host.copy_error = Some("no clipboard".into());
        assert_eq!(v.key(&mut host, &copy, true, t0, &src), Reply::Action(TextAction::Copied(Err("no clipboard".into()))));
    }

    /// Blocks of which those named go on with the line of the block before them.
    struct Pieces(Vec<&'static str>, Vec<usize>);

    impl TextSource for Pieces {
        fn blocks(&self) -> usize {
            self.0.len()
        }
        fn block(&self, i: usize) -> &str {
            self.0[i]
        }
        fn continues(&self, i: usize) -> bool {
            self.1.contains(&i)
        }
    }

    /// Blocks that say how many characters they hold.
    struct Counted(Vec<String>, usize);

    impl TextSource for Counted {
        fn blocks(&self) -> usize {
            self.0.len()
        }
        fn block(&self, i: usize) -> &str {
            &self.0[i]
        }
        fn chars(&self, _i: usize) -> Option<usize> {
            Some(self.1)
        }
    }

    /// The lines of a block not wrapped yet are estimated from the characters its source says it
    /// holds, without counting them: here a source that says 400 a block, though it holds 6.
    #[test]
    fn estimates_take_the_sources_count() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let (w, h) = (300, 200);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        let r = Rect::new(0, 0, w, h);
        let lines: Vec<String> = (0..2000).map(|i| format!("{i:>6}")).collect();
        let (mut counted, mut plain) = (TextView::new(look()), TextView::new(look()));
        counted.draw(&mut c, &mut ui, r, &Counted(lines.clone(), 400));
        plain.draw(&mut c, &mut ui, r, &Blocks(lines));
        let (counted, plain) = (counted.scroll.content().1, plain.scroll.content().1);
        assert!(counted > 5 * plain, "{counted} against {plain}");
    }

    /// A block that goes on with the line before it follows it without the gap, and a selection
    /// over both copies them as one line. The lines of blocks that leave the view's
    /// neighbourhood are let go, and laid out again when they come back.
    #[test]
    fn pieces_of_a_line_and_blocks_far_from_the_view() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let t0 = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: false };
        let mut host = MemoryHost::default();
        let (w, h) = (300, 200);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        let r = Rect::new(0, 0, w, h);
        let src = Pieces(vec!["one", "piece", "two"], vec![1]);
        let mut v = TextView::new(look());
        v.draw(&mut c, &mut ui, r, &src);
        let tops: Vec<i32> = v.lines().map(|(y, _, _)| y).collect();
        assert_eq!(tops[1] - tops[0], v.row_h, "no gap before a piece");
        assert_eq!(tops[2] - tops[1], v.row_h + 6, "the gap before the next line");
        v.select(Spot::new(0, 0), Spot::new(2, 3));
        assert_eq!(v.selected_text(&src).as_deref(), Some("onepiece\ntwo"));

        let many = Blocks((0..5000).map(|i| format!("line {i}")).collect());
        let mut v = TextView::new(look());
        v.draw(&mut c, &mut ui, r, &many);
        assert!(v.wrapped(0).is_some());
        v.key(&mut host, &Key::Named(NamedKey::End), false, t0, &many);
        v.draw(&mut c, &mut ui, r, &many);
        assert!(v.wrapped(0).is_none() && v.wrapped(4999).is_some(), "only the end is laid out");
        assert!(v.wrapped_count() < 100, "{} blocks", v.wrapped_count());
        assert_eq!(v.offset(), v.max_scroll());
        v.key(&mut host, &Key::Named(NamedKey::Home), false, t0, &many);
        v.draw(&mut c, &mut ui, r, &many);
        assert!(v.wrapped(0).is_some() && v.wrapped(4999).is_none());
    }

    /// The selection is the accent mixed into the surface the view is drawn on, as a text
    /// field's: `sel` on the background, the same share of the accent on another surface.
    #[test]
    fn selects_in_the_colour_of_its_surface() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut host = MemoryHost::default();
        let src = Blocks(vec!["SELECT 1".into()]);
        let (w, h) = (300, 100);
        for surface in [None, Some(theme.raised), Some(theme.alt)] {
            let mut v = TextView::new(look());
            if let Some(s) = surface {
                v.set_surface(s);
            }
            let back = surface.unwrap_or(theme.bg);
            let mut buf = vec![back; (w * h) as usize];
            v.draw(&mut Canvas::new(&mut buf, w, h), &mut ui, Rect::new(0, 0, w, h), &src);
            v.key(&mut host, &Key::Character("a".into()), true, ui.now, &src);
            v.draw(&mut Canvas::new(&mut buf, w, h), &mut ui, Rect::new(0, 0, w, h), &src);
            // The line's top left, above the text's ink.
            let (y, _, _) = v.lines().next().unwrap();
            assert_eq!(buf[(y * w + v.text_x) as usize], theme.sel_on(back), "on #{back:06x}");
        }
    }

    /// Blocks with the same stretches of each set in bold.
    struct Bolded(Vec<&'static str>, Vec<Range<usize>>);

    impl TextSource for Bolded {
        fn blocks(&self) -> usize {
            self.0.len()
        }
        fn block(&self, i: usize) -> &str {
            self.0[i]
        }
        fn bold(&self, _i: usize) -> &[Range<usize>] {
            &self.1
        }
    }

    /// A stretch in bold inside a line (the marks under an error, after a tab) is drawn bold,
    /// in its place on the line: the rest of the line is drawn as it is without it, the
    /// stretch with more ink.
    #[test]
    fn bold_stretches_inside_a_line() {
        let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let (w, h) = (400, 60);
        let ink = |buf: &[u32], xs: Range<i32>| -> u32 {
            buf.iter()
                .enumerate()
                .filter(|(i, _)| xs.contains(&((*i % w as usize) as i32)))
                .map(|(_, &p)| ((p >> 16) & 0xff) + ((p >> 8) & 0xff) + (p & 0xff))
                .sum()
        };
        // Where the monospace family has no bold face, bold draws as regular.
        let mut plain = vec![0u32; (w * h) as usize];
        let mut bold = plain.clone();
        ui.text.draw(&mut Canvas::new(&mut plain, w, h), (0, 0), "^^^^", Face::Mono, theme.fg, w);
        ui.text.draw(&mut Canvas::new(&mut bold, w, h), (0, 0), "^^^^", Face::MonoBold, theme.fg, w);
        if plain == bold {
            eprintln!("skipped: the monospace family has no bold face here");
            return;
        }
        let line = "   | \t^^^^ here";
        let marks = line.find('^').unwrap()..line.rfind('^').unwrap() + 1;
        let look = TextLook { face: Face::Mono, ..look() };
        let draw = |ui: &mut Ui, bold: Vec<Range<usize>>| {
            let mut buf = vec![0u32; (w * h) as usize];
            let mut v = TextView::new(look);
            v.draw(&mut Canvas::new(&mut buf, w, h), ui, Rect::new(0, 0, w, h), &Bolded(vec![line], bold));
            (buf, v.text_x)
        };
        let (with, text_x) = draw(&mut ui, vec![marks.clone()]);
        let (without, _) = draw(&mut ui, Vec::new());
        let mut run = Run::default();
        ui.text.shape_line(line, Face::Mono, &mut run);
        let (from, to) = (text_x + run.x_of(marks.start, line.len()) as i32, text_x + run.x_of(marks.end, line.len()) as i32);
        assert!(from > text_x + 4 * ui.text.space_width(Face::Mono) as i32, "the tab reaches its stop");
        assert_eq!(ink(&with, 0..from - 1), ink(&without, 0..from - 1), "the start as without bold");
        assert_eq!(ink(&with, to + 1..w), ink(&without, to + 1..w), "the end as without bold");
        assert!(ink(&with, from..to) > ink(&without, from..to), "the marks bold");
    }
}
