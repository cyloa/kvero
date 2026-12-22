//! The status bar along the bottom of the window: segments of text left and right ("ACME ERP
//! prod · erp.sqlite" on the left, "1,204 rows · 38 ms" on the right), separated by dots.
//!
//! The left side may open with a block the full height of the bar: the environment's name,
//! solid for production and tinted for the others, so the environment is a word and not only a
//! colour. A state (running, paused, failed, connected) is a coloured dot before muted text;
//! only an error turns its text red. Numbers are set in monospace.
//!
//! When the segments do not all fit, the spare ones go first (what the keys do), the last of
//! them first; then the left ones are cut, the last first, before the right ones are. A segment that does something stands for a value of the bar's `A` (opening the
//! switcher), which a click on it hands back: a click is never told by where it fell or by what
//! the segment says.

use super::{Host, Input, Reply, Ui, dot, keycap, keycap_width};
use crate::canvas::{Canvas, Rect};
use crate::metrics::{MARK_GAP, PANE_PAD, SMALL_DOT, STATUS_BAR};
use crate::text::Face;
use crate::theme::Swatch;
use crate::window::MouseButton;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment<A = ()> {
    pub text: String,
    /// What a click on it does, if anything.
    pub action: Option<A>,
    /// The text's colour, if not the muted one.
    pub color: Option<u32>,
    /// Drawn as a block the bar's height, in these colours (the environment).
    pub block: Option<Swatch>,
    /// A state's dot before the text, in this colour.
    pub dot: Option<u32>,
    /// A number: set in monospace.
    pub mono: bool,
    /// A key before the text, as a keycap: what the text says it does.
    pub key: Option<String>,
    /// On the right side.
    pub right: bool,
    /// Shown only where all the others show whole beside it: a hint nobody misses.
    pub spare: bool,
}

impl<A> Segment<A> {
    fn of(text: &str, right: bool) -> Segment<A> {
        Segment { text: text.into(), action: None, color: None, block: None, dot: None, mono: false, key: None, right, spare: false }
    }

    pub fn left(text: &str) -> Segment<A> {
        Segment::of(text, false)
    }

    pub fn right(text: &str) -> Segment<A> {
        Segment::of(text, true)
    }

    /// A click on it does `action`.
    pub fn acts(self, action: A) -> Segment<A> {
        Segment { action: Some(action), ..self }
    }

    pub fn colored(self, color: u32) -> Segment<A> {
        Segment { color: Some(color), ..self }
    }

    /// A block in the colours of `swatch`, its text in capitals.
    pub fn block(self, swatch: Swatch) -> Segment<A> {
        Segment { block: Some(swatch), ..self }
    }

    pub fn dot(self, color: u32) -> Segment<A> {
        Segment { dot: Some(color), ..self }
    }

    pub fn mono(self) -> Segment<A> {
        Segment { mono: true, ..self }
    }

    /// Gives way to the others where the bar is narrow.
    pub fn spare(self) -> Segment<A> {
        Segment { spare: true, ..self }
    }

    /// With `key` as a keycap before the text.
    pub fn key(self, key: &str) -> Segment<A> {
        Segment { key: Some(key.into()), ..self }
    }

