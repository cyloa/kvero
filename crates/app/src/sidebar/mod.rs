//! The sidebar, in two zones. On the chrome at the top, what is there whatever tab shows, as the
//! activity bar's view picks it ([`View`], PLAN-AZURE-VIEW section 3): in the Connections view
//! the connections by group, then Local with the pinned tables (their rows, age and source; a
//! pin under way among them with how far it is, PLAN section 9); in the Azure view what the
//! Azure CLI is signed in to. Under it, whichever view shows, on the editor's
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
//! The Connections header has a "+" that adds a connection, and a list without any says what
//! one is for, over a button that does the same. The menu of the header, of a group and of the
//! empty part of the list offers it too.
//!
//! A connection row says where it is used: its dot is filled while a tab has a session on it and
//! hollow while none has, and a tab mark after the name is bright when this tab works on it and
//! faint when another tab does. The connection of this tab is in bold on a
//! neutral band. The row under the cursor or the pointer swaps its engine for two buttons:
//! open here (as Enter) and open in a new tab (as Ctrl+Enter). A double click on a connection
//! opens it in a new tab, with Ctrl in the tab that shows.
//!
//! Each row is as tall as the design has its kind, or as its text needs with a larger font
//! ([`Rows`] lays rows of different heights out). `paint` draws each kind of row, and
//! `schema_pane` is the pane under the list. The list and the tree each scroll on their own. In
//! the Azure view the list is in parts ([`stack`]): its header with the filter stays at the top
//! and the tab's header under it, and the tree and the history scroll between and under them.
//! With the focus in the sidebar, Tab moves it between list and tree, as does Down past the
//! list's last row and Up past the tree's first. What is typed there filters the Azure view or
//! the schema tree, each by a filter of its own ([`filter`]).

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::SystemTime;

use kvero_core::config::Connection;
use kvero_engine::{HistoryRun, LOCAL_CONNECTION_ID, PinInfo};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{ACCENT_LINE, Bar, ROW_MARGIN, SECTION, TAB_BAR};
use kvero_ui::text::Face;
use kvero_ui::widgets::list::{ListAction, Look};
use kvero_ui::widgets::tree::{Tree, TreeAction};
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};
use kvero_ui::window::{Key, MouseButton, NamedKey};

use crate::pins::Pinning;

mod azure;
mod filter;
mod paint;
mod schema_pane;
mod stack;

pub use azure::{AzKind, AzLook, AzMark, AzNode, AzRow, shared_start};
pub use schema_pane::SchemaPane;
use stack::Stack;

/// What the sidebar's upper zone shows, as the activity bar picks it. The tab's zone under it
/// is the same in every view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// The profiles of `connections.toml` by group, then Local and the pins.
    #[default]
    Connections,
    /// What the Azure CLI is signed in to: subscriptions, App Insights resources, SQL servers.
    Azure,
}

impl View {
    /// What the activity bar's tooltip calls it.
    pub fn label(self) -> &'static str {
        match self {
            View::Connections => "Connections",
            View::Azure => "Azure",
        }
    }

    /// The key the session keeps it by.
    pub fn key(self) -> &'static str {
        match self {
            View::Connections => "connections",
            View::Azure => "azure",
        }
    }

    /// The view the session names by `key`.
    pub fn parse(key: &str) -> Option<View> {
        [View::Connections, View::Azure].into_iter().find(|v| v.key() == key)
    }

    /// Where the view's rows stand in [`Sidebar::cursors`].
    fn slot(self) -> usize {
        match self {
            View::Connections => 0,
            View::Azure => 1,
        }
    }
}

/// A section of the sidebar's list, under a header of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Connections,
    /// The Azure view's header: its name, with its buttons at the right. It does not fold.
    Azure,
    History,
}

impl Section {
    /// The header's text, which shows in capitals.
    fn label(self) -> &'static str {
        match self {
            Section::Connections => "Connections",
            Section::Azure => "Azure",
            Section::History => "History",
        }
    }

    /// The key the section is folded under in the session; `None` for one that does not fold.
    fn key(self) -> Option<&'static str> {
        match self {
            Section::Connections => Some("connections"),
            Section::Azure => None,
            Section::History => Some("history"),
        }
    }
}

/// A paragraph where there is nothing to list: what a connection is for, or in the Azure view
/// what it lists and what keeps it from listing. Wrapped to the sidebar's width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// `connections.toml` has none yet.
    NoConnections,
    /// Before the user said to use the Azure CLI: what the view does, and what it never does.
    AzureNotSetUp,
    /// A listing runs, and nothing is listed yet.
    Listing,
    /// Nothing was listed yet, and no listing runs: with `refresh_after = 0` the view lists by
    /// hand only.
    NotListed,
    /// `az account list` printed `[]`.
    NotSignedIn,
    /// Signed in, and nothing to list.
    NothingListed,
    /// Every subscription listed is hidden: where to show them again.
    AllHidden,
    /// The filter takes nothing that is listed.
    NoMatch,
    /// The Azure CLI could not be run, or its list read: its words.
    Failed(String),
}

