//! The sidebar, in two zones. On the chrome at the top, what is there whatever tab shows: the
//! connections by group, then Local with the pinned tables (their rows, age and source; a pin
//! under way among them with how far it is, PLAN section 9). Under it, on the editor's
//! surface and under a line in the environment's colour, what belongs to the tab that shows:
//! a header naming the tab and its connection, the last statements run on that connection
//! (section 10), and the connection's schema as a tree (section 6, "Schema cache").
//!
//! Section headers (Connections, History, Schema) are ruled bars in small capitals with a
//! count; groups (a connection group, Local) are quieter labels inside a section. Each folds
//! shut and opens again with a click, Enter, or Left and Right, and which are shut is kept in
//! the session. A pin's row has a second line naming its source; the cursor skips notes and the
//! tab's header.
//!
//! A connection row says where it is used: a tab mark after the name, bright when this tab
//! works on it and faint when another tab does. The connection of this tab is in bold on a
//! neutral band. The row under the cursor or the pointer swaps its engine for two buttons:
//! open here (as Enter) and open in a new tab (as Ctrl+Enter). A double click on a connection
//! opens it in a new tab, with Ctrl in the tab that shows.
//!
//! Each row is as tall as the design has its kind, or as its text needs with a larger font
//! ([`Rows`] lays rows of different heights out). `paint` draws each kind of row, and
//! `schema_pane` is the pane under the list. The list and the tree each scroll on their own.
//! With the focus in the sidebar, Tab moves it between them, as does Down past the list's last
//! row and Up past the tree's first.

use std::collections::BTreeSet;
use std::time::SystemTime;

use kvero_core::config::Connection;
use kvero_engine::{HistoryRun, LOCAL_CONNECTION_ID, PinInfo};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{ACCENT_LINE, Bar, ROW_MARGIN, SECTION, TAB_BAR};
use kvero_ui::text::Face;
use kvero_ui::widgets::list::{ListAction, Look, Rows};
use kvero_ui::widgets::tree::{Tree, TreeAction};
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};
use kvero_ui::window::{Key, MouseButton, NamedKey};

use crate::pins::Pinning;

mod paint;
mod schema_pane;

pub use schema_pane::SchemaPane;

/// A section of the sidebar's list, under a header of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Connections,
    History,
}

impl Section {
    /// The header's text, which shows in capitals.
    fn label(self) -> &'static str {
        match self {
            Section::Connections => "Connections",
            Section::History => "History",
        }
    }

    /// The key the section is folded under in the session.
    fn key(self) -> &'static str {
        match self {
            Section::Connections => "connections",
            Section::History => "history",
        }
    }
}

/// A group inside the Connections section, under a quieter header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Group {
    /// The connections given this group.
    Named(String),
    /// Local and the pinned tables.
    Local,
}

/// A hint in a part of the list that is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    NoConnections,
    NoPins,
    NoHistory,
}

/// One line of the sidebar's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Section(Section),
    Group(Group),
    /// A connection, by its id.
    Conn {
        id: String,
        /// It sits in a group, indented under the group's header.
        grouped: bool,
    },
    Local,
    /// A pinned table, or a pin under way, by its name: its second line names where it came
    /// from.
    Pin(String),
    /// The header of the zone of the tab that shows: its name and its connection.
    ThisTab,
    /// A statement from the history, by its id there.
    History(i64),
    Note(Note),
}

impl Row {
    /// Whether the cursor may rest on the row: not on a note or the tab's header.
    fn selectable(&self) -> bool {
        !matches!(self, Row::Note(_) | Row::ThisTab)
    }

    /// The key a header is folded under; `None` for the rows that are no header.
    fn fold_key(&self) -> Option<String> {
        match self {
            Row::Section(s) => Some(s.key().to_string()),
            Row::Group(Group::Named(g)) => Some(format!("group {g}")),
            Row::Group(Group::Local) => Some("local".to_string()),
            _ => None,
        }
    }

    /// How deep the row sits in the list's outline: the sections and the tab's header at the
    /// top, what a section holds one down, what a group holds two. A header folds the deeper
    /// rows that follow it.
    fn depth(&self) -> usize {
        match self {
            Row::Section(_) | Row::ThisTab => 0,
            Row::Conn { grouped: true, .. } | Row::Local | Row::Pin(_) | Row::Note(Note::NoPins) => 2,
            Row::Group(_) | Row::Conn { grouped: false, .. } | Row::History(_) | Row::Note(_) => 1,
        }
    }

