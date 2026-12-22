//! The filter's field, which the Azure view and the schema pane both have over their trees: what
//! a key does to its text, and how it is drawn. There is no caret to move and no selection: the
//! keyboard stays with the rows, and what is typed there goes to the end of the text.

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::metrics::{GAP, MARK_GAP, PANE_PAD, ROW_RADIUS, SMALL_BUTTON};
use kvero_ui::text::Face;
use kvero_ui::widgets::buttons::control_box;
use kvero_ui::widgets::tree::Tree;
use kvero_ui::widgets::{Host, KeyInput, Ui};
use kvero_ui::window::{Key, NamedKey};

/// The most characters a filter holds.
const LONGEST: usize = 200;

/// The room between the button that empties the filter and the field's end.
const BUTTON_INSET: f32 = 2.0;

/// The caret's width, as a text field's.
const CARET_W: f32 = 2.0;

/// A field narrower than this has no room for its icon beside the text.
const ICON_LEAST: f32 = 96.0;

/// What the button that empties a filter says.
pub(super) const CLEAR_TIP: &str = "Empty the filter (Esc)";

/// The filter `text` after key `k`: with what it types (without Ctrl or Alt), with the first
/// line of the clipboard for Ctrl+V, or without its last character for Backspace while it holds
/// text. `None` for a key it does not take.
pub(super) fn typed(text: &str, host: &mut dyn Host, k: &KeyInput) -> Option<String> {
    let plain = !k.mods.control_key() && !k.mods.alt_key() && !k.mods.super_key();
    let mut out = text.to_string();
    let mut add = |more: &str| {
        let room = LONGEST.saturating_sub(out.chars().count());
        out.extend(more.chars().filter(|c| !c.is_control()).take(room));
    };
    match &k.key {
        Key::Named(NamedKey::Backspace) if !text.is_empty() => {
            out.pop();
        }
        Key::Character(c) if k.mods.control_key() && !k.mods.alt_key() && c.eq_ignore_ascii_case("v") => {
            add(host.paste_text()?.trim().lines().next().unwrap_or_default());
        }
        _ => add(k.text.as_deref().filter(|t| plain && !t.is_empty() && t.chars().all(|c| !c.is_control()))?),
    }
    Some(out)
}

/// The height of the field's row.
pub(super) fn row_height(ui: &Ui) -> i32 {
    Tree::row_height(ui) + ui.px(2.0 * GAP)
}

/// The field in its row `rr`: its text and a button that empties it, or what it filters while
/// empty. While the keys go to it (`lit`) it shows its caret. Where the button is.
pub(super) fn field(c: &mut Canvas, ui: &mut Ui, rr: Rect, text: &str, lit: bool, pointer: (f64, f64)) -> Rect {
    let t = ui.theme;
    let h = ui.line_h(Face::Small) + ui.px(2.0 * GAP);
    let r = Rect::new(rr.x + ui.px(PANE_PAD), rr.y + (rr.h - h) / 2, rr.w - ui.px(2.0 * PANE_PAD), h);
    control_box(c, ui, r, if lit { t.accent } else { t.line_strong }, t.field);
    let mut x = r.x + ui.px(GAP);
    if text.is_empty() || r.w >= ui.px(ICON_LEAST) {
        x = icons::draw_in(c, ui, Icon::Filter, r, x, t.fg_faint) + ui.px(MARK_GAP);
    }
    let y = ui.text_y(r, Face::Small);
    let caret = ui.px(CARET_W).max(1);
    if text.is_empty() {
        if lit {
            c.fill(Rect::new(x, y, caret, ui.line_h(Face::Small)), t.accent);
        }
        let x = if lit { x + 2 * caret } else { x };
        ui.text.draw(c, (x, y), "Type to filter", Face::Small, t.fg_faint, r.right() - ui.px(GAP) - x);
        return Rect::default();
    }
    let b = ui.px(SMALL_BUTTON).min(r.h);
    let clear = Rect::new(r.right() - b - ui.px(BUTTON_INSET), r.y + (r.h - b) / 2, b, b);
    if clear.contains(pointer.0, pointer.1) {
        c.round_rect(clear, ROW_RADIUS * ui.scale, t.lift_on(t.field));
    }
    icons::draw(c, ui, Icon::Close, clear, t.fg_muted);
    // The end of a long text shows, where the caret is.
    let room = Rect::new(x, r.y, (clear.x - ui.px(MARK_GAP) - x).max(0), r.h);
    let w = ui.text.measure(text, Face::Small).ceil() as i32;
    let x = x - (w + caret - room.w).max(0);
    let was = c.narrow_clip(room);
    ui.text.draw(c, (x, y), text, Face::Small, t.fg, w + 1);
    if lit {
        c.fill(Rect::new(x + w, y, caret, ui.line_h(Face::Small)), t.accent);
    }
    c.set_clip(was);
    clear
}