impl Message {
    pub fn text(&self) -> &str {
        match self {
            Message::NoConnections => "No connections yet. Add one to run queries on your database.",
            Message::AzureNotSetUp => {
                "Kvero lists the subscriptions, App Insights resources and SQL databases the Azure CLI is signed in to. It reads nothing else, and changes nothing in Azure."
            }
            Message::Listing => "Asking the Azure CLI and Azure Resource Graph…",
            Message::NotListed => "Nothing is listed yet. Refresh asks the Azure CLI and Azure Resource Graph.",
            Message::NotSignedIn => "The Azure CLI is not signed in. Run `az login` in a terminal, then Refresh.",
            Message::NoMatch => "Nothing listed matches. Esc empties the filter.",
            Message::NothingListed => {
                "Nothing to list: the Azure CLI's subscriptions hold no App Insights resource or SQL database. A subscription granted since the last `az login` needs it again."
            }
            Message::AllHidden => "Everything listed is hidden. The menu at the top right of this view shows it again.",
            Message::Failed(e) => e,
        }
    }

    /// Whether it says something failed.
    pub fn is_error(&self) -> bool {
        matches!(self, Message::Failed(_))
    }
}

/// A button that stands as a row of its own: Enter or a click presses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Under the message that there are no connections; the "+" of their header does the same.
    NewConnection,
    /// The opt-in (PLAN-AZURE-VIEW section 3): sets the view up and lists at once.
    UseAzureCli,
    /// Copies the command that signs the Azure CLI in, under the message that it is not.
    CopySignIn,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Button::NewConnection => "New connection…",
            Button::UseAzureCli => "Use the Azure CLI",
            Button::CopySignIn => "Copy az login",
        }
    }

    /// What it does and its key, for its tooltip, where the label does not say it all.
    fn tip(self) -> Option<&'static str> {
        match self {
            Button::NewConnection => Some("Add a connection (Ctrl+N)"),
            Button::UseAzureCli | Button::CopySignIn => None,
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
    /// A paragraph, as tall as its lines at the sidebar's width.
    Message(Message),
    Button(Button),
    /// The Azure view's filter field.
    AzFilter,
    /// A row of the Azure view's tree.
    Az(AzRow),
}

impl Row {
    /// Whether the cursor may rest on the row: not on a note, a paragraph or the tab's header.
    fn selectable(&self) -> bool {
        !matches!(self, Row::Note(_) | Row::ThisTab | Row::Message(_) | Row::AzFilter)
    }

    /// The key a header is folded under; `None` for the rows that are no header.
    fn fold_key(&self) -> Option<String> {
        match self {
            Row::Section(s) => s.key().map(str::to_string),
            Row::Group(Group::Named(g)) => Some(format!("group {g}")),
            Row::Group(Group::Local) => Some("local".to_string()),
            Row::Az(r) => r.node.open_key(),
            _ => None,
        }
    }

    /// How deep the row sits in the list's outline: the sections and the tab's header at the
    /// top, what a section holds one down, what a group holds two. A header folds the deeper
    /// rows that follow it.
    fn depth(&self) -> usize {
        match self {
            Row::Az(r) => usize::from(r.depth),
            Row::Section(_) | Row::ThisTab => 0,
            Row::Conn { grouped: true, .. } | Row::Local | Row::Pin(_) | Row::Note(Note::NoPins) => 2,
            Row::Group(_) | Row::Conn { grouped: false, .. } | Row::History(_) | Row::Note(_) | Row::Message(_) | Row::Button(_) | Row::AzFilter => 1,
        }
    }

    /// The row's height in a sidebar `width` wide: the design's at its font, or what its text
    /// needs with a larger one; a paragraph's, its lines at that width.
    fn height(&self, ui: &mut Ui, width: i32) -> i32 {
        match self {
            // First in the list, it is as tall as the tab bar beside it, at any font.
            Row::Section(Section::Connections | Section::Azure) => TAB_BAR.height(ui),
            Row::Section(Section::History) => section_h(ui),
            Row::Pin(_) => PIN_ROW.height(ui),
            Row::ThisTab => THIS_TAB_ROW.height(ui),
            Row::Message(m) => paint::message_height(ui, m, width),
            Row::AzFilter => filter::row_height(ui),
            Row::Button(_) => kvero_ui::widgets::buttons::ButtonRow::<()>::height(ui) + ui.px(2.0 * kvero_ui::metrics::GAP),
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

/// The room under the list's last row, in logical pixels.
const LIST_END: f32 = 6.0;

/// How many rows of the history a long Azure tree leaves room for, under the history's header.
const HISTORY_LEAST: i32 = 3;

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
    /// Refresh on the Azure view's header, or asked on a row of its tree.
    Refresh(Row),
    /// Stop on the Azure view's header, where Refresh is while nothing is listed.
    StopListing,
    /// The Azure view's filter changed.
    Filter,
    /// The schema tree's filter changed: what it looks through may want loading.
    SchemaFilter,
}

/// A statement of the sidebar's history: its run, and the statement in its line
/// ([`crate::history::one_line`]). The whole statement stays in the file, read when it is
/// opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryLine {
    pub run: HistoryRun,
    pub line: String,
}

/// What the pointer resting on the sidebar's list says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideTip {
    Text(String),
    /// The whole statement of a history row, by its id: the file has it, the row only its line.
    Statement(i64),
}

