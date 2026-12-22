//! The activity bar (PLAN-AZURE-VIEW section 3): a narrow strip of icons at the window's far
//! left, as in VS Code, that switches what the sidebar's upper zone shows. Top down: the
//! Connections view, then the Azure view (unless a setting hides it). The view that shows has
//! the accent bar on its left edge and its icon in the text colour, the others are muted, and the
//! one under the pointer lights. A click on another view shows it; a click on the view that
//! shows folds the sidebar away, and another click brings it back. With one view only, the bar
//! is not drawn at all.
//!
//! At its foot, apart from the views, are two buttons for the window as a whole: every key at a
//! glance, and the settings. A bar too short for them under the views leaves them out.
//!
//! The bar takes no keyboard focus: its views have keys of their own (Ctrl+Shift+B,
//! Ctrl+Shift+M), as do folding (Ctrl+B) and the two at the foot (Shift+F1, Ctrl+,).

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{ACCENT_LINE, ACTIVITY_ICON, ACTIVITY_WIDTH, ROW_RADIUS};
use kvero_ui::widgets::Ui;

use crate::keymap::Action;
use crate::sidebar::View;

/// The buttons at the bar's foot, top down: each does what its key does.
const FOOT: [Button; 2] = [Button::Does(Action::Keys), Button::Does(Action::Settings)];

/// What a button of the bar is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    View(View),
    /// It does what the action's key does.
    Does(Action),
}

impl Button {
    fn icon(self) -> Icon {
        match self {
            Button::View(v) => v.icon(),
            Button::Does(Action::Keys) => Icon::Keyboard,
            Button::Does(_) => Icon::Gear,
        }
    }

    /// Its name and its key, as its tooltip says them.
    fn tip(self) -> String {
        match self {
            Button::View(v) => format!("{} ({})", v.label(), v.shortcut()),
            Button::Does(Action::Keys) => "Keyboard shortcuts (Shift+F1)".into(),
            Button::Does(_) => "Settings (Ctrl+,)".into(),
        }
    }
}

impl View {
    /// The view's icon in the bar.
    pub fn icon(self) -> Icon {
        match self {
            View::Connections => Icon::Database,
            View::Azure => Icon::Cloud,
        }
    }

    /// The key that shows the view, as its tooltip names it.
    pub fn shortcut(self) -> &'static str {
        match self {
            View::Connections => "Ctrl+Shift+B",
            View::Azure => "Ctrl+Shift+M",
        }
    }
}

/// The bar as the last frame drew it: where each button is, and which the pointer is over.
#[derive(Clone, Debug, Default)]
pub struct ActivityBar {
    buttons: Vec<(Button, Rect)>,
    hover: Option<Button>,
}

impl ActivityBar {
    /// The views the bar offers: Connections, and Azure unless `azure` (the `[azure] view`
    /// setting) hides it. The bar shows only with more than one.
    pub fn views(azure: bool) -> Vec<View> {
        let mut v = vec![View::Connections];
        if azure {
            v.push(View::Azure);
        }
        v
    }

    /// Draws the bar in `r` with `views`, `shown` the one the sidebar shows (lit as such unless
    /// the sidebar is `folded` away).
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, views: &[View], shown: View, folded: bool) {
        let t = ui.theme;
        self.buttons.clear();
        if r.is_empty() {
            return;
        }
        let was = c.narrow_clip(r);
        c.fill(r, t.chrome);
        // The line between the bar and the sidebar, as between two panes.
        c.fill(Rect::new(r.right() - 1, r.y, 1, r.h), t.line);
        let side = ui.px(ACTIVITY_WIDTH).min(r.w);
        let at = |y: i32| Rect::new(r.x, y, side, side);
        let views_end = r.y + views.len() as i32 * side;
        let foot = r.bottom() - FOOT.len() as i32 * side;
        let top = views.iter().enumerate().map(|(i, &v)| (Button::View(v), at(r.y + i as i32 * side)));
        let bottom = FOOT.into_iter().enumerate().filter(|_| foot >= views_end).map(|(i, b)| (b, at(foot + i as i32 * side)));
        for (what, b) in top.chain(bottom) {
            let active = what == Button::View(shown) && !folded;
            if self.hover == Some(what) {
                let inset = ui.px(4.0);
                c.round_rect(b.inset(inset, inset), ROW_RADIUS * ui.scale, t.hover);
            }
            if active {
                c.fill(Rect::new(b.x, b.y, ui.px(ACCENT_LINE), b.h), t.accent);
            }
            let ink = if active || self.hover == Some(what) { t.fg } else { t.fg_faint };
            icons::draw_sized(c, ui, what.icon(), b, ACTIVITY_ICON, ink);
            self.buttons.push((what, b));
        }
        c.set_clip(was);
    }

    /// The button at (x, y), as last drawn.
    pub fn hit(&self, x: f64, y: f64) -> Option<Button> {
        self.buttons.iter().find(|(_, r)| r.contains(x, y)).map(|(b, _)| *b)
    }

    /// Where `button` was last drawn, for tests.
    pub fn rect(&self, button: Button) -> Option<Rect> {
        self.buttons.iter().find(|(b, _)| *b == button).map(|(_, r)| *r)
    }

    /// The pointer moved to (x, y): the button under it lights. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// What the button at (x, y) shows once the pointer rests on it: its name and key.
    pub fn tip(&self, x: f64, y: f64) -> Option<String> {
        self.hit(x, y).map(Button::tip)
    }
}
