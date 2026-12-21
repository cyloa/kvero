//! The sizes of the design's metrics spec, in logical pixels, beside the colours in `theme`.
//! Every size the spec names is here, and every size that several widgets share, each named for
//! what it is for: changing it here changes every place that means the same, and the drawing
//! code says what the number is. A widget's own sizes that the spec does not name are constants
//! in that widget. A literal is left only for a size one spot uses that means nothing elsewhere.
//!
//! The spacing comes from one scale (2, 4, 6, 8, 12, 16, 20), which stays private: a widget
//! asks for the room by its role ([`GAP`], [`PANE_PAD`]), not by its step. Some sizes are off
//! the scale, and are kept as the screens have them (a paragraph's 3 px [`LINE_GAP`], a 7 px
//! [`DOT_SIZE`], a chip's 5 px ends).
//!
//! The spec draws at a 13 px body font ([`BODY_TEXT`]). A bar or row of one line is a [`Bar`]:
//! the spec's height, which it grows past with a larger font so nothing is cut.
//!
//! A length is read through [`Ui::px`](crate::widgets::Ui::px), which rounds to whole physical
//! pixels; a corner radius or an icon's size is multiplied by `Ui::scale`, as the canvas takes
//! it unrounded.

use crate::text::Face;
use crate::widgets::Ui;

// The spacing scale the roles below are made of.
const S1: f32 = 2.0;
const S2: f32 = 4.0;
const S3: f32 = 6.0;
const S4: f32 = 8.0;
const S5: f32 = 12.0;
const S6: f32 = 16.0;
const S7: f32 = 20.0;

// Spacing, by role.

/// The width of an indicator line: a focus ring, an environment's line over a tab, the rail
/// under the tab strip, the result tab's underline, the gutter bar.
pub const ACCENT_LINE: f32 = S1;
/// The room between a label and what it labels, under or beside it: a field's label and its
/// control, a control and its message, a hop and its caption, the buttons of a card's pager.
pub const LABEL_GAP: f32 = S2;
/// The room between a popup's edge (a menu, the completion, the switcher's list) and its rows.
pub const POPUP_PAD: f32 = S2;
/// The room between a mark (a dot, an icon, a chevron's box, a keycap) and the text after it.
pub const MARK_GAP: f32 = S3;
/// The room a row's highlight keeps from a pane's sides: the sidebar's rows, a tree's.
pub const ROW_MARGIN: f32 = S3;
/// The room between things side by side in a row or a footer: a field and the button beside
/// it, the parts of the environment strip, a chip and the text around it, a row's text and its
/// detail at the right.
pub const GAP: f32 = S4;
/// The room between the edge of a control or a cell and the text in it: a text field, a form's
/// choice box, a grid cell, a tooltip.
pub const TEXT_INSET: f32 = S4;
/// The room between the edge of a list's row or a menu's item and its text: a little more than
/// a control's, as the row's highlight is inset as well.
pub const ITEM_INSET: f32 = TEXT_INSET + 2.0;
/// A pane's padding: from the edge of a pane, a bar, a band or a box to what it holds. A tab's
/// padding, the sidebar's left edge, the sides of a panel's header.
pub const PANE_PAD: f32 = S5;
/// The room between the blocks of a panel's body: its message, a code block, a box of facts,
/// the notes.
pub const BLOCK_GAP: f32 = S5;
/// The room between a form's columns and its groups, and above and under a panel's body.
pub const GROUP_GAP: f32 = S6;
/// A panel's side padding (dialog, form dialog, request card).
pub const PANEL_PAD: f32 = S7;
/// The least room left between a panel and the window's sides.
pub const PANEL_MARGIN: f32 = S5;
/// How much further in a row one level deeper starts: a tree's levels, a grouped connection.
pub const INDENT: f32 = 14.0;
/// The room between a column's name and its type: the grid's header, the cell viewer's.
pub const TYPE_GAP: f32 = S3;
/// The room between a title and the subtitle after it, and between a danger panel's icon and
/// its title.
pub const TITLE_GAP: f32 = 10.0;
/// The room between the wrapped lines of a paragraph: a dialog's message and notes, a listing,
/// the schema pane's note, a pin's two lines in the sidebar.
pub const LINE_GAP: f32 = 3.0;
/// The room between the lines of small text stacked in a list: a field's message, a test
/// step's detail, a tooltip, a card's hint.
pub const SMALL_LINE_GAP: f32 = S1;
/// The room inside a box of code (the request card's SQL, a dialog's listing): at its sides,
/// and above and under its lines.
pub const CODE_PAD_X: f32 = 10.0;
pub const CODE_PAD_Y: f32 = S4;
/// The room between a button's ends and its label.
pub const BUTTON_PAD_X: f32 = S5;