/// What the sidebar lists, lent for a frame.
pub struct SideContent<'a> {
    pub conns: &'a [Connection],
    pub pins: &'a [PinInfo],
    /// Pins and refreshes under way.
    pub pinning: &'a [Pinning],
    /// The connection of the active tab: in bold, and named in the tab's header.
    pub active: Option<&'a Connection>,
    /// The active tab has a session on it: the header's dot is filled.
    pub active_live: bool,
    /// The active tab's name, for its header.
    pub tab_name: &'a str,
    /// The connections other tabs work on: their rows carry a faint tab mark.
    pub elsewhere: &'a [&'a str],
    /// The connections a tab has a session open on, and Local: their dot is filled, the
    /// others' hollow.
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

/// What a frame drew that a tooltip explains: the marks after the connections' names, and the
/// names it had no room for, each by its row.
#[derive(Debug, Default)]
struct Told {
    marks: Vec<(usize, Rect, &'static str)>,
    cut: Vec<(usize, String)>,
}

#[derive(Default)]
pub struct Sidebar {
    /// What the upper zone shows.
    view: View,
    /// `connections.toml` sets the Azure view up ([`Sidebar::set_azure_set_up`]).
    azure_set_up: bool,
    /// The Azure view's rows as the app built them, with how each looks, and what it says
    /// over them ([`Sidebar::set_azure`]).
    azure_rows: Vec<Row>,
    azure_looks: HashMap<AzNode, AzLook>,
    azure_notes: Vec<Message>,
    /// A listing runs: the header says so, with Stop in Refresh's place.
    azure_listing: bool,
    /// How old what is listed is: when the oldest part of it answered.
    azure_at: Option<SystemTime>,
    /// The keys of the Azure view's headers that are open: they start folded.
    opened: BTreeSet<String>,
    /// The header opened last, for the app to refresh its part if it is stale.
    just_opened: Option<AzNode>,
    /// The Azure view's filter.
    filter: String,
    /// The cursor goes to the Azure view's first row that opens something (with a filter, the
    /// best match) once there is one: the view shows for the first time, or the filter changed.
    /// A key that moves the cursor and a click end it.
    seek: bool,
    /// The Azure view's header's Refresh and menu buttons, and the one that empties the filter,
    /// as of the last draw.
    refresh: Rect,
    more: Rect,
    clear: Rect,
    /// The "+" on the Connections header, as of the last draw; empty in the Azure view.
    add: Rect,
    /// The button that stands as a row, as of the last draw.
    button: Rect,
    /// The row the cursor was on in each view, for coming back to it ([`View::slot`]).
    cursors: [Option<Row>; 2],
    /// The width of the last draw: a paragraph's height follows it.
    width: i32,
    /// The rows shown: [`Sidebar::all`] without those under a folded header.
    pub rows: Vec<Row>,
    /// Every row, folded or not.
    all: Vec<Row>,
    /// The keys of the headers folded shut ([`Row::fold_key`], and the schema pane's).
    folded: BTreeSet<String>,
    list: Stack,
    pub focused: bool,
    /// Within the sidebar, the tree has the keys rather than the list.
    pub tree_focused: bool,
    /// The tree's rect as of the last draw.
    tree_rect: Rect,
    /// The schema pane's header as of the last draw.
    schema_head: Rect,
    /// The schema tree's filter and the button that empties it, as of the last draw; empty while
    /// they do not show.
    schema_field: Rect,
    schema_clear: Rect,
    /// The empty filter of the schema tree was clicked into: it shows its caret until the keys do
    /// something else.
    schema_asked: bool,
    /// Where the pointer last was, for the wheel.
    pointer: (f64, f64),
    /// The row the cursor goes to at the next rebuild: the one it was on when the view that
    /// now shows last showed.
    pending_cursor: Option<Row>,
    /// The pointer is over the schema pane's header, or the button that empties its filter.
    pane_hover: [bool; 2],
    /// The buttons of the connection row under the cursor or the pointer, as of the last draw.
    buttons: Vec<RowButtons>,
    /// What the last draw left for tooltips to say.
    told: Told,
}

impl Sidebar {
    pub fn new() -> Sidebar {
        Sidebar { width: crate::layout::side_splitter().pos as i32, ..Sidebar::default() }
    }

    /// Whether `connections.toml` sets the Azure view up: without it the view offers the
    /// opt-in. The rows are the caller's to build again.
    pub fn set_azure_set_up(&mut self, set_up: bool) {
        self.azure_set_up = set_up;
    }

    /// The Azure view's rows, how each looks, the paragraphs over them, whether a listing runs,
    /// and since when what is listed stands. The rows are the caller's to build again
    /// ([`Sidebar::rebuild`]).
    pub fn set_azure(&mut self, rows: Vec<(AzRow, AzLook)>, notes: Vec<Message>, listing: bool, at: Option<SystemTime>) {
        self.azure_looks.clear();
        self.azure_rows.clear();
        for (row, look) in rows {
            self.azure_looks.insert(row.node.clone(), look);
            self.azure_rows.push(Row::Az(row));
        }
        self.azure_notes = notes;
        self.azure_listing = listing;
        self.azure_at = at;
    }

    /// How the Azure view's row of `node` looks, as the app last built it.
    pub fn azure_look(&self, node: &AzNode) -> Option<&AzLook> {
        self.azure_looks.get(node)
    }

