//! A draggable divider between two panes: the sidebar and the tabs, the editor and the results.
//! It lays the two panes out in a rect, keeps each at least a minimum size, and draws a hairline
//! between them that lights up while hovered or dragged. The divider's position is kept in
//! logical pixels from the start, so it holds across scale changes.

use super::{Host, Input, Reply, Ui};
use crate::canvas::{Canvas, Rect};
use crate::metrics::ACCENT_LINE;
use crate::window::{CursorIcon, MouseButton};

/// Which way the panes sit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Side by side: the divider is upright.
    Columns,
    /// One above the other: the divider is level.
    Rows,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitAction {
    /// Dragged to this position (logical pixels from the start).
    Moved(f32),
}

/// How far from the line a press still takes it, logical pixels.
const GRAB: f32 = 4.0;

#[derive(Clone, Debug)]
pub struct Splitter {
    pub split: Split,
    /// Logical pixels from the start of the rect to the divider.
    pub pos: f32,
    /// The least each pane keeps, logical pixels.
    pub min_first: f32,
    pub min_second: f32,
    rect: Rect,
    scale: f32,
    /// Dragging: the pointer's offset from the divider when grabbed.
    drag: Option<f64>,
    hover: bool,
}

impl Splitter {
    pub fn new(split: Split, pos: f32, min_first: f32, min_second: f32) -> Splitter {
        Splitter { split, pos, min_first, min_second, rect: Rect::default(), scale: 1.0, drag: None, hover: false }
    }

    /// The divider's offset in physical pixels within `len`, kept within the minimums.
    fn at(&self, len: i32) -> i32 {
        let s = self.scale;
        let lo = (self.min_first * s).round() as i32;
        let hi = len - (self.min_second * s).round() as i32;
        ((self.pos * s).round() as i32).min(hi).max(lo.min(hi.max(0)))
    }

    /// Lays out `r`: the two panes either side of the divider (which takes a pixel).
    pub fn layout(&mut self, r: Rect, scale: f32) -> (Rect, Rect) {
        self.rect = r;
        self.scale = scale;
        match self.split {
            Split::Columns => {
                let a = self.at(r.w);
                (Rect::new(r.x, r.y, a, r.h), Rect::new(r.x + a + 1, r.y, (r.w - a - 1).max(0), r.h))
            }
            Split::Rows => {
                let a = self.at(r.h);
                (Rect::new(r.x, r.y, r.w, a), Rect::new(r.x, r.y + a + 1, r.w, (r.h - a - 1).max(0)))
            }
        }
    }

    /// The divider line, as last laid out.
    pub fn line(&self) -> Rect {
        let r = self.rect;
        match self.split {
            Split::Columns => Rect::new(r.x + self.at(r.w), r.y, 1, r.h),
            Split::Rows => Rect::new(r.x, r.y + self.at(r.h), r.w, 1),
        }
    }

    fn near(&self, x: f64, y: f64) -> bool {
        let g = (GRAB * self.scale).round() as i32;
        let l = self.line();
        l.inset(-g, -g).contains(x, y) && self.rect.contains(x, y)
    }

    /// Draws the divider (the panes are the caller's).
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        self.layout(r, ui.scale);
        let t = ui.theme;
        let l = self.line();
        let was = c.narrow_clip(r);
        if self.hover || self.drag.is_some() {
            let w = ui.px(ACCENT_LINE).max(1);
            let lit = match self.split {
                Split::Columns => Rect::new(l.x - w / 2, l.y, w + 1, l.h),
                Split::Rows => Rect::new(l.x, l.y - w / 2, l.w, w + 1),
            };
            c.fill(lit, t.accent);
        } else {
            c.fill(l, t.line);
        }
        c.set_clip(was);
    }

    pub fn handle(&mut self, _ui: &mut Ui, _host: &mut dyn Host, input: &Input) -> Reply<SplitAction> {
        match *input {
            Input::PointerMove { x, y } => {
                if let Some(grab) = self.drag {
                    let (p, start) = match self.split {
                        Split::Columns => (x, self.rect.x),
                        Split::Rows => (y, self.rect.y),
                    };
                    let len = if self.split == Split::Columns { self.rect.w } else { self.rect.h };
                    let before = self.at(len);
                    self.pos = ((p - grab - start as f64) / self.scale as f64) as f32;
                    self.pos = self.at(len) as f32 / self.scale;
                    return if self.at(len) != before { Reply::Action(SplitAction::Moved(self.pos)) } else { Reply::Handled };
                }
                let h = self.near(x, y);
                Reply::changed(std::mem::replace(&mut self.hover, h) != h)
            }
            Input::Press { x, y, button: MouseButton::Left, .. } if self.near(x, y) => {
                let l = self.line();
                self.drag = Some(match self.split {
                    Split::Columns => x - l.x as f64,
                    Split::Rows => y - l.y as f64,
                });
                Reply::Redraw
            }
            Input::Release { button: MouseButton::Left, .. } if self.drag.is_some() => {
                self.drag = None;
                Reply::Redraw
            }
            Input::PointerLeft if self.drag.is_none() => Reply::changed(std::mem::take(&mut self.hover)),
            _ => Reply::Ignored,
        }
    }

    /// The resize arrow over the divider and while dragging.
    pub fn cursor_icon(&self) -> Option<CursorIcon> {
        (self.hover || self.drag.is_some()).then_some(match self.split {
            Split::Columns => CursorIcon::ColResize,
            Split::Rows => CursorIcon::RowResize,
        })
    }

    /// Ends a drag and the light under the pointer: the divider goes out of sight, and no
    /// release reaches it.
    pub fn let_go(&mut self) {
        self.drag = None;
        self.hover = false;
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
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

    /// Dragging moves the divider within the minimums; scale 2 keeps the logical position.
    #[test]
    fn drags_within_limits() {
        let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        let mut s = Splitter::new(Split::Columns, 240.0, 120.0, 300.0);
        let (a, b) = s.layout(Rect::new(0, 0, 1000, 600), 1.0);
        assert_eq!((a.w, b.x, b.w), (240, 241, 759));
        s.handle(&mut ui, &mut host, &Input::PointerMove { x: 242.0, y: 100.0 });
        assert_eq!(s.cursor_icon(), Some(CursorIcon::ColResize));
        s.handle(&mut ui, &mut host, &Input::Press { x: 242.0, y: 100.0, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
        assert_eq!(s.handle(&mut ui, &mut host, &Input::PointerMove { x: 402.0, y: 100.0 }), Reply::Action(SplitAction::Moved(400.0)));
        s.handle(&mut ui, &mut host, &Input::PointerMove { x: 950.0, y: 100.0 });
        assert_eq!(s.pos, 700.0, "the second pane keeps 300");
        s.handle(&mut ui, &mut host, &Input::PointerMove { x: 10.0, y: 100.0 });
        assert_eq!(s.pos, 120.0);
        s.handle(&mut ui, &mut host, &Input::Release { x: 10.0, y: 100.0, button: MouseButton::Left });
        assert!(!s.dragging());
        let (a, _) = s.layout(Rect::new(0, 0, 2000, 1200), 2.0);
        assert_eq!(a.w, 240);
    }
}
