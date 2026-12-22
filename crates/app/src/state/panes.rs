//! Where the window's panes are, and the pointer over them.

use kvero_ui::widgets::splitter::Splitter;
use kvero_ui::widgets::{Host, Input, Ui};
use kvero_ui::window::CursorIcon;

use crate::layout::{self, Body, Layout, Side};

use super::pointer::Capture;

/// Where the window's panes are and what the pointer does over them: the window's size, the
/// dividers between the sidebar, the editor, the results and a chart over its grid, whether the
/// results take the editor's room, where the last frame put each part, and the pointer with the
/// drag it holds. They stand apart as the window's own: they say where things are drawn and
/// what is under the pointer, which a terminal works out its own way (PLAN-TUI section 1), and
/// the dividers take their presses before any pane does.
pub(super) struct Panes {
    w: i32,
    h: i32,
    pub(super) side_split: Splitter,
    pub(super) edit_split: Splitter,
    /// The divider between the chart and the grid under it in the split view.
    pub(super) chart_split: Splitter,
    /// The results pane takes the editor's room (the strip's Maximize); a click in the editor,
    /// or its keys, give it back.
    pub(super) maximized: bool,
    /// The activity bar shows (there is more than one view to pick).
    pub(super) bar: bool,
    /// The sidebar is folded away (Ctrl+B, or a click on the view that shows); its divider
    /// keeps its position for when it comes back.
    pub(super) side_folded: bool,
    /// Where the last frame put each part of the window.
    pub(super) layout: Layout,
    /// What the pointer drags: it takes the moves and the release wherever they are.
    pub(super) capture: Option<Capture>,
    /// Where the pointer is; (-1, -1) before it came over the window.
    pub(super) pointer: (f64, f64),
    /// Whether the pointer's last move was over the band of a running query.
    pub(super) over_band: bool,
}

impl Panes {
    /// The panes as a new window has them, before its first frame: the dividers where the
    /// layout puts them by default, nothing laid out yet.
    pub(super) fn new() -> Panes {
        Panes {
            w: 0,
            h: 0,
            side_split: layout::side_splitter(),
            edit_split: layout::editor_splitter(),
            chart_split: layout::chart_splitter(),
            maximized: false,
            bar: true,
            side_folded: false,
            layout: Layout::default(),
            capture: None,
            pointer: (-1.0, -1.0),
            over_band: false,
        }
    }

    /// The window is `w` by `h` physical pixels now.
    pub(super) fn resize(&mut self, w: u32, h: u32) {
        self.w = w as i32;
        self.h = h as i32;
    }

    /// Lays the window out for the frame about to be drawn, the column under the tabs as
    /// `body` says ([`layout::compute`]); the dividers learn where they are.
    pub(super) fn lay_out(&mut self, ui: &mut Ui, body: Body) -> Layout {
        let side = Side { bar: self.bar, folded: self.side_folded };
        layout::compute(self.w, self.h, ui, side, &mut self.side_split, &mut self.edit_split, &mut self.chart_split, body)
    }

    /// The resize arrow of the divider under the pointer, or of the one being dragged.
    pub(super) fn divider_cursor(&self) -> Option<CursorIcon> {
        self.side_split.cursor_icon().or(self.edit_split.cursor_icon()).or(self.chart_split.cursor_icon())
    }

    /// `input` for the dividers, before any pane: the sidebar's, the editor's, then the chart's.
    /// They take presses a few pixels either side of their line, and the one that takes a press
    /// holds the drag from then on ([`Panes::drag`]): nothing else sees that press. Whether a
    /// divider took the press, and whether one wants a new frame (one lit or put out).
    pub(super) fn divider_input(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> (bool, bool) {
        let press = matches!(input, Input::Press { .. });
        let mut redraw = false;
        for (split, cap) in
            [(&mut self.side_split, Capture::SideSplit), (&mut self.edit_split, Capture::EditSplit), (&mut self.chart_split, Capture::ChartSplit)]
        {
            let r = split.handle(ui, host, input);
            if press && r.handled() {
                self.capture = Some(cap);
                return (true, true);
            }
            redraw |= r.redraw();
        }
        (false, redraw)
    }

    /// A move or the release of the drag that divider `cap` holds. Whether a new frame is
    /// wanted; false for a drag that is not a divider's.
    pub(super) fn drag(&mut self, cap: Capture, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> bool {
        let split = match cap {
            Capture::SideSplit => &mut self.side_split,
            Capture::EditSplit => &mut self.edit_split,
            Capture::ChartSplit => &mut self.chart_split,
            Capture::Editor | Capture::Sidebar | Capture::Viewer | Capture::Messages | Capture::Tabs(_) | Capture::Page => return false,
        };
        split.handle(ui, host, input).redraw()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    use kvero_ui::widgets::MemoryHost;
    use kvero_ui::window::{ModifiersState, MouseButton};

    use super::*;

    fn press(x: f64, y: f64) -> Input {
        Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() }
    }

    /// A press on the sidebar's divider is the divider's: it holds the drag, which moves the
    /// divider by as much as the pointer moves, and the arrow shows meanwhile. A press away from
    /// every divider is left to the panes.
    #[test]
    fn a_divider_takes_a_press_on_its_line_and_holds_the_drag() {
        let Some(mut text) = Text::for_test(14.0) else { return };
        let theme = Theme::default();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut host = MemoryHost::default();
        let mut p = Panes::new();
        p.resize(1280, 800);
        let l = p.lay_out(&mut ui, Body::default());
        assert_eq!(p.divider_input(&mut ui, &mut host, &press(f64::from(l.editor.x + 100), f64::from(l.editor.y + 10))), (false, false));
        assert_eq!(p.capture, None);
        let line = p.side_split.line();
        let (x, y) = (f64::from(line.x), f64::from(line.y + line.h / 2));
        let before = p.side_split.pos;
        assert_eq!(p.divider_input(&mut ui, &mut host, &press(x, y)), (true, true));
        assert_eq!(p.capture, Some(Capture::SideSplit));
        assert_eq!(p.divider_cursor(), Some(CursorIcon::ColResize));
        assert!(p.drag(Capture::SideSplit, &mut ui, &mut host, &Input::PointerMove { x: x + 40.0, y }));
        assert_eq!(p.side_split.pos, before + 40.0);
        assert!(!p.drag(Capture::Editor, &mut ui, &mut host, &Input::PointerMove { x: x + 80.0, y }), "not a divider's");
        assert_eq!(p.side_split.pos, before + 40.0);
    }
}