    /// The row's height: the design's at its font, or what its text needs with a larger one.
    fn height(&self, ui: &Ui) -> i32 {
        match self {
            // First in the list, it is as tall as the tab bar beside it, at any font.
            Row::Section(Section::Connections) => TAB_BAR.height(ui),
            Row::Section(Section::History) => section_h(ui),
            Row::Pin(_) => PIN_ROW.height(ui),
            Row::ThisTab => THIS_TAB_ROW.height(ui),
            _ => Tree::row_height(ui),
        }
    }
}

/// A section header's height, the schema pane's as well: 28 at the design's font.
fn section_h(ui: &Ui) -> i32 {
    SECTION.height(ui)
}

/// How far a line of the wheel scrolls the list: a connection's row at the font in use, as a
/// line scrolls the schema tree under it, so a notch moves both by three rows.
fn wheel_line(ui: &Ui) -> i32 {
    Tree::row_height(ui)
}

/// The chrome between the rows above the tab's header and the tab's zone, in logical pixels:
/// the top of that header's row.
const ZONE_GAP: f32 = 6.0;

/// A pin's row of two lines, and the tab's header with the chrome over it.
const PIN_ROW: Bar = Bar { least: 38.0, face: Face::Sans, pad: 22.0 };
const THIS_TAB_ROW: Bar = Bar { least: ZONE_GAP + ACCENT_LINE + 52.0, face: Face::Bold, pad: 44.0 };

/// The pins under way that are no table yet. A pin's name stands for its table whatever its
/// case, as in SQLite: `orders` under way replaces `Orders`.
fn coming<'a>(pins: &'a [PinInfo], pinning: &'a [Pinning]) -> impl Iterator<Item = &'a Pinning> {
    pinning.iter().filter(|j| !pins.iter().any(|p| p.name.eq_ignore_ascii_case(&j.name)))
}

/// What the sidebar asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideAction {
    /// Enter, a double click or a row's button; `alt` for the other place to open it: a new
    /// tab with Ctrl+Enter or the new-tab button, and for a double click on a connection
    /// without Ctrl (with Ctrl the tab that shows).
    Activate(Row, bool),
    /// The context menu for a row, at a point.
    Menu(Row, (i32, i32)),
    /// Delete on a row.
    Delete(Row),
    /// F2 on a row.
    Edit(Row),
    /// The schema tree wants something.
    Tree(TreeAction),
    /// The schema is not loaded and the user asked for it (a click, Enter).
    LoadSchema,
    /// A header was folded shut or opened: the session keeps which.
    Folded,
}

/// A statement of the sidebar's history: its run, and the statement in its line
/// ([`crate::history::one_line`]). The whole statement stays in the file, read when it is
/// opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryLine {
    pub run: HistoryRun,
    pub line: String,
}

/// What the sidebar lists, lent for a frame.
pub struct SideContent<'a> {
    pub conns: &'a [Connection],
    pub pins: &'a [PinInfo],
    /// Pins and refreshes under way.
    pub pinning: &'a [Pinning],
    /// The connection of the active tab: in bold, and named in the tab's header.
    pub active: Option<&'a Connection>,
    /// The active tab's name, for its header.
    pub tab_name: &'a str,
    /// The connections other tabs work on: their rows carry a faint tab mark.
    pub elsewhere: &'a [&'a str],
    /// The connections a tab has a session open on: their dot is filled, the others' hollow.
    pub live: &'a [&'a str],
    /// The statements the history rows stand for.
    pub history: &'a [HistoryLine],
}

/// A row's two buttons as of the last draw: open here, open in a new tab.
#[derive(Clone, Copy, Debug)]
struct RowButtons {
    row: usize,
    here: Rect,
    new_tab: Rect,
}