    /// The Azure view's filter.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether the filter picks the rows of the Azure view; one of spaces alone does not.
    fn filtering(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    /// Empties the Azure view's filter (Esc). Whether it held text, in the view that shows.
    pub fn clear_filter(&mut self) -> bool {
        if self.view != View::Azure || self.filter.is_empty() {
            return false;
        }
        self.filter.clear();
        self.seek = false;
        // The row it found is under its header now, wherever that is.
        self.list.show_cursor();
        true
    }

    /// The keys of the Azure view's open headers, for the session.
    pub fn opened(&self) -> Vec<String> {
        self.opened.iter().cloned().collect()
    }

    /// Opens the Azure view's headers under `keys` (as [`Sidebar::opened`] gave them).
    pub fn set_opened(&mut self, keys: &[String]) {
        self.opened = keys.iter().filter(|k| k.starts_with(azure::OPEN)).cloned().collect();
    }

    /// Whether the Azure view's header of `node` is open.
    pub fn is_open(&self, node: &AzNode) -> bool {
        node.open_key().is_some_and(|k| self.opened.contains(&k))
    }

    /// The header opened since the last ask.
    pub fn take_opened(&mut self) -> Option<AzNode> {
        self.just_opened.take()
    }

    /// The connection a header row also opens, as its resource's row: a managed instance's, on
    /// the whole instance.
    fn opens(&self, row: &Row) -> Option<Row> {
        let Row::Az(r) = row else { return None };
        let conn = self.azure_looks.get(&r.node).filter(|_| matches!(r.node, AzNode::Server(..)))?.conn.as_ref()?;
        Some(Row::Az(AzRow { node: AzNode::Resource(conn.id.clone()), depth: r.depth }))
    }

    /// Whether something at (x, y) may have a tooltip: a row, or a button of a header. What it
    /// says is only known once the row under the pointer was drawn ([`Sidebar::tip`]): its
    /// buttons show then, and cut its name further.
    pub fn may_tip(&self, x: f64, y: f64) -> bool {
        self.schema_clear.contains(x, y) || !self.over_tree(x, y) && self.list.row_at(x, y).is_some()
    }

    /// What the pointer resting at (x, y) on the list says: what a button does, what a mark
    /// means, a name the row has no room for, a history row's whole statement, and on a row of
    /// the Azure view what its marks and its ink stand for.
    pub fn tip(&self, x: f64, y: f64) -> Option<SideTip> {
        if self.schema_clear.contains(x, y) {
            return Some(SideTip::Text(filter::CLEAR_TIP.to_string()));
        }
        let i = self.list.row_at(x, y)?;
        if let Some(says) = self.button_tip(i, x, y) {
            return Some(SideTip::Text(says));
        }
        if let Some((.., says)) = self.told.marks.iter().find(|(row, at, _)| *row == i && at.contains(x, y)) {
            return Some(SideTip::Text(says.to_string()));
        }
        match self.rows.get(i)? {
            Row::History(id) => Some(SideTip::Statement(*id)),
            Row::Az(r) => self.azure_looks.get(&r.node)?.tip.clone().map(SideTip::Text),
            _ => self.told.cut.iter().find(|(row, _)| *row == i).map(|(_, whole)| SideTip::Text(whole.clone())),
        }
    }

    /// What the button at (x, y) in row `i` does, and its key.
    fn button_tip(&self, i: usize, x: f64, y: f64) -> Option<String> {
        if self.add.contains(x, y) {
            return Some("New connection (Ctrl+N)".to_string());
        }
        if let Some(Row::Button(b)) = self.rows.get(i).filter(|_| self.button.contains(x, y)) {
            return b.tip().map(str::to_string);
        }
        if let Some(b) = self.buttons.iter().find(|b| b.row == i) {
            if b.here.contains(x, y) {
                return Some("Open in this tab (Enter)".to_string());
            }
            if b.new_tab.contains(x, y) {
                return Some("Open in a new tab (Ctrl+Enter)".to_string());
            }
        }
        if self.refresh.contains(x, y) {
            return Some(if self.azure_listing { "Stop listing: what came so far stays" } else { "List everything again" }.to_string());
        }
        if self.clear.contains(x, y) {
            return Some(filter::CLEAR_TIP.to_string());
        }
        if self.more.contains(x, y) {
            return Some("What the view shows, what is hidden, and settings for everything listed".to_string());
        }
        None
    }

    /// What the upper zone shows.
    pub fn view(&self) -> View {
        self.view
    }

    /// Shows `view` in the upper zone, the cursor where it was when that view last showed. The
    /// first time it goes to the view's header, and in the Azure view on to what opens
    /// something: the opt-in, or the first row once something is listed. The rows are the
    /// caller's to build again ([`Sidebar::rebuild`]).
    pub fn set_view(&mut self, view: View) {
        if view == self.view {
            return;
        }
        self.cursors[self.view.slot()] = self.selected().cloned();
        self.view = view;
        self.list.cursor = None;
        let header = Row::Section(match view {
            View::Connections => Section::Connections,
            View::Azure => Section::Azure,
        });
        let was = self.cursors[view.slot()].clone().unwrap_or(header.clone());
        self.seek = view == View::Azure && was == header;
        self.pending_cursor = Some(was);
    }

    /// Lays the rows out again for `conns`, `pins`, the pins under way that are no table yet,
    /// and the `history` of the active connection (`None` when no history is kept), keeping the
    /// cursor on its row. The upper zone holds the rows of the view that shows.
    pub fn rebuild(&mut self, conns: &[Connection], pins: &[PinInfo], pinning: &[Pinning], history: Option<&[HistoryLine]>) {
        let keep = self.pending_cursor.take().or_else(|| self.selected().cloned());
        let on_button = matches!(keep, Some(Row::Button(_)));
        let mut rows = match self.view {
            View::Connections => connection_rows(conns, pins, pinning),
            View::Azure if !self.azure_set_up => vec![Row::Section(Section::Azure), Row::Message(Message::AzureNotSetUp), Row::Button(Button::UseAzureCli)],
            View::Azure => {
                let mut rows = vec![Row::Section(Section::Azure)];
                if !self.azure_rows.is_empty() || !self.filter.is_empty() {
                    rows.push(Row::AzFilter);
                }
                for note in &self.azure_notes {
                    rows.push(Row::Message(note.clone()));
                    if *note == Message::NotSignedIn {
                        rows.push(Row::Button(Button::CopySignIn));
                    }
                }
                rows.extend(self.azure_rows.iter().cloned());
                rows
            }
        };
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
        // A button pressed for good makes way for what it brought.
        self.seek |= on_button && !matches!(self.selected(), Some(Row::Button(_)));
        if self.seek && self.view == View::Azure {
            match self.first_to_open() {
                Some(i) => {
                    self.list.put(i);
                    self.seek = false;
                }
                // Nothing matches: on the view's header, not on what came into the row's place.
                None if self.filtering() => self.list.put(0),
                None => {}
            }
        }
    }

    /// The Azure view's row that Enter opens what is looked for on: with a filter the best match,
    /// the first of equals and not the headers over it, else the first row of the tree, or a
    /// button where there is none.
    fn first_to_open(&self) -> Option<usize> {
        let opens = |r: &Row| matches!(r, Row::Az(AzRow { node: AzNode::Resource(_), .. })) || self.opens(r).is_some();
        let matched = |r: &Row| if let Row::Az(a) = r { self.azure_looks.get(&a.node).and_then(|l| l.matched) } else { None };
        // The last of equals from the end is the first of them.
        let best = || self.rows.iter().enumerate().rev().filter(|(_, r)| opens(r)).max_by_key(|(_, r)| matched(r)).map(|(i, _)| i);
        let found = if self.filtering() { best() } else { None };
        found.or_else(|| self.rows.iter().position(|r| matches!(r, Row::Az(_)))).or_else(|| self.rows.iter().position(|r| matches!(r, Row::Button(_))))
    }
}

/// The Connections view's rows: the profiles without a group, then each group's, then Local
/// with the pins and the pins under way.
fn connection_rows(conns: &[Connection], pins: &[PinInfo], pinning: &[Pinning]) -> Vec<Row> {
    let mut rows = vec![Row::Section(Section::Connections)];
    if conns.is_empty() {
        rows.extend([Row::Message(Message::NoConnections), Row::Button(Button::NewConnection)]);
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
    rows
}

impl Sidebar {
    /// Shows the rows of [`Sidebar::all`] that no folded header hides, keeping the cursor on
    /// `keep`, or on the header it went under, or else at its place, or the nearest above it
    /// that takes the cursor: the keys go on from there when the last row of a view goes.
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
                over.push((shown.then_some(self.rows.len()), self.key_open(&key)));
            } else if row.depth() == 0 {
                // A header that does not fold (the Azure view's) holds the rows under it open.
                over.push((shown.then_some(self.rows.len()), true));
            }
            if shown {
                self.rows.push(row.clone());
            }
        }
        let place = self.list.cursor.and_then(|c| (0..self.rows.len().min(c + 1)).rev().find(|&i| self.rows[i].selectable()));
        self.list.cursor = keep.and_then(|k| self.rows.iter().position(|r| *r == k)).or(keep_under).or(place);
    }