// The type scale: the sizes of the faces at the spec's body size, from which every face but
// the editor's and the grid's follows the UI's size (see `text::Face`).

/// The body text.
pub const BODY_TEXT: f32 = 13.0;
/// One step down: secondary text.
pub const SMALL_TEXT: f32 = 12.0;
/// Two steps down: hints, chips, section headers.
pub const TINY_TEXT: f32 = 11.0;
/// The large size: the switcher's query, a dialog's title.
pub const LARGE_TEXT: f32 = 15.0;

// Corners.

/// The switcher's palette and the modal panels.
pub const PANEL_RADIUS: f32 = 8.0;
/// Popups: context menus, the completion popup, a tooltip, the test result box, the find bar.
pub const MENU_RADIUS: f32 = 6.0;
/// A control: a button, a text field, a form's choice box, a box of code.
pub const CONTROL_RADIUS: f32 = 4.0;
/// The highlight under a list row (the sidebar, the switcher, a menu) and a shape set into a
/// row or bar.
pub const ROW_RADIUS: f32 = 4.0;
/// Chips (an environment's word, an error badge, an inline diagnostic), keycaps and a
/// checkbox.
pub const CHIP_RADIUS: f32 = 3.0;

/// A bar or a row of one line: the spec's height at its font, the face of its text, and the
/// room it keeps over that text's line when a larger font needs more than the spec's height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// The height at the spec's font, the least it takes.
    pub least: f32,
    pub face: Face,
    /// The room over the line of `face` with a larger font.
    pub pad: f32,
}

impl Bar {
    /// The bar's height, physical pixels.
    pub fn height(&self, ui: &Ui) -> i32 {
        at_least(ui, self.least, self.face, self.pad)
    }
}

// Bars and rows.

/// How much taller than its line of body text a bar of one line is: the tab bar, the filter
/// strip, the find bar, the strip over an MCP tab's editor.
pub const BAR_PAD: f32 = 14.0;
/// A text field set into a bar (the find bar, the filter strip): the room above and under it,
/// and the least it takes.
pub const BAR_FIELD_INSET: f32 = S2;
pub const BAR_FIELD_MIN_WIDTH: f32 = 40.0;
/// The tab bar. The sidebar's first section header is this bar, so their baselines align.
pub const TAB_BAR: Bar = Bar { least: 32.0, face: Face::Sans, pad: BAR_PAD };
/// An editor tab's width, before and after it shrinks.
pub const TAB_MIN_WIDTH: f32 = 120.0;
pub const TAB_MAX_WIDTH: f32 = 260.0;
/// The sidebar's width to start with.
pub const SIDEBAR_WIDTH: f32 = 256.0;
/// The activity bar left of the sidebar (its views): as wide as one of its buttons, each a
/// square this wide, with its icon this large.
pub const ACTIVITY_WIDTH: f32 = 40.0;
pub const ACTIVITY_ICON: f32 = 18.0;
/// A sidebar section's header, with a one-pixel rule on top (but the first).
pub const SECTION: Bar = Bar { least: 28.0, face: Face::Caps, pad: 12.0 };
/// A sidebar row and a schema tree's.
pub const SIDE_ROW: Bar = Bar { least: 24.0, face: Face::Sans, pad: 9.0 };
/// A line of the editor, and of the request card's SQL.
pub const EDITOR_LINE: Bar = Bar { least: EDITOR_LINE_HEIGHT, face: Face::Mono, pad: 3.0 };
/// The editor line's height at the spec's font; the cell viewer's lines and the messages' are
/// as tall.
pub const EDITOR_LINE_HEIGHT: f32 = 20.0;
/// The strip of result tabs over the grid.
pub const RESULT_STRIP: Bar = Bar { least: 28.0, face: Face::Small, pad: 10.0 };
/// The grid's header and its rows.
pub const GRID_HEADER_HEIGHT: f32 = 24.0;
pub const GRID_ROW_HEIGHT: f32 = 22.0;
/// The status bar.
pub const STATUS_BAR: Bar = Bar { least: 24.0, face: Face::Small, pad: 8.0 };
/// The band over the results while a query runs, and the one under a paused result.
pub const BAND: Bar = Bar { least: 28.0, face: Face::Small, pad: 8.0 };
pub const PAUSED_BAND: Bar = Bar { least: 24.0, face: Face::Small, pad: 8.0 };