#[derive(Default)]
pub struct Sidebar {
    /// The rows shown: [`Sidebar::all`] without those under a folded header.
    pub rows: Vec<Row>,
    /// Every row, folded or not.
    all: Vec<Row>,
    /// The keys of the headers folded shut ([`Row::fold_key`], and the schema pane's).
    folded: BTreeSet<String>,
    list: Rows,
    pub focused: bool,
    /// Within the sidebar, the tree has the keys rather than the list.
    pub tree_focused: bool,
    /// The tree's rect as of the last draw.
    tree_rect: Rect,
    /// The schema pane's header as of the last draw.
    schema_head: Rect,
    /// Where the pointer last was, for the wheel.
    pointer: (f64, f64),
    /// The pointer is over the schema pane's header.
    head_hover: bool,
    /// The buttons of the connection row under the cursor or the pointer, as of the last draw.
    buttons: Vec<RowButtons>,
}

impl Sidebar {
    pub fn new() -> Sidebar {
        Sidebar::default()
    }

    /// Lays the rows out again for `conns`, `pins`, the pins under way that are no table yet,
    /// and the `history` of the active connection (`None` when no history is kept), keeping the
    /// cursor on its row.
    pub fn rebuild(&mut self, conns: &[Connection], pins: &[PinInfo], pinning: &[Pinning], history: Option<&[HistoryLine]>) {
        let keep = self.selected().cloned();
        let mut rows = vec![Row::Section(Section::Connections)];
        if conns.is_empty() {
            rows.push(Row::Note(Note::NoConnections));
        }
        rows.extend(conns.iter().filter(|c| c.group.is_none()).map(|c| Row::Conn { id: c.id.clone(), grouped: false }));
        let mut groups: Vec<&str> = Vec::new();
        for c in conns {
            if let Some(g) = c.group.as_deref()
                && !groups.contains(&g)
            {
                groups.push(g);
            }
        }
        for g in groups {
            rows.push(Row::Group(Group::Named(g.to_string())));
            rows.extend(conns.iter().filter(|c| c.group.as_deref() == Some(g)).map(|c| Row::Conn { id: c.id.clone(), grouped: true }));
        }
        rows.push(Row::Group(Group::Local));
        rows.push(Row::Local);
        if pins.is_empty() && coming(pins, pinning).next().is_none() {
            rows.push(Row::Note(Note::NoPins));
        }
        rows.extend(pins.iter().map(|p| &p.name).chain(coming(pins, pinning).map(|j| &j.name)).map(|name| Row::Pin(name.clone())));
        rows.push(Row::ThisTab);
        if let Some(history) = history {
            rows.push(Row::Section(Section::History));
            if history.is_empty() {
                rows.push(Row::Note(Note::NoHistory));
            }
            rows.extend(history.iter().map(|e| Row::History(e.run.id)));
        }
        self.all = rows;
        self.refold(keep);
    }

    /// Shows the rows of [`Sidebar::all`] that no folded header hides, keeping the cursor on
    /// `keep`, or on the header it went under, or else at its place.
    fn refold(&mut self, keep: Option<Row>) {
        self.rows.clear();
        // The headers over the row at hand, by depth: where each is among the rows shown
        // (`None` while it is hidden itself), and whether it is open.
        let mut over: Vec<(Option<usize>, bool)> = Vec::new();
        let mut keep_under = None;
        for row in &self.all {
            over.truncate(row.depth());
            let shown = over.iter().all(|&(at, open)| at.is_some() && open);
            if !shown && keep.as_ref() == Some(row) {
                keep_under = over.iter().rev().find_map(|&(at, _)| at);
            }
            if let Some(key) = row.fold_key() {
                over.push((shown.then_some(self.rows.len()), !self.folded.contains(&key)));
            }
            if shown {
                self.rows.push(row.clone());
            }
        }
        let place = self.list.cursor.filter(|&c| self.rows.get(c).is_some_and(Row::selectable));
        self.list.cursor = keep.and_then(|k| self.rows.iter().position(|r| *r == k)).or(keep_under).or(place);
    }

    fn is_folded(&self, row: &Row) -> bool {
        row.fold_key().is_some_and(|k| self.folded.contains(&k))
    }

    /// The keys of the headers folded shut, for the session.
    pub fn folded(&self) -> Vec<String> {
        self.folded.iter().cloned().collect()
    }