    fn face(&self) -> Face {
        if self.block.is_some() {
            Face::Caps
        } else if self.mono {
            Face::MonoTiny
        } else {
            Face::Small
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusAction<A> {
    /// The segment standing for this value was clicked.
    Clicked(A),
}

#[derive(Debug)]
pub struct StatusBar<A = ()> {
    pub segments: Vec<Segment<A>>,
    /// Each segment's rect at the last draw (empty when it did not show).
    rects: Vec<Rect>,
}

impl<A> Default for StatusBar<A> {
    fn default() -> Self {
        StatusBar { segments: Vec::new(), rects: Vec::new() }
    }
}

/// Logical sizes: the gap around a separating dot, a block's padding, the least room kept
/// between the left side and the right, and the narrowest a cut segment shows. The bar's ends
/// are a pane's padding.
const GAP: f32 = 10.0;
const BLOCK_PAD: f32 = 10.0;
const SIDES_GAP: f32 = 24.0;
const MIN_CUT: f32 = 48.0;

impl StatusBar {
    /// The bar's height for `ui`: 24 at the default font, whatever its segments do.
    pub fn height(ui: &Ui) -> i32 {
        STATUS_BAR.height(ui)
    }
}

impl<A: Clone> StatusBar<A> {
    pub fn new(segments: Vec<Segment<A>>) -> StatusBar<A> {
        StatusBar { segments, rects: Vec::new() }
    }

    /// The segment's width: its text, a dot's room, a block's padding.
    fn width(ui: &mut Ui, s: &Segment<A>) -> i32 {
        let w = ui.text.measure(&s.text, s.face()).ceil() as i32;
        let dot = if s.dot.is_some() { ui.px(SMALL_DOT + MARK_GAP) } else { 0 };
        let block = if s.block.is_some() { 2 * ui.px(BLOCK_PAD) } else { 0 };
        let key = s.key.as_deref().map_or(0, |k| keycap_width(ui, k) + ui.px(MARK_GAP));
        w + dot + block + key
    }

    /// Which segments a bar `w` wide has room for, `widths` being theirs: all but as many of the
    /// spare ones, from the last, as it takes for the rest to show whole.
    fn fitting(&self, ui: &Ui, widths: &[i32], sep_w: i32, w: i32) -> Vec<bool> {
        let gap = ui.px(GAP);
        let mut shown = vec![true; self.segments.len()];
        for i in (0..self.segments.len()).rev().filter(|&i| self.segments[i].spare) {
            let side = |right: bool| {
                let of: Vec<i32> = (0..widths.len()).filter(|&i| shown[i] && self.segments[i].right == right).map(|i| widths[i]).collect();
                of.iter().sum::<i32>() + (of.len() as i32 - 1).max(0) * (2 * gap + sep_w)
            };
            if side(false) + side(true) + ui.px(SIDES_GAP) + 2 * ui.px(PANE_PAD) <= w {
                break;
            }
            shown[i] = false;
        }
        shown
    }

    /// Where segment `i` was drawn last; empty when it did not show.
    pub fn rect(&self, i: usize) -> Option<Rect> {
        self.rects.get(i).copied()
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.chrome);
        c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
        let pad = ui.px(PANE_PAD);
        let sep = "·";
        let sep_w = ui.text.measure(sep, Face::Small).ceil() as i32;
        let sy = ui.text_y(r, Face::Small);
        let gap = ui.px(GAP);
        let widths: Vec<i32> = self.segments.iter().map(|s| StatusBar::width(ui, s)).collect();
        self.rects = vec![Rect::default(); self.segments.len()];
        let shown = self.fitting(ui, &widths, sep_w, r.w);
        // Right side first, from the right edge: it is kept whole. What the bar has no room for at
        // all (a long notice in a narrow window) is cut, beside the block at the bar's start.
        let block = self.segments.iter().position(|s| !s.right).filter(|&i| self.segments[i].block.is_some());
        let cut_at = block.map_or(r.x + pad, |i| r.x + widths[i] + gap);
        let mut x = r.right() - pad;
        let mut right_start = x;
        let mut first = true;
        for i in (0..self.segments.len()).filter(|&i| shown[i] && self.segments[i].right).rev() {
            let end = if first { x } else { x - 2 * gap - sep_w };
            let whole = end - widths[i] >= r.x + pad;
            let w = if whole { widths[i] } else { end - cut_at };
            if !whole && w < ui.px(MIN_CUT) {
                break;
            }
            if !first {
                ui.text.draw(c, (end + gap, sy), sep, Face::Small, t.fg_faint, sep_w + 1);
            }
            first = false;
            x = end - w;
            self.rects[i] = Rect::new(x, r.y, w, r.h);
            right_start = x;
            if !whole {
                // The block stands right before it.
                right_start += ui.px(SIDES_GAP) - gap;
                break;
            }
        }
        // Left side, cut at what the right side leaves. A block sits at the very edge.
        let limit = right_start - ui.px(SIDES_GAP);
        let starts_with_block = self.segments.iter().find(|s| !s.right).is_some_and(|s| s.block.is_some());
        let mut x = if starts_with_block { r.x } else { r.x + pad };
        let mut prev_block = false;
        let mut first = true;
        for i in (0..self.segments.len()).filter(|&i| shown[i] && !self.segments[i].right) {
            // After a block, only a gap; between texts, a dot in gaps.
            let at = if first {
                x
            } else if prev_block {
                x + gap
            } else {
                x + 2 * gap + sep_w
            };
            // Cut, a segment keeps a few characters or goes: an ellipsis alone says nothing.
            let w = widths[i].min(limit - at);
            if w < widths[i] && w < ui.px(MIN_CUT) {
                break;
            }
            if !first && !prev_block {
                ui.text.draw(c, (x + gap, sy), sep, Face::Small, t.fg_faint, sep_w + 1);
            }
            first = false;
            prev_block = self.segments[i].block.is_some();
            self.rects[i] = Rect::new(at, r.y, w, r.h);
            x = at + w;
        }
        for (i, s) in self.segments.iter().enumerate() {
            let sr = self.rects[i];
            if sr.w == 0 {
                continue;
            }
            let face = s.face();
            let ty = ui.text_y(r, face);
            match s.block {
                Some(swatch) => {
                    // Over the bar's top line, the bar's full height.
                    c.fill(Rect::new(sr.x, r.y, sr.w, r.h), swatch.fill);
                    ui.text.draw(c, (sr.x + ui.px(BLOCK_PAD), ty), &s.text, face, swatch.fg, sr.w - 2 * ui.px(BLOCK_PAD));
                }
                None => {
                    let mut tx = sr.x;
                    if let Some(color) = s.dot {
                        tx = dot(c, ui, sr, tx, SMALL_DOT, color, true) + ui.px(MARK_GAP);
                    }
                    if let Some(k) = &s.key {
                        tx = keycap(c, ui, sr, tx, k) + ui.px(MARK_GAP);
                    }
                    ui.text.draw(c, (tx, ty), &s.text, face, s.color.unwrap_or(t.fg_muted), sr.right() - tx);
                }
            }
        }
        c.set_clip(was);
    }

    /// What the segment at (x, y) as of the last draw stands for, if a click on it does
    /// something: for its tooltip.
    pub fn action_at(&self, x: f64, y: f64) -> Option<&A> {
        self.rects.iter().position(|r| r.contains(x, y)).and_then(|i| self.segments.get(i)?.action.as_ref())
    }

    /// A left click on a segment that does something: what it stands for. Anything else is
    /// ignored.
    pub fn handle(&mut self, _ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<StatusAction<A>> {
        match *input {
            Input::Press { x, y, button: MouseButton::Left, .. } => match self.action_at(x, y).cloned() {
                Some(a) => Reply::Action(StatusAction::Clicked(a)),
                None => Reply::Ignored,
            },
            _ => Reply::Ignored,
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

    /// Narrow, the left segments go, last first; the right side stays whole; a click on a
    /// segment that does something reports what it stands for, and other clicks nothing.
    #[test]
    fn segments_cut_from_the_left_side() {
        let (Some(mut text), theme, mut host) = (Text::for_test(13.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut bar = StatusBar::new(vec![
            Segment::left("prod").block(theme.prod.solid()).acts('s'),
            Segment::left("erp"),
            Segment::left("via acme-jump").dot(theme.ok),
            Segment::right("1,204 rows").mono(),
            Segment::right("38 ms").mono(),
        ]);
        let mut buf = vec![0u32; 900 * 30];
        let mut c = Canvas::new(&mut buf, 900, 30);
        bar.draw(&mut c, &mut ui, Rect::new(0, 0, 900, 28));
        assert!(bar.rects.iter().all(|r| r.w > 0));
        assert!(bar.rects[4].right() <= 900 && bar.rects[3].right() < bar.rects[4].x);
        bar.draw(&mut c, &mut ui, Rect::new(0, 0, 330, 28));
        assert_eq!((bar.rects[3].w > 0, bar.rects[4].w > 0), (true, true));
        assert!(bar.rects[2].w == 0 || bar.rects[2].right() < bar.rects[3].x, "{:?}", bar.rects);
        let r = bar.rects[0];
        assert_eq!(bar.action_at((r.x + 3) as f64, 10.0), Some(&'s'), "what its tooltip goes by");
        let press = Input::Press { x: (r.x + 3) as f64, y: 10.0, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(bar.handle(&mut ui, &mut host, &press), Reply::Action(StatusAction::Clicked('s')));
        let r = bar.rects[1];
        assert_eq!(bar.action_at((r.x + 3) as f64, 10.0), None);
        let press = Input::Press { x: (r.x + 3) as f64, y: 10.0, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
        assert_eq!(bar.handle(&mut ui, &mut host, &press), Reply::Ignored, "a segment that does nothing");
    }

    /// A text on the right that the whole bar has no room for is cut, beside the block that says
    /// production: without it a narrow window would say nothing.
    #[test]
    fn a_long_notice_is_cut() {
        let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let notice = "settings.toml: [results], field \"row_page\": 5 is outside 10 to 1000000; using 1000 instead";
        let mut buf = vec![0u32; 300 * 30];
        let mut c = Canvas::new(&mut buf, 300, 30);
        for prod in [true, false] {
            let start = if prod { Segment::left("prod").block(theme.prod.solid()) } else { Segment::left("shop") };
            let mut bar: StatusBar<char> =
                StatusBar::new(vec![start, Segment::left("shop database"), Segment::right(notice), Segment::right("40 rows").mono()]);
            bar.draw(&mut c, &mut ui, Rect::new(0, 0, 300, 28));
            let r = &bar.rects;
            assert!(r[2].w > 100 && r[2].right() < r[3].x && r[3].right() <= 300, "{r:?}");
            assert_eq!((r[0].w > 0, r[1].w), (prod, 0), "{r:?}");
            assert!(!prod || r[0].right() < r[2].x, "{r:?}");
        }
    }

    /// A spare segment shows only while all the others are whole beside it, and the last of
    /// several goes first.
    #[test]
    fn spare_segments_go_first() {
        let (Some(mut text), theme) = (Text::for_test(13.0), Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut bar: StatusBar<char> = StatusBar::new(vec![
            Segment::left("shop database"),
            Segment::left("transaction open"),
            Segment::right("filters").key("Type").spare(),
            Segment::right("every key").key("F1").spare(),
            Segment::right("1,204 rows").mono(),
        ]);
        let mut buf = vec![0u32; 900 * 30];
        let mut c = Canvas::new(&mut buf, 900, 30);
        let mut shown = |bar: &mut StatusBar<char>, w: i32| {
            bar.draw(&mut c, &mut ui, Rect::new(0, 0, w, 28));
            bar.rects.iter().map(|r| r.w > 0).collect::<Vec<_>>()
        };
        assert_eq!(shown(&mut bar, 900), [true; 5]);
        let all: i32 = bar.rects.iter().map(|r| r.w).sum();
        let mut seen = vec![shown(&mut bar, 900)];
        for w in (all / 2..900).rev().step_by(3) {
            let now = shown(&mut bar, w);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
        }
        assert_eq!(seen[..3], [vec![true; 5], vec![true, true, true, false, true], vec![true, true, false, false, true]], "{seen:?}");
        assert!(seen[2..].iter().all(|s| !s[2] && !s[3]), "a spare one never comes back while a needed one is cut: {seen:?}");
    }
}