// Overlays: one recipe for the switcher, menus, completion and the modal panels.

/// The switcher: its width, its distance from the window's top, its query row, its rows and
/// the footer of keycaps every keyboard overlay ends in.
pub const SWITCHER_WIDTH: f32 = 600.0;
pub const SWITCHER_TOP: f32 = 64.0;
pub const QUERY_ROW: Bar = Bar { least: 44.0, face: Face::Large, pad: 16.0 };
pub const PALETTE_ROW_HEIGHT: f32 = 32.0;
pub const FOOTER_HEIGHT: f32 = 30.0;
/// The completion popup: at most this wide.
pub const COMPLETION_WIDTH: f32 = 360.0;
/// A context menu: at least this wide, its rows this tall.
pub const MENU_MIN_WIDTH: f32 = 200.0;
pub const MENU_ROW: Bar = Bar { least: 26.0, face: Face::Sans, pad: 8.0 };
/// A modal panel's width for prose and fields, for SQL or a key's fingerprint (and the SSH
/// host form), and the most it grows to for a command or a fingerprint to fit whole.
pub const PANEL_WIDTH: f32 = 520.0;
pub const PANEL_WIDE: f32 = 600.0;
pub const PANEL_MAX_WIDTH: f32 = 880.0;
/// A modal panel's header and its footer.
pub const DIALOG_HEADER: f32 = 48.0;
pub const DIALOG_FOOTER: f32 = 52.0;

// Controls and marks.

/// A control: a button, a form's field, a dialog's close button.
pub const CONTROL: Bar = Bar { least: 28.0, face: Face::Sans, pad: 8.0 };
/// The side of a checkbox.
pub const CHECKBOX_SIZE: f32 = 16.0;
/// The side of a small square button set into a row or a header: a connection row's two
/// buttons, the cell viewer's close button.
pub const SMALL_BUTTON: f32 = 20.0;
/// The box a close mark (×) is centred in where it is not a button of its own size: a tab's,
/// the filter strip's, the cell viewer's.
pub const CLOSE_SIZE: f32 = 10.0;
/// How much taller than its line of text a row is where no height above says otherwise: a
/// list's rows unless the list says otherwise, and the one-line strips drawn like them.
pub const ROW_PAD: f32 = 9.0;
/// The side of the coloured dot before a row's text (an environment).
pub const DOT_SIZE: f32 = 7.0;
/// The side of a small dot: a state in the status bar, a history entry, a tab that runs or is
/// unsaved.
pub const SMALL_DOT: f32 = 6.0;
/// The side of an icon of the sheet (see `icons`).
pub const ICON_SIZE: f32 = 12.0;
/// A folding chevron (a tree's, a sidebar header's), and the box it is centred in before the
/// label.
pub const FOLD_CHEVRON: f32 = 6.0;
pub const CHEVRON_BOX: f32 = 10.0;

// Chips and keycaps: a label on a rounded tint or a key's name in a box.

/// The room between a chip's or a keycap's ends and its text.
pub const CHIP_PAD_X: f32 = 5.0;
/// The room a chip or a keycap has above and below its text.
pub const CHIP_PAD_Y: f32 = 1.0;

/// `h` logical pixels, or the line of `face` with `pad` logical pixels to spare when that is
/// taller: a bar or row keeps the spec's height at the default font and grows with a larger one.
pub fn at_least(ui: &Ui, h: f32, face: Face, pad: f32) -> i32 {
    ui.px(h).max(ui.line_h(face) + ui.px(pad))
}