    /// Folds shut the headers under `keys` (as [`Sidebar::folded`] gave them), and opens the others.
    pub fn set_folded(&mut self, keys: &[String]) {
        self.folded = keys.iter().cloned().collect();
        let keep = self.selected().cloned();
        self.refold(keep);
    }

    /// Folds the header in row `i` shut (`Some(true)`), opens it (`Some(false)`) or turns it
    /// over (`None`), and puts the cursor on it. Whether anything changed.
    fn fold(&mut self, i: usize, shut: Option<bool>) -> bool {
        let Some(row) = self.rows.get(i).cloned() else { return false };
        let Some(key) = row.fold_key() else { return false };
        let shut = shut.unwrap_or(!self.folded.contains(&key));
        let changed = if shut { self.folded.insert(key) } else { self.folded.remove(&key) };
        self.refold(Some(row));
        changed
    }

    /// The header row `i` is under: the nearest row above that sits higher in the outline.
    fn header_of(&self, i: usize) -> Option<usize> {
        let depth = self.rows.get(i)?.depth();
        (0..i).rev().find(|&j| self.rows[j].depth() < depth)
    }

    pub fn selected(&self) -> Option<&Row> {
        self.list.cursor.and_then(|c| self.rows.get(c)).filter(|r| r.selectable())
    }

    /// Where `row` is on screen as of the last draw; `None` when it is not listed (folded, or
    /// no such row).
    pub fn row_rect(&self, row: &Row) -> Option<Rect> {
        self.rows.iter().position(|r| r == row).map(|i| self.list.row_rect(i))
    }

    /// Puts the cursor on `row`.
    pub fn select(&mut self, row: &Row) {
        if let Some(i) = self.rows.iter().position(|r| r == row) {
            self.list.cursor = Some(i);
        }
    }

    /// The rows' heights at `ui`'s font.
    fn heights(&self, ui: &Ui) -> Vec<i32> {
        self.rows.iter().map(|row| row.height(ui)).collect()
    }