    fn is_folded(&self, row: &Row) -> bool {
        row.fold_key().is_some_and(|k| !self.key_open(&k))
    }

    /// Whether the header kept under `key` is open: the Azure view's when opened, or while the
    /// filter shows what matches; the others unless folded.
    fn key_open(&self, key: &str) -> bool {
        if key.starts_with(azure::OPEN) { self.filtering() || self.opened.contains(key) } else { !self.folded.contains(key) }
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

    /// Whether `row` is a header that folds now: the Azure view's stay open while the filter
    /// shows what matches.
    fn folds(&self, row: &Row) -> bool {
        row.fold_key().is_some_and(|k| !(self.filtering() && k.starts_with(azure::OPEN)))
    }

    /// Folds the header in row `i` shut (`Some(true)`), opens it (`Some(false)`) or turns it
    /// over (`None`), and puts the cursor on it. Whether anything changed: while the filter
    /// holds the Azure view's headers open, what is open without it stays as it was.
    fn fold(&mut self, i: usize, shut: Option<bool>) -> bool {
        let Some(row) = self.rows.get(i).cloned() else { return false };
        let Some(key) = row.fold_key() else { return false };
        if !self.folds(&row) {
            self.list.cursor = Some(i);
            return false;
        }
        let shut = shut.unwrap_or(self.key_open(&key));
        let changed = if key.starts_with(azure::OPEN) {
            let changed = if shut { self.opened.remove(&key) } else { self.opened.insert(key) };
            if !shut && let Row::Az(r) = &row {
                self.just_opened = Some(r.node.clone());
            }
            changed
        } else if shut {
            self.folded.insert(key)
        } else {
            self.folded.remove(&key)
        };
        self.refold(Some(row));
        changed
    }

    /// [`Sidebar::fold`], as the reply to the key or click that asked for it.
    fn turn(&mut self, i: usize, shut: Option<bool>) -> Reply<SideAction> {
        if self.fold(i, shut) { Reply::Action(SideAction::Folded) } else { Reply::Redraw }
    }

    /// The header row `i` is under: the nearest row above that sits higher in the outline.
    fn header_of(&self, i: usize) -> Option<usize> {
        let depth = self.rows.get(i)?.depth();
        (0..i).rev().find(|&j| self.rows[j].depth() < depth)
    }

    pub fn selected(&self) -> Option<&Row> {
        self.list.cursor.and_then(|c| self.rows.get(c)).filter(|r| r.selectable())
    }

    /// The Azure view's header's Refresh and menu buttons, as of the last draw.
    pub fn header_buttons(&self) -> [Rect; 2] {
        [self.refresh, self.more]
    }

    /// The "+" on the Connections header, as of the last draw.
    pub fn add_button(&self) -> Rect {
        self.add
    }

    /// The buttons on the connection rows under the cursor and the pointer as of the last draw:
    /// open here, open in a new tab.
    pub fn row_buttons(&self, row: &Row) -> Option<[Rect; 2]> {
        self.buttons.iter().find(|b| self.rows.get(b.row) == Some(row)).map(|b| [b.here, b.new_tab])
    }

    /// The mark after the name of a connection's row that a tab works on it, as of the last
    /// draw.
    pub fn row_mark(&self, row: &Row) -> Option<Rect> {
        self.told.marks.iter().find(|(i, ..)| self.rows.get(*i) == Some(row)).map(|(_, at, _)| *at)
    }

    /// The button that empties the Azure view's filter, as of the last draw; empty while there
    /// is nothing to empty.
    pub fn clear_button(&self) -> Rect {
        self.clear
    }

    /// The row under the pointer.
    pub fn hovered(&self) -> Option<&Row> {
        self.list.hover.and_then(|h| self.rows.get(h))
    }

    /// Where `row` is on screen as of the last draw; `None` when it is not listed (folded, or
    /// no such row).
    pub fn row_rect(&self, row: &Row) -> Option<Rect> {
        self.rows.iter().position(|r| r == row).map(|i| self.list.row_rect(i))
    }

    /// The part of the list `row` is drawn in: where its rect reaches out of it, the row is out
    /// of sight.
    pub fn row_view(&self, row: &Row) -> Option<Rect> {
        self.rows.iter().position(|r| r == row).map(|i| self.list.view_of(i))
    }

    /// Puts the cursor on `row`.
    pub fn select(&mut self, row: &Row) {
        if let Some(i) = self.rows.iter().position(|r| r == row) {
            self.list.cursor = Some(i);
        }
    }

    /// The rows' heights at `ui`'s font and the last draw's width.
    fn heights(&self, ui: &mut Ui) -> Vec<i32> {
        self.rows.iter().map(|row| row.height(ui, self.width)).collect()
    }

    /// The list's height in `r` for rows `rows_h` tall in all: what they need, leaving the schema
    /// pane room for a few rows, and for its filter where that `hints`, but never less than half
    /// when they need that much. A folded pane leaves it all but the pane's header.
    fn list_height(&self, ui: &Ui, r: Rect, rows_h: i32, hints: bool) -> i32 {
        let head = section_h(ui);
        if self.schema_folded() {
            return (r.h - head).max(0);
        }
        let need = rows_h + ui.px(LIST_END);
        let pane_min = head + 6 * Tree::row_height(ui) + if hints { filter::row_height(ui) } else { 0 };
        need.min((r.h - pane_min).max(r.h / 2)).max(0)
    }

    /// The parts of the list that scroll on their own, by their rows. In the Azure view: the
    /// header with the filter, the tree, the tab's header, and the history. The Connections
    /// view's list is one.
    fn parts(&self) -> Vec<Range<usize>> {
        let n = self.rows.len();
        let tab = self.rows.iter().position(|r| *r == Row::ThisTab);
        let (View::Azure, Some(tab)) = (self.view, tab) else { return std::iter::once(0..n).collect() };
        let head = self.rows[..tab].iter().take_while(|r| matches!(r, Row::Section(_) | Row::AzFilter)).count();
        vec![0..head, head..tab, tab..tab + 1, tab + 1..n]
    }

    /// Where the `parts` go in `r`, under each other: the headers as tall as they are, and the
    /// rest to the tree as far as it needs it, which leaves the history a few rows.
    fn part_rects(&self, ui: &Ui, r: Rect, parts: &[Range<usize>], heights: &[i32]) -> Vec<Rect> {
        let tall = |at: &Range<usize>| heights[at.clone()].iter().sum::<i32>();
        let [head, tree, tab, history] = parts else { return vec![r] };
        let room = (r.h - tall(head) - tall(tab)).max(0);
        let least = section_h(ui) + HISTORY_LEAST * Tree::row_height(ui);
        let tail = (tall(history) + ui.px(LIST_END)).min(least).min(room / 2);
        let tree_h = tall(tree).min(room - tail);
        let mut y = r.y;
        [tall(head), tree_h, tall(tab), room - tree_h]
            .into_iter()
            .map(|h| {
                let part = Rect::new(r.x, y, r.w, h);
                y += h;
                part.intersect(&r)
            })
            .collect()
    }

    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, content: SideContent, schema: Option<SchemaPane>, now: SystemTime) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.chrome);
        self.width = r.w;
        // The heights at the font in use come first: the list's height is worked out from them.
        let heights = self.heights(ui);
        let list_h = self.list_height(ui, r, heights.iter().sum(), schema.as_ref().is_some_and(SchemaPane::hints));
        let list_r = Rect::new(r.x, r.y, r.w, list_h);
        let parts = self.parts();
        self.list.set_rows(wheel_line(ui), &heights, &parts);
        let rects = self.part_rects(ui, list_r, &parts, &heights);
        self.list.layout(ui, wheel_line(ui), &heights, &rects);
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
            self.rows.iter().position(|row| {
                matches!(row, Row::Conn { id, .. } | Row::Az(AzRow { node: AzNode::Resource(id), .. }) if *id == a.id)
                    || (*row == Row::Local && a.id == LOCAL_CONNECTION_ID)
                    || self.opens(row).is_some_and(|o| matches!(o, Row::Az(AzRow { node: AzNode::Resource(id), .. }) if id == a.id))
            })
        });
        let look = Look { focused: self.focused && !self.tree_focused, inset: ROW_MARGIN, gap: false, marked };
        self.buttons.clear();
        self.told = Told::default();
        // Drawn with the views' headers and the Azure view's filter.
        (self.add, self.refresh, self.more, self.clear) = (Rect::default(), Rect::default(), Rect::default(), Rect::default());
        self.button = Rect::default();
        let hot = [self.list.cursor, self.list.hover];
        let mut painter = paint::Painter {
            content,
            rows: &self.rows,
            folded: &self.folded,
            hot,
            side: r,
            pointer: self.pointer,
            now,
            buttons: &mut self.buttons,
            azure: &self.azure_looks,
            opened: &self.opened,
            filter: &self.filter,
            keys: self.focused && !self.tree_focused,
            told: &mut self.told,
            add: &mut self.add,
            refresh: &mut self.refresh,
            more: &mut self.more,
            clear: &mut self.clear,
            button: &mut self.button,
            listing: self.azure_listing,
            listed_at: self.azure_at,
        };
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
        let heights = self.heights(ui);
        self.list.set_rows(wheel_line(ui), &heights, &self.parts());
        if let Some(p) = pointer_of(input) {
            self.pointer = p;
        } else if matches!(input, Input::PointerLeft) {
            self.pointer = (-1.0, -1.0);
        }
        let pane_hover = [self.schema_head, self.schema_clear].map(|r| r.contains(self.pointer.0, self.pointer.1));
        let hover_moved = std::mem::replace(&mut self.pane_hover, pane_hover) != pane_hover;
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
            Input::Key(k) => self.list_key(ui, host, k, schema),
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
            // The header under the "+" does not fold with it.
            Input::Press { x, y, button: MouseButton::Left, .. } if self.add.contains(*x, *y) => {
                self.tree_focused = false;
                Reply::Action(SideAction::Activate(Row::Button(Button::NewConnection), false))
            }
            // The second press of a double click on Refresh lands on Stop: it does nothing.
            Input::Press { x, y, button: MouseButton::Left, clicks, .. } if self.view == View::Azure && self.refresh.contains(*x, *y) => match clicks {
                0 | 1 if self.azure_listing => Reply::Action(SideAction::StopListing),
                0 | 1 => Reply::Action(SideAction::Refresh(Row::Section(Section::Azure))),
                _ => Reply::Handled,
            },
            Input::Press { x, y, button: MouseButton::Left, .. } if self.view == View::Azure && self.clear.contains(*x, *y) => {
                self.tree_focused = false;
                self.clear_filter();
                Reply::Action(SideAction::Filter)
            }
            Input::Press { x, y, button: MouseButton::Left, .. } if self.view == View::Azure && self.more.contains(*x, *y) => {
                Reply::Action(SideAction::Menu(Row::Section(Section::Azure), (self.more.x, self.more.bottom())))
            }
            Input::Press { x, y, button: MouseButton::Left, clicks, .. } if self.schema_head.contains(*x, *y) => self.head_press(*clicks),
            Input::Press { x, y, button, .. } if self.schema_field.contains(*x, *y) => self.field_press((*x, *y), *button, schema),
            Input::Press { x, y, .. } if self.tree_rect.contains(*x, *y) => self.tree_press(ui, host, input, schema),
            Input::Press { x, y, button: MouseButton::Right, .. } => {
                self.tree_focused = false;
                let at = (*x as i32, *y as i32);
                match self.list.row_at(*x, *y) {
                    Some(i) if self.rows[i].selectable() => {
                        self.list.cursor = Some(i);
                        Reply::Action(SideAction::Menu(self.rows[i].clone(), at))
                    }
                    // What belongs to the tab has no menu there.
                    Some(i) if self.header_of(i).is_none_or(|h| self.rows[h] == Row::Section(Section::History)) => Reply::Ignored,
                    // Where the Connections view lists nothing, its header's menu.
                    _ if self.view == View::Connections && !self.schema_head.contains(*x, *y) => {
                        Reply::Action(SideAction::Menu(Row::Section(Section::Connections), at))
                    }
                    _ => Reply::Ignored,
                }
            }
            _ => self.pointer_input(ui, host, input, schema, hover_moved),
        }
    }

    /// A key while the list has the keys: the cursor keys over the rows it may rest on (Down
    /// past the last on into the tree), and on a header Enter, Left and Right fold.
    fn list_key(&mut self, ui: &Ui, host: &mut dyn Host, k: &KeyInput, mut schema: Option<SchemaPane>) -> Reply<SideAction> {
        if self.view == View::Azure
            && self.azure_set_up
            && let Some(r) = self.filter_key(host, k)
        {
            return r;
        }
        let rows = &self.rows;
        if let Some(moved) = self.list.key_in(ui, &k.key, &|i| rows.get(i).is_some_and(Row::selectable)) {
            self.seek = false;
            if !moved && k.key == Key::Named(NamedKey::ArrowDown) && schema.is_some() {
                self.focus_tree(schema.as_mut(), ui.now);
                return Reply::Redraw;
            }
            return Reply::changed(moved);
        }
        let (Some(i), Some(row)) = (self.list.cursor, self.selected().cloned()) else { return Reply::Ignored };
        let header = row.fold_key().is_some();
        match &k.key {
            // A managed instance's row opens it, as a connection row does; the arrows fold it.
            Key::Named(NamedKey::Enter) if let Some(open) = self.opens(&row) => Reply::Action(SideAction::Activate(open, k.mods.control_key())),
            Key::Named(NamedKey::Enter) if header => self.turn(i, None),
            // Left folds an open header, and on any other row goes to its header.
            Key::Named(NamedKey::ArrowLeft) if self.folds(&row) && !self.is_folded(&row) => self.turn(i, Some(true)),
            Key::Named(NamedKey::ArrowLeft) => match self.header_of(i) {
                Some(h) => {
                    self.list.move_to(h, ui.now);
                    Reply::Redraw
                }
                None => Reply::Ignored,
            },
            Key::Named(NamedKey::ArrowRight) if header && self.is_folded(&row) => self.turn(i, Some(false)),
            Key::Named(NamedKey::Enter) => Reply::Action(SideAction::Activate(row, k.mods.control_key())),
            Key::Named(NamedKey::Delete) => Reply::Action(SideAction::Delete(row)),
            Key::Named(NamedKey::F2) => Reply::Action(SideAction::Edit(row)),
            _ if k.asks_for_menu() => {
                let rr = self.list.row_rect(i);
                Reply::Action(SideAction::Menu(row, (rr.x + ui.px(40.0), rr.bottom())))
            }
            _ => Reply::Ignored,
        }
    }

    /// A key the Azure view's filter takes ([`filter::typed`]), and Esc, which empties it. What it
    /// finds gets the cursor.
    fn filter_key(&mut self, host: &mut dyn Host, k: &KeyInput) -> Option<Reply<SideAction>> {
        if k.key == Key::Named(NamedKey::Escape) {
            return self.clear_filter().then_some(Reply::Action(SideAction::Filter));
        }
        self.filter = filter::typed(&self.filter, host, k)?;
        self.seek = self.filtering();
        Some(Reply::Action(SideAction::Filter))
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
            self.seek = false;
        }
        let before = self.list.cursor;
        let header = |i: usize| self.rows.get(i).is_some_and(|r| r.fold_key().is_some());
        let selectable = |i: usize| self.rows.get(i).is_some_and(Row::selectable);
        let list_r = match self.list.handle(ui, input) {
            // A click on a header turns it over; the second of a double click is no second
            // turn.
            Some(Reply::Action(ListAction::Select(i))) if header(i) => self.turn(i, None),
            Some(Reply::Action(ListAction::Activate(i))) if header(i) => {
                self.list.cursor = Some(i);
                // A managed instance's row opens on a double click, in a new tab as a
                // connection row does.
                match self.rows.get(i).and_then(|r| self.opens(r)) {
                    Some(open) => Reply::Action(SideAction::Activate(open, !matches!(input, Input::Press { mods, .. } if mods.control_key()))),
                    None => Reply::Redraw,
                }
            }
            // A button row is pressed by one click on the button, not beside it, and the second
            // of a double click does nothing more.
            Some(Reply::Action(ListAction::Select(i))) if matches!(self.rows.get(i), Some(Row::Button(_))) => {
                self.list.cursor = Some(i);
                if self.button.contains(self.pointer.0, self.pointer.1) {
                    Reply::Action(SideAction::Activate(self.rows[i].clone(), false))
                } else {
                    Reply::Redraw
                }
            }
            Some(Reply::Action(ListAction::Activate(i))) if matches!(self.rows.get(i), Some(Row::Button(_))) => {
                self.list.cursor = Some(i);
                Reply::Redraw
            }
            Some(Reply::Action(ListAction::Activate(i))) if selectable(i) => {
                self.list.cursor = Some(i);
                let ctrl = matches!(input, Input::Press { mods, .. } if mods.control_key());
                // A double click opens a connection in a new tab, with Ctrl in the tab that
                // shows: Enter keeps "here" and Ctrl+Enter "new", as the switcher has them.
                let row = self.rows[i].clone();
                let alt = if matches!(row, Row::Conn { .. } | Row::Az(_)) { !ctrl } else { ctrl };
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
