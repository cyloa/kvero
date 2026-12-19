//! The activity bar (PLAN-AZURE-VIEW section 3): a narrow strip of icons at the window's far
//! left, as in VS Code, that switches what the sidebar's upper zone shows. Top down: the
//! Connections view, then the Azure view (unless a setting hides it). The view that shows has
//! the accent bar on its left edge and its icon in the text colour, the others are muted, and the
//! one under the pointer lights. A click on another view shows it; a click on the view that
//! shows folds the sidebar away, and another click brings it back. With one view only, the bar
//! is not drawn at all.
//!
//! The bar takes no keyboard focus: its views have keys of their own (Ctrl+Shift+B,
//! Ctrl+Shift+M), as does folding (Ctrl+B).

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{ACCENT_LINE, ACTIVITY_ICON, ACTIVITY_WIDTH, ROW_RADIUS};
use kvero_ui::widgets::Ui;

use crate::sidebar::View;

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

/// The bar as the last frame drew it: where each view's button is, and which the pointer is
/// over.
#[derive(Clone, Debug, Default)]
pub struct ActivityBar {
    buttons: Vec<(View, Rect)>,
    hover: Option<View>,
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
        for (i, &v) in views.iter().enumerate() {
            let b = Rect::new(r.x, r.y + i as i32 * side, side, side);
            let active = v == shown && !folded;
            if self.hover == Some(v) {
                let inset = ui.px(4.0);
                c.round_rect(b.inset(inset, inset), ROW_RADIUS * ui.scale, t.hover);
            }
            if active {
                c.fill(Rect::new(b.x, b.y, ui.px(ACCENT_LINE), b.h), t.accent);
            }
            let ink = if active || self.hover == Some(v) { t.fg } else { t.fg_faint };
            icons::draw_sized(c, ui, v.icon(), b, ACTIVITY_ICON, ink);
            self.buttons.push((v, b));
        }
        c.set_clip(was);
    }

    /// The view whose button is at (x, y), as last drawn.
    pub fn hit(&self, x: f64, y: f64) -> Option<View> {
        self.buttons.iter().find(|(_, b)| b.contains(x, y)).map(|(v, _)| *v)
    }

    /// The pointer moved to (x, y): the button under it lights. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// What the button at (x, y) shows once the pointer rests on it: the view's name and key.
    pub fn tip(&self, x: f64, y: f64) -> Option<String> {
        self.hit(x, y).map(|v| format!("{} ({})", v.label(), v.shortcut()))
    }
}