    /// The list's height in `r` for rows `rows_h` tall in all: what they need, leaving the schema
    /// pane room for a few rows, but never less than half when they need that much. A folded
    /// pane leaves it all but the pane's header.
    fn list_height(&self, ui: &Ui, r: Rect, rows_h: i32) -> i32 {
        let head = section_h(ui);
        if self.schema_folded() {
            return (r.h - head).max(0);
        }
        let need = rows_h + ui.px(6.0);
        let pane_min = head + 6 * Tree::row_height(ui);
        need.min((r.h - pane_min).max(r.h / 2)).max(0)
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, content: SideContent, schema: Option<SchemaPane>, now: SystemTime) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.chrome);
        // The heights at the font in use come first: the list's height is worked out from them.
        let heights = self.heights(ui);
        let list_h = self.list_height(ui, r, heights.iter().sum());
        let list_r = Rect::new(r.x, r.y, r.w, list_h);
        self.list.layout_sized(ui, list_r, wheel_line(ui), heights);
        c.narrow_clip(list_r);
        // Everything from the tab's header down is on the editor's surface.
        if let Some(i) = self.rows.iter().position(|row| *row == Row::ThisTab) {
            let y = paint::zone(ui, r, self.list.row_rect(i)).y;
            c.fill(Rect::new(r.x, y, r.w, r.bottom() - y), t.bg);
        }
        // A note and the tab's header do not light under the pointer.
        if self.list.hover.is_some_and(|h| !self.rows.get(h).is_some_and(Row::selectable)) {
            self.list.hover = None;
        }
        // This tab's connection is on a neutral band.
        let marked = content.active.and_then(|a| {
            self.rows.iter().position(|row| matches!(row, Row::Conn { id, .. } if *id == a.id) || (*row == Row::Local && a.id == LOCAL_CONNECTION_ID))
        });
        let look = Look { focused: self.focused && !self.tree_focused, inset: ROW_MARGIN, gap: false, marked };
        self.buttons.clear();
        let hot = [self.list.cursor, self.list.hover];
        let mut painter =
            paint::Painter { content, rows: &self.rows, folded: &self.folded, hot, side: r, pointer: self.pointer, now, buttons: &mut self.buttons };
        self.list.draw_with(c, ui, look, |c, ui, i, rr, lit| painter.row(c, ui, i, rr, lit));
        c.set_clip(was);
        self.draw_pane(c, ui, Rect::new(r.x, r.y + list_h, r.w, (r.h - list_h).max(0)), schema);
        c.set_clip(was);
    }

    pub fn animating(&self, tree: Option<&Tree>) -> bool {
        self.list.animating() || tree.is_some_and(Tree::animating)
    }

    pub fn animate(&mut self, now: std::time::Instant, tree: Option<&mut Tree>) -> bool {
        let a = self.list.animate(now);
        a | tree.is_some_and(|t| t.animate(now))
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, mut schema: Option<SchemaPane>) -> Reply<SideAction> {
        // Rows rebuilt since the last frame are laid out at the font in use, as a draw would.
        self.list.set_heights(wheel_line(ui), self.heights(ui));
        if let Some(p) = pointer_of(input) {
            self.pointer = p;
        } else if matches!(input, Input::PointerLeft) {
            self.pointer = (-1.0, -1.0);
        }
        let head_hover = self.schema_head.contains(self.pointer.0, self.pointer.1);
        let hover_moved = std::mem::replace(&mut self.head_hover, head_hover) != head_hover;
        match input {
            Input::Key(k) if k.key == Key::Named(NamedKey::Tab) && !k.mods.control_key() => {
                if self.tree_focused {
                    self.tree_focused = false;
                } else {
                    self.focus_tree(schema.as_mut(), ui.now);
                }
                Reply::Redraw
            }
            Input::Key(k) if self.tree_focused => self.pane_key(ui, host, k, input, schema),
            Input::Key(k) => self.list_key(ui, k, schema),
            // A connection row's buttons: open here, or in a new tab.
            Input::Press { x, y, button: MouseButton::Left, .. } if self.buttons.iter().any(|b| b.here.contains(*x, *y) || b.new_tab.contains(*x, *y)) => {
                let b = *self.buttons.iter().find(|b| b.here.contains(*x, *y) || b.new_tab.contains(*x, *y)).expect("found");
                self.tree_focused = false;
                self.list.cursor = Some(b.row);
                match self.rows.get(b.row) {
                    Some(row) => Reply::Action(SideAction::Activate(row.clone(), b.new_tab.contains(*x, *y))),
                    None => Reply::Redraw,
                }
            }
            Input::Press { x, y, button: MouseButton::Left, clicks, .. } if self.schema_head.contains(*x, *y) => self.head_press(*clicks),
            Input::Press { x, y, .. } if self.tree_rect.contains(*x, *y) => self.tree_press(ui, host, input, schema),
            Input::Press { x, y, button: MouseButton::Right, .. } => {
                self.tree_focused = false;
                match self.list.row_at(*x, *y) {
                    Some(i) if self.rows[i].selectable() => {
                        self.list.cursor = Some(i);
                        Reply::Action(SideAction::Menu(self.rows[i].clone(), (*x as i32, *y as i32)))
                    }
                    _ => Reply::Ignored,
                }
            }
            _ => self.pointer_input(ui, host, input, schema, hover_moved),
        }
    }

    /// A key while the list has the keys: the cursor keys over the rows it may rest on (Down
    /// past the last on into the tree), and on a header Enter, Left and Right fold.
    fn list_key(&mut self, ui: &Ui, k: &KeyInput, mut schema: Option<SchemaPane>) -> Reply<SideAction> {
        let rows = &self.rows;
        if let Some(moved) = self.list.key_in(ui, &k.key, &|i| rows.get(i).is_some_and(Row::selectable)) {
            if !moved && k.key == Key::Named(NamedKey::ArrowDown) && schema.is_some() {
                self.focus_tree(schema.as_mut(), ui.now);
                return Reply::Redraw;
            }
            return Reply::changed(moved);
        }
        let (Some(i), Some(row)) = (self.list.cursor, self.selected().cloned()) else { return Reply::Ignored };
        let header = row.fold_key().is_some();
        match &k.key {
            Key::Named(NamedKey::Enter) if header => {
                self.fold(i, None);
                Reply::Action(SideAction::Folded)
            }
            // Left folds an open header, and on any other row goes to its header.
            Key::Named(NamedKey::ArrowLeft) if header && !self.is_folded(&row) => {
                self.fold(i, Some(true));
                Reply::Action(SideAction::Folded)
            }
            Key::Named(NamedKey::ArrowLeft) => match self.header_of(i) {
                Some(h) => {
                    self.list.move_to(h as isize, ui.now);
                    Reply::Redraw
                }
                None => Reply::Ignored,
            },
            Key::Named(NamedKey::ArrowRight) if header && self.is_folded(&row) => {
                self.fold(i, Some(false));
                Reply::Action(SideAction::Folded)
            }
            Key::Named(NamedKey::Enter) => Reply::Action(SideAction::Activate(row, k.mods.control_key())),
            Key::Named(NamedKey::Delete) => Reply::Action(SideAction::Delete(row)),
            Key::Named(NamedKey::F2) => Reply::Action(SideAction::Edit(row)),
            Key::Named(NamedKey::ContextMenu) => {
                let rr = self.list.row_rect(i);
                Reply::Action(SideAction::Menu(row, (rr.x + ui.px(40.0), rr.bottom())))
            }
            _ => Reply::Ignored,
        }
    }

    /// The pointer and the wheel off the buttons, the schema pane's header and a press in the
    /// tree: the wheel goes where the pointer is, moves go to both for their hover, and a press
    /// in the list puts the cursor on its row, turns a header over, or activates a row (a
    /// double click).
    fn pointer_input(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, mut schema: Option<SchemaPane>, hover_moved: bool) -> Reply<SideAction> {
        let over_tree = self.tree_rect.contains(self.pointer.0, self.pointer.1);
        let mut tree_r = Reply::Ignored;
        if let Some(s) = schema.as_mut().filter(|s| s.ready())
            && (over_tree || matches!(input, Input::PointerMove { .. } | Input::PointerLeft | Input::Release { .. }))
        {
            tree_r = Sidebar::tree_reply(s.tree.handle(ui, host, input));
        }
        if over_tree && matches!(input, Input::WheelLines { .. } | Input::WheelPixels { .. }) {
            return tree_r;
        }
        if matches!(input, Input::Press { .. }) {
            self.tree_focused = false;
        }
        let before = self.list.cursor;
        let header = |i: usize| self.rows.get(i).is_some_and(|r| r.fold_key().is_some());
        let selectable = |i: usize| self.rows.get(i).is_some_and(Row::selectable);
        let list_r = match self.list.handle(ui, input) {
            // A click on a header turns it over; the second of a double click is no second
            // turn.
            Some(Reply::Action(ListAction::Select(i))) if header(i) => {
                self.fold(i, None);
                Reply::Action(SideAction::Folded)
            }
            Some(Reply::Action(ListAction::Activate(i))) if header(i) => {
                self.list.cursor = Some(i);
                Reply::Redraw
            }
            Some(Reply::Action(ListAction::Activate(i))) if selectable(i) => {
                self.list.cursor = Some(i);
                let ctrl = matches!(input, Input::Press { mods, .. } if mods.control_key());
                // A double click opens a connection in a new tab, with Ctrl in the tab that
                // shows: Enter keeps "here" and Ctrl+Enter "new", as the switcher has them.
                let row = self.rows[i].clone();
                let alt = if matches!(row, Row::Conn { .. }) { !ctrl } else { ctrl };
                Reply::Action(SideAction::Activate(row, alt))
            }
            Some(Reply::Action(ListAction::Select(i) | ListAction::Activate(i))) => {
                self.list.cursor = if selectable(i) { Some(i) } else { before };
                Reply::Redraw
            }
            Some(r) => r.forget(),
            None => Reply::Ignored,
        };
        match (&list_r, &tree_r) {
            (Reply::Ignored, Reply::Ignored) if hover_moved => Reply::Redraw,
            (Reply::Ignored, _) => tree_r,
            (_, Reply::Redraw) if !matches!(list_r, Reply::Action(_)) => Reply::Redraw,
            _ => list_r,
        }
    }
}

/// The pointer's place in an input, where it has one.
fn pointer_of(input: &Input) -> Option<(f64, f64)> {
    match input {
        Input::PointerMove { x, y } | Input::Press { x, y, .. } | Input::Release { x, y, .. } => Some((*x, *y)),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
