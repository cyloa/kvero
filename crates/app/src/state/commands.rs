//! The command palette (F1): every action of the app in plain words with its key, found by
//! typing what it does, and with nothing typed the list of the keys, in groups, the most used
//! first. Choosing a line does what its key would have done where the keyboard was, or what a
//! menu's item does; what cannot be done now is greyed and says why. Typing also finds the
//! tables and views of the schema of the tab that shows, to go to in the tree.
//!
//! The lines are in [`lines`], each with what it does ([`Do`]). A new [`Action`] cannot be left
//! out: [`AppState::why_not_action`] names every one, and a test presses every key there is and
//! looks for the line of what it does. The overview of the keys (`state::key_sheet`) is made of
//! the same lines.
//!
//! Nothing here runs a write by a way of its own: Run is the editor's, and Commit and Roll back
//! run as the user's own statements do, with the same question on a protected connection.

use std::time::Instant;

use kvero_core::config::Cloud;
use kvero_core::driver::{Engine, Language};
use kvero_core::export::{CsvOptions, RowFormat};
use kvero_core::schema::{SchemaPath, TableKind};
use kvero_core::upload::Dialect;
use kvero_engine::{LOCAL_CONNECTION_ID, TabId, TxState};
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::palette::{Palette, PaletteItem};
use kvero_ui::widgets::{Host, Input, KeyInput};
use kvero_ui::window::{Key, NamedKey};

use crate::files::PictureFormat;
use crate::keymap::{Action, Focus, key_named};
use crate::results::{ResultView, View as ResultPane};
use crate::sidebar::{Row, View};
use crate::starters::key_label;
use crate::tab::{Activity, NoResult, QueryTab, RunText};

use super::chart::ChartCmd;
use super::menu::{MenuCmd, Scope, scoped};
use super::pointer::StatusCmd;
use super::store_page::not_on_a_page;
use super::tab_menu::Closing;
use super::{AppState, Confirm, Modal};

/// What choosing a line does.
#[derive(Clone)]
enum Do {
    /// What its key does, where the keyboard was.
    Act(Action),
    /// What a menu's item does, made for what shows when it is chosen; and why it cannot now.
    Item(fn(&AppState) -> MenuCmd, fn(&AppState) -> Option<&'static str>),
    /// The key goes to the part of the window it is for; and why it cannot now.
    Press(Focus, fn(&AppState) -> Option<&'static str>),
    /// The key goes to the Query Store page that shows.
    OnPage,
    /// This starter query goes into the editor.
    Starter(&'static str),
    /// Cancels what runs, and nothing that Esc closes before it.
    Cancel,
    /// The transaction of the tab that shows ends: committed, or rolled back.
    EndTransaction { commit: bool },
    /// The filter over the rows that show, empty and with the keyboard.
    FilterRows,
    /// The filter over the schema tree of the tab that shows, with the keyboard.
    FilterTree,
    /// The messages of the last run in the results' place.
    Messages,
    /// Sorts the result by the column under the grid's cursor.
    Sort,
    /// The results over the whole window, or the editor back.
    Maximize,
    /// Nothing: the line tells of a key or of the pointer that works where it is pressed, which
    /// the status bar says.
    Tell(&'static str),
    /// The same for a key of something that may not show; and why it does not now.
    TellOf(&'static str, fn(&AppState) -> Option<&'static str>),
    /// Nothing either: the status bar says where this file of the settings is, and when Kvero
    /// reads it.
    TellFile(&'static str, &'static str),
}

/// A line of the palette.
pub(super) struct Line {
    pub(super) group: &'static str,
    /// What it does, in plain words.
    pub(super) text: String,
    pub(super) key: String,
    /// Other words people use for it, which find it and do not show.
    pub(super) also: &'static str,
    does: Do,
}

impl Line {
    /// Whether what stands at its right is a key or a gesture: a line may have none, or name
    /// the file it is about.
    pub(super) fn has_key(&self) -> bool {
        !self.key.is_empty() && !matches!(self.does, Do::TellFile(..))
    }

    /// Whether it inserts a starter query.
    pub(super) fn is_starter(&self) -> bool {
        matches!(self.does, Do::Starter(_))
    }
}

/// The palette while it is open: its lines, and the tables typing finds after them.
pub struct CommandList {
    pub palette: Box<Palette>,
    lines: Vec<Line>,
    tables: Vec<(SchemaPath, String)>,
    /// What its lines are about: the tab that showed as it opened, on the connection it had.
    about: (TabId, String),
}

const CANCEL: &str = "Cancel the query";
const TAB_BY_NUMBER: &str = "Go to tab 1 to 8";
pub(super) const THIS_LIST: &str = "Every action and its key: this list";

const RUN: &str = "Run";
pub(super) const EDITOR: &str = "Editor";
const RESULTS: &str = "Results";
const CHART: &str = "Chart";
const TABS: &str = "Tabs and files";
const CONNECTIONS: &str = "Connections and schema";
const WINDOW: &str = "Window";
const TABLES: &str = "Tables and views";
const PAGE: &str = "Query Store page";

/// The keys of a Query Store page.
pub(super) fn page_lines() -> Vec<Line> {
    let line = |text: &str, key: &str, also: &'static str, does: Do| Line { group: PAGE, text: text.to_string(), key: key.to_string(), also, does };
    let pick = Do::Tell("Press Space on the chart, then Shift+Right or Shift+Left for more hours");
    vec![
        line("Choose the measure…", "Alt+M", "cpu duration reads executions metric", Do::OnPage),
        line("Sort the list…", "Alt+S", "order", Do::OnPage),
        line("Show the query's history", "Alt+1", "tab over time", Do::OnPage),
        line("Show its plans", "Alt+2", "tab execution force", Do::OnPage),
        line("Show its waits", "Alt+3", "tab locks blocking", Do::OnPage),
        line("Show who runs it", "Alt+4", "tab sessions procedures watch", Do::OnPage),
        line("Show its text", "Alt+5", "tab sql statement", Do::OnPage),
        line("Pick hours on the chart", "Space", "select range", pick),
    ]
}

/// Every line in the order it is read with nothing typed: the groups, and in each the most used
/// first. On a Query Store page its own keys come before the others.
pub(super) fn lines(s: &AppState) -> Vec<Line> {
    use Do::{Act, Item, Press, Tell, TellOf};
    let t = s.tabs.active();
    let mut out: Vec<Line> = if t.page().is_some() { page_lines() } else { Vec::new() };
    let mut line = |group: &'static str, text: &str, key: &str, also: &'static str, does: Do| {
        out.push(Line { group, text: text.to_string(), key: key.to_string(), also, does });
    };

    // What a blank line ends in KQL is a query, as the empty editor calls it.
    let one = if t.engine().language() == Language::Sql { "statement" } else { "query" };
    line(RUN, &format!("Run the {one} under the cursor, or the selection"), "Ctrl+Enter", "execute start go query sql", Act(Action::RunCurrent));
    line(RUN, "Run everything in the editor", "Ctrl+Shift+Enter", "execute start all script whole", Act(Action::RunAll));
    line(RUN, CANCEL, "Esc", "stop abort kill interrupt break halt end running", Do::Cancel);
    line(RUN, "Commit the transaction", "", "save keep changes tx end", Do::EndTransaction { commit: true });
    line(RUN, "Roll back the transaction", "", "rollback undo revert discard changes tx abort end", Do::EndTransaction { commit: false });
    line(RUN, "Search the history of this connection…", "Ctrl+R", "recent past earlier previous queries statements log", Act(Action::History { all: false }));
    line(RUN, "Search the history of every connection…", "Ctrl+Shift+R", "all recent past earlier previous queries log", Act(Action::History { all: true }));
    line(RUN, "Choose the time range…", "Ctrl+Shift+D", "dates days hours period timespan last ago custom", Act(Action::TimeRange));
    let also = "slow slowest queries load waits locks blocking plans performance tuning watch who runs";
    line(RUN, "Ask the Query Store…", "Ctrl+Shift+Q", also, Act(Action::QueryStore));
    line(RUN, "Look at the MCP request that waits", "Ctrl+Shift+A", "approve allow deny agent assistant ai", Act(Action::McpRequests));

    line(EDITOR, "Complete the word under the cursor", "Ctrl+Space", "autocomplete completion intellisense suggest names", Act(Action::Completion));
    line(EDITOR, "Find in the editor", "Ctrl+F", "search text", Act(Action::Find));
    line(EDITOR, "Undo", "Ctrl+Z", "back revert", Press(Focus::Editor, no_editor));
    line(EDITOR, "Redo", "Ctrl+Shift+Z", "again forward repeat ctrl+y", Press(Focus::Editor, no_editor));
    line(EDITOR, "Comment the lines, or uncomment them", "Ctrl+/", "remark toggle", Press(Focus::Editor, no_editor));
    line(EDITOR, "Cut the selected text", "Ctrl+X", "clipboard move", Press(Focus::Editor, no_selected_text));
    line(EDITOR, "Copy the selected text", "Ctrl+C", "clipboard", Press(Focus::Editor, no_selected_text));
    line(EDITOR, "Paste into the editor", "Ctrl+V", "clipboard insert", Press(Focus::Editor, no_editor));
    line(EDITOR, "Select all the text", "Ctrl+A", "everything mark", Press(Focus::Editor, no_editor));
    line(EDITOR, "Indent the selected lines", "Tab", "shift right", Tell("Press Tab in the editor, with the lines selected"));
    line(EDITOR, "Unindent the lines", "Shift+Tab", "outdent shift left", Press(Focus::Editor, no_editor));
    for (i, starter) in s.offered_starters().into_iter().enumerate() {
        line(EDITOR, &format!("Starter query: {}", starter.title), &key_label(i), "insert template example sample snippet", Do::Starter(starter.text));
    }
    if let Some(label) = AppState::rewrite_label(t) {
        line(EDITOR, &label, "", "rename classic tables", Item(|_| MenuCmd::RewriteNames, |_| None));
    }
    line(EDITOR, "Open the editor's menu", "Shift+F10", "context right click", Act(Action::EditorMenu));

    line(RESULTS, "Filter the rows", "Type", "search find narrow where", Do::FilterRows);
    line(RESULTS, "Open the row under itself, or close it", "Space", "details expand fields vertical record json", Press(Focus::Results, no_grid));
    line(RESULTS, "Show the whole value", "F3", "cell viewer long text json xml hex inspect", Act(Action::CellViewer));
    line(RESULTS, "Show as a chart, or as the grid again", "F4", "graph plot diagram table", Act(Action::Chart));
    line(RESULTS, "Export the result…", "Ctrl+E", "save download file csv json excel xlsx parquet", Act(Action::Export));
    line(RESULTS, "Pin the result into Local…", "Ctrl+Shift+P", "keep save join table", Act(Action::Pin));
    line(RESULTS, "Upload rows into a temporary table…", "Ctrl+Shift+L", "import insert load send local server", Act(Action::Upload));
    line(RESULTS, "Copy the selected cells", "Ctrl+C", "clipboard tsv excel", Act(Action::Copy { headers: false }));
    line(RESULTS, "Copy the cells with the column names", "Ctrl+Shift+C", "clipboard headers tsv excel", Act(Action::Copy { headers: true }));
    line(RESULTS, "Copy the cells as CSV", "", "clipboard comma", Item(|_| MenuCmd::CopyCells(RowFormat::Csv(CsvOptions::clipboard())), not_shown));
    line(RESULTS, "Copy the cells as JSON", "", "clipboard", Item(|_| MenuCmd::CopyCells(RowFormat::JsonArray), not_shown));
    line(RESULTS, "Copy the column as a list for IN (…)", "", "clipboard sql kql values quoted", Item(copy_list, not_shown));
    if t.engine().sql_dialect().is_some() {
        line(RESULTS, "Copy the rows as a VALUES table", "", "clipboard derived from join", Item(copy_values, not_shown));
    }
    line(RESULTS, "Copy the column's name", "", "clipboard header", Item(|_| MenuCmd::CopyColumnName, not_shown));
    line(RESULTS, "Sort by the column under the cursor", "", "order ascending descending header click", Do::Sort);
    line(RESULTS, "Select every cell", "Ctrl+A", "all mark rows", Press(Focus::Results, no_grid));
    line(RESULTS, "Select the whole rows", "Shift+Space", "mark", Press(Focus::Results, no_grid));
    line(RESULTS, "Select the whole columns", "Ctrl+Space", "mark", Press(Focus::Results, no_grid));
    line(RESULTS, "Go to the first row", "Ctrl+Home", "top start begin", Press(Focus::Results, no_grid));
    line(RESULTS, "Go to the last row", "Ctrl+End", "bottom", Press(Focus::Results, no_grid));
    line(RESULTS, "Show times in local time, or as sent", "", "utc timezone offset clock", Item(local_time, no_times));
    line(RESULTS, "Show the messages", "", "errors notices output print log", Do::Messages);

    line(CHART, "Choose the kind of chart…", "Shift+F4", "graph type bar line column area pie scatter stacked", Act(Action::ChartMenu));
    line(CHART, "Set up the chart…", "", "graph axes series columns options", Item(|_| chart(ChartCmd::Setup(None)), no_chart));
    line(CHART, "Zoom into a part of the chart", "Drag", "graph enlarge", TellOf("Drag over the part of the chart", no_chart));
    line(CHART, "Zoom the chart out a step", "Alt+Left", "graph back whole", Press(Focus::Results, no_zoom));
    line(CHART, "Run the query for the times zoomed into", "Alt+Enter", "graph range", Press(Focus::Results, no_zoomed_times));
    line(CHART, "Show one series alone, or every one again", "Alt+S", "graph isolate legend solo", Press(Focus::Results, one_series));
    let arrows = "Press Left and Right on the chart, and Up and Down for another series";
    line(CHART, "Move between the points of the chart", "Arrow keys", "graph crosshair", TellOf(arrows, no_chart));
    line(CHART, "Go to the row of the point", "Enter", "graph grid", TellOf("Press Enter on the chart, at the point", no_chart));
    line(CHART, "Copy the picture of the chart", "Ctrl+Alt+C", "graph image png screenshot clipboard", Press(Focus::Results, no_picture));
    line(CHART, "Save the picture as PNG…", "", "graph image export file", Item(|_| chart(ChartCmd::SavePicture(PictureFormat::Png)), no_picture));
    line(CHART, "Save the picture as SVG…", "", "graph image export file vector", Item(|_| chart(ChartCmd::SavePicture(PictureFormat::Svg)), no_picture));
    line(CHART, "Compare with the run before", "", "graph previous difference", Item(|_| chart(ChartCmd::Compare), nothing_to_compare));
    if t.engine().language() == Language::Sql {
        line(CHART, "Write the chart into the query", "", "graph keep comment hint", Item(|_| chart(ChartCmd::WriteHint), nowhere_to_write));
    }

    line(TABS, "New tab", "Ctrl+T", "open add create query window", Act(Action::NewTab));
    line(TABS, "Close the tab", "Ctrl+W", "quit exit", Act(Action::CloseTab));
    line(TABS, "Reopen the closed tab", "Ctrl+Shift+T", "restore undo bring back", Act(Action::ReopenTab));
    line(TABS, "Find a tab…", "Ctrl+Shift+O", "search list switch go", Act(Action::FindTab));
    line(TABS, "Next tab", "Ctrl+Tab", "switch right", Act(Action::NextTab));
    line(TABS, "Previous tab", "Ctrl+Shift+Tab", "switch left back", Act(Action::PrevTab));
    line(TABS, TAB_BY_NUMBER, "Ctrl+1 … 8", "switch number", Tell("Ctrl+1 goes to the first tab, Ctrl+2 to the second, up to Ctrl+8"));
    line(TABS, "Go to the last tab", "Ctrl+9", "switch", Act(Action::LastTab));
    line(TABS, "Open a file…", "Ctrl+O", "load sql kql script", Act(Action::OpenFile));
    line(TABS, "Save", "Ctrl+S", "write store file", Act(Action::SaveFile { as_new: false }));
    line(TABS, "Save as…", "Ctrl+Shift+S", "write store file new name", Act(Action::SaveFile { as_new: true }));
    line(TABS, "Rename the tab…", "F2", "title name", Act(Action::RenameTab));
    line(TABS, "Duplicate the tab", "", "copy clone", Item(|s| MenuCmd::DuplicateTab(s.tabs.active().id()), one_page));
    let pin = if t.pinned() { "Unpin the tab" } else { "Pin the tab" };
    line(TABS, pin, "", "keep stick left", Item(|s| MenuCmd::PinTab(s.tabs.active().id(), !s.tabs.active().pinned()), mcp_tab));
    line(TABS, "Move the tab left", "Ctrl+Shift+PageUp", "order", Act(Action::MoveTab { right: false }));
    line(TABS, "Move the tab right", "Ctrl+Shift+PageDown", "order", Act(Action::MoveTab { right: true }));
    line(TABS, "Close the other tabs", "", "all but this", Item(|s| MenuCmd::CloseTabs(s.tabs.active().id(), Closing::Others), no_others));
    line(TABS, "Close the tabs to the right", "", "after", Item(|s| MenuCmd::CloseTabs(s.tabs.active().id(), Closing::Right), none_to_the_right));
    line(TABS, "Close all tabs", "", "every", Item(|s| MenuCmd::CloseTabs(s.tabs.active().id(), Closing::All), all_pinned));
    line(TABS, "Copy the path of the tab's file", "", "clipboard folder location", Item(|s| MenuCmd::CopyTabPath(s.tabs.active().id()), no_file));
    line(TABS, "Open the tab's menu", "Shift+F10", "context right click", Act(Action::TabMenu));

    let edit = |s: &AppState| MenuCmd::EditConnection(s.tabs.active().connection().id.clone());
    line(CONNECTIONS, "Switch the connection…", "Ctrl+P", "connect change choose open database server ctrl+k", Act(Action::Switcher));
    line(CONNECTIONS, "New connection…", "Ctrl+N", "connect add create database server profile", Act(Action::NewConnection));
    line(CONNECTIONS, "Edit this tab's connection…", "", "change settings properties host password", Item(edit, local_has_no_form));
    line(CONNECTIONS, "Duplicate the connection selected in the sidebar…", "Ctrl+D", "copy clone", Act(Action::DuplicateConnection));
    line(CONNECTIONS, "New tab on Local", "", "scratch sqlite join pins", Item(|_| MenuCmd::LocalTab, |_| None));
    line(CONNECTIONS, "Refresh the pins in Local", "", "update reload rerun again", Item(|_| MenuCmd::RefreshPins(Vec::new()), no_pins));
    let go = "Type part of a name here: the tables of the schema loaded in the sidebar come after the actions";
    line(CONNECTIONS, "Go to a table or a view", "Type", "find open schema column object", Tell(go));
    line(CONNECTIONS, "Filter the schema", "Type", "search find tables views tree narrow", Do::FilterTree);
    line(CONNECTIONS, "Refresh the schema", "F5", "reload update tables columns", Act(Action::RefreshSchema));
    line(CONNECTIONS, "Insert the name selected in the schema", "Enter", "table column", Tell("Press Enter in the schema, on the name"));
    line(CONNECTIONS, "Open the selected connection in this tab", "Enter", "sidebar connect", Tell("Press Enter in the sidebar, on the connection"));
    line(CONNECTIONS, "Open the selected connection in a new tab", "Ctrl+Enter", "sidebar connect", Tell("Press Ctrl+Enter in the sidebar, on the connection"));
    line(CONNECTIONS, "Edit the selected connection", "F2", "sidebar change", Tell("Press F2 in the sidebar, on the connection"));
    line(CONNECTIONS, "Delete the selected connection", "Delete", "sidebar remove", Tell("Press Delete in the sidebar, on the connection"));
    line(CONNECTIONS, "Switch between the connections and the schema", "Tab", "sidebar tree", Tell("Press Tab in the sidebar"));

    line(WINDOW, "Go to the next part: editor, results, sidebar", "F6", "focus switch pane panel", Act(Action::Focus { back: false }));
    line(WINDOW, "Go to the part before", "Shift+F6", "focus switch pane panel previous", Act(Action::Focus { back: true }));
    line(WINDOW, "Show the sidebar, or fold it away", "Ctrl+B", "hide toggle collapse panel", Act(Action::ToggleSidebar));
    line(WINDOW, "Show the connections", "Ctrl+Shift+B", "view sidebar list", Act(Action::ShowView(View::Connections)));
    line(WINDOW, "Show the Azure view", "Ctrl+Shift+M", "sidebar subscriptions app insights resources monitor", Act(Action::ShowView(View::Azure)));
    line(WINDOW, "Refresh the Azure view", "", "sidebar reload update list", Item(|_| MenuCmd::RefreshAzure(None), no_azure));
    line(WINDOW, "Give the results the whole height, or show the editor again", "", "maximize full screen bigger hide", Do::Maximize);
    line(WINDOW, "Larger text", "Ctrl+=", "bigger increase zoom in font size", Act(Action::FontBigger));
    line(WINDOW, "Smaller text", "Ctrl+-", "decrease zoom out font size", Act(Action::FontSmaller));
    line(WINDOW, "Text size as it was", "Ctrl+0", "reset default zoom font", Act(Action::FontReset));
    line(WINDOW, "Settings…", "Ctrl+,", "preferences options configuration font memory limits settings.toml", Act(Action::Settings));
    line(WINDOW, "Colors, dark or light", "colors.toml", "theme settings appearance colours mode", Do::TellFile("colors.toml", "read as it changes"));
    line(WINDOW, "Keyboard shortcuts", "Shift+F1", "help keys keybindings bindings hotkeys overview cheat sheet", Act(Action::Keys));
    line(WINDOW, THIS_LIST, "F1", "help commands shortcuts keyboard palette", Tell("Type what an action does, or its key; F1 closes the list"));
    out
}

/// A command of the chart's menu.
fn chart(cmd: ChartCmd) -> MenuCmd {
    MenuCmd::Chart(cmd)
}

/// Why tab `t` has no result to act on.
fn no_result(t: &QueryTab, n: NoResult) -> &'static str {
    match n {
        NoResult::Stale => "The new result is on its way",
        NoResult::None if !t.results().is_empty() => "The messages show",
        NoResult::None => "No result yet",
    }
}

fn shown(s: &AppState) -> Result<&ResultView, &'static str> {
    let t = s.tabs.active();
    t.shown().map_err(|n| no_result(t, n))
}

fn not_shown(s: &AppState) -> Option<&'static str> {
    shown(s).err()
}

fn no_editor(s: &AppState) -> Option<&'static str> {
    s.tabs.active().page().is_some().then_some(NOT_ON_PAGE)
}

fn no_selected_text(s: &AppState) -> Option<&'static str> {
    no_editor(s).or_else(|| s.tabs.active().editor.field().selection().is_none().then_some("No text is selected"))
}

/// The grid has no keys: no result shows, or its chart has them.
fn no_grid(s: &AppState) -> Option<&'static str> {
    match shown(s) {
        Ok(r) => r.chart.has_keys().then_some("The chart shows"),
        Err(why) => Some(why),
    }
}

fn no_times(s: &AppState) -> Option<&'static str> {
    match shown(s) {
        Ok(r) => (!r.has_times()).then_some("It has no times with an offset"),
        Err(why) => Some(why),
    }
}

fn no_chart(s: &AppState) -> Option<&'static str> {
    match shown(s) {
        Ok(r) => (!r.chart.shown() || r.chart.drawn().is_none()).then_some("No chart shows"),
        Err(why) => Some(why),
    }
}

fn no_zoom(s: &AppState) -> Option<&'static str> {
    no_chart(s).or_else(|| shown(s).ok()?.chart.widget().zoom().is_none().then_some("The chart is not zoomed into"))
}

fn no_zoomed_times(s: &AppState) -> Option<&'static str> {
    let t = s.tabs.active();
    no_zoom(s).or_else(|| (t.time_range().is_none() || t.is_mcp() || shown(s).ok()?.chart.zoomed_range().is_none()).then_some(NO_RANGE))
}

fn one_series(s: &AppState) -> Option<&'static str> {
    no_chart(s).or_else(|| (shown(s).ok()?.chart.widget().items() < 2).then_some("The chart has one series"))
}

fn no_picture(s: &AppState) -> Option<&'static str> {
    no_chart(s).or_else(|| shown(s).ok()?.chart.widget().picture().is_none().then_some("No chart shows"))
}

fn nothing_to_compare(s: &AppState) -> Option<&'static str> {
    let nothing = |r: &ResultView| !r.chart.can_compare() && !r.chart.comparing();
    no_chart(s).or_else(|| nothing(shown(s).ok()?).then_some("It ran once so far"))
}

fn nowhere_to_write(s: &AppState) -> Option<&'static str> {
    no_chart(s).or_else(|| mcp_tab(s)).or_else(|| shown(s).ok()?.source.is_none().then_some("Its statement is not in the editor"))
}

fn no_azure(s: &AppState) -> Option<&'static str> {
    if !s.views().contains(&View::Azure) {
        return Some(SWITCHED_OFF);
    }
    s.azure.running(Cloud::Global).then_some("It is being listed")
}

fn one_page(s: &AppState) -> Option<&'static str> {
    s.tabs.active().page().is_some().then_some("There is one page per database")
}

fn mcp_tab(s: &AppState) -> Option<&'static str> {
    s.tabs.active().is_mcp().then_some(MCP)
}

fn no_others(s: &AppState) -> Option<&'static str> {
    let i = s.tabs.active_index();
    (!s.tabs.iter().enumerate().any(|(j, t)| j != i && !t.pinned())).then_some("There is no other to close")
}

fn none_to_the_right(s: &AppState) -> Option<&'static str> {
    (!s.tabs.iter().skip(s.tabs.active_index() + 1).any(|t| !t.pinned())).then_some("There is none to close")
}

fn all_pinned(s: &AppState) -> Option<&'static str> {
    s.tabs.iter().all(|t| t.pinned()).then_some("Every tab is pinned")
}

fn no_file(s: &AppState) -> Option<&'static str> {
    s.tabs.active().file().is_none().then_some("The tab has no file")
}

fn local_has_no_form(s: &AppState) -> Option<&'static str> {
    (s.tabs.active().connection().id == LOCAL_CONNECTION_ID).then_some("Local has no settings")
}

fn no_pins(s: &AppState) -> Option<&'static str> {
    s.pins.list().iter().all(|p| p.watch.is_some()).then_some("Nothing is pinned yet")
}

/// The selected column as the list the tab's server reads.
fn copy_list(s: &AppState) -> MenuCmd {
    MenuCmd::CopyCells(s.tabs.active().engine().sql_dialect().map_or(RowFormat::KqlList, RowFormat::SqlList))
}

/// The selected rows as a derived table for the tab's server, as in the grid's menu.
fn copy_values(s: &AppState) -> MenuCmd {
    let t = s.tabs.active();
    // Listed for a tab that speaks SQL; its connection's profile may have changed since.
    let Some(sql) = t.engine().sql_dialect() else { return copy_list(s) };
    let version = t.info().and_then(|i| i.server_version.clone());
    MenuCmd::CopyCells(RowFormat::ValuesTable(Dialect::for_server(sql, version.as_deref())))
}

fn local_time(s: &AppState) -> MenuCmd {
    MenuCmd::Chart(ChartCmd::LocalTime(!shown(s).is_ok_and(ResultView::local_time)))
}

const NOT_ON_PAGE: &str = "Not on a Query Store page";
const MCP: &str = "Not in an MCP client's tab";
const RUNNING: &str = "A query is running";
const SWITCHED_OFF: &str = "Switched off in the settings";
const NO_RANGE: &str = "This tab has no time range";

impl CommandList {
    /// The lines, for the tests: each with its text, its key, and the action it does or the part
    /// of the window its key goes to.
    #[cfg(feature = "testing")]
    pub fn told(&self) -> impl Iterator<Item = (&str, &str, Option<Action>, Option<Focus>)> {
        self.lines.iter().map(|l| match l.does {
            Do::Act(a) => (l.text.as_str(), l.key.as_str(), Some(a), None),
            Do::Press(part, _) => (l.text.as_str(), l.key.as_str(), None, Some(part)),
            _ => (l.text.as_str(), l.key.as_str(), None, None),
        })
    }
}

impl AppState {
    /// F1: the palette, over the window.
    pub(super) fn open_commands(&mut self, host: &mut dyn Host) {
        let about = self.tab_and_connection();
        let lines = lines(self);
        let mut items: Vec<PaletteItem> = lines
            .iter()
            .map(|l| PaletteItem {
                key: l.key.clone(),
                group: l.group,
                extra: l.also.to_string(),
                tells: matches!(l.does, Do::Tell(_) | Do::TellOf(..) | Do::TellFile(..)),
                ..PaletteItem::new(&l.text, "")
            })
            .collect();
        let tables = self.tables_to_find();
        items.extend(tables.iter().map(|(_, _, shown, kind)| PaletteItem { group: TABLES, tail: true, ..PaletteItem::new(shown, kind) }));
        let tables = tables.into_iter().map(|(path, name, ..)| (path, name)).collect();
        let mut palette = Palette::new(items, "Find an action, or a table…");
        palette.set_commands();
        palette.set_empty_text("Nothing does that, and no table loaded here is called so");
        palette.set_footer(&[("Enter", "does it"), ("Esc", "close")]);
        self.push_modal(host, Modal::Commands(Box::new(CommandList { palette: Box::new(palette), lines, tables, about })));
        self.grey_commands();
    }

    /// The tables and views of the active tab's schema as far as it is loaded, each with where
    /// it is, its name, how it is shown and what it is. A schema stands before the name where
    /// the engine has them, as statements write it.
    fn tables_to_find(&self) -> Vec<(SchemaPath, String, String, &'static str)> {
        let c = self.tabs.active().connection();
        let Some(cache) = self.schemas.get(&c.id).filter(|cs| cs.fits(c)).map(|cs| &cs.cache) else { return Vec::new() };
        // The groups of Azure Monitor Logs are no part of a name.
        let qualified = c.engine != Engine::AzureLogs;
        let tables = cache.every_table().filter(|(_, t)| t.kind != TableKind::Function);
        tables
            .map(|(path, t)| {
                let over = [path.database.as_deref(), path.schema.as_deref()].into_iter().flatten().filter(|_| qualified);
                let shown = over.chain([t.name.as_str()]).collect::<Vec<_>>().join(".");
                let kind = match t.kind {
                    TableKind::View => "view",
                    TableKind::MaterializedView => "materialized view",
                    TableKind::Table | TableKind::Function | TableKind::Other => "",
                };
                (path.clone(), t.name.clone(), shown, kind)
            })
            .collect()
    }

    /// Greys what cannot be done now in the palette that is open, saying why: as it opens, and
    /// as what is under it changes (a query ends, its first result comes).
    pub(super) fn grey_commands(&mut self) {
        let Some(Modal::Commands(list)) = self.modals.last() else { return };
        let whys: Vec<_> = list.lines.iter().map(|l| self.why_not(&l.does)).collect();
        let Some(Modal::Commands(list)) = self.modals.last_mut() else { return };
        for (item, why) in list.palette.items_mut().iter_mut().zip(whys) {
            item.dim = why.is_some();
            item.secondary = why.unwrap_or_default().to_string();
        }
    }

    /// Why `what` cannot be done now, in a few words; `None` where it can, or where doing it
    /// says more than this could.
    fn why_not(&self, what: &Do) -> Option<&'static str> {
        let t = self.tabs.active();
        match what {
            Do::Act(a) => self.why_not_action(*a),
            Do::Item(_, why) | Do::Press(_, why) | Do::TellOf(_, why) => why(self),
            Do::Cancel => (!self.something_runs()).then_some("Nothing is running"),
            Do::EndTransaction { commit } => self.why_no_end(*commit),
            Do::Messages => t.messages().lines.is_empty().then_some("There are none"),
            Do::Sort | Do::FilterRows => not_shown(self),
            Do::Maximize => (t.page().is_some() || !t.results_focusable()).then_some("No results show"),
            Do::Starter(_) | Do::FilterTree => None,
            Do::OnPage => t.page().is_none().then_some("No Query Store page shows"),
            Do::Tell(_) | Do::TellFile(..) => None,
        }
    }

    /// [`AppState::why_not`] for the action of a key. The match names every action: a new one
    /// needs its line in [`lines`] too.
    fn why_not_action(&self, a: Action) -> Option<&'static str> {
        let t = self.tabs.active();
        if t.page().is_some() && not_on_a_page(a) {
            return Some(NOT_ON_PAGE);
        }
        let local = t.connection().id == LOCAL_CONNECTION_ID;
        let last = self.tabs.len() - 1;
        let only = (last == 0).then_some("There is only this tab");
        let subject = || t.subject().err().map(|n| no_result(t, n));
        match a {
            Action::RunCurrent | Action::RunAll if t.page().is_some() || t.is_mcp() => None,
            Action::RunCurrent | Action::RunAll if t.activity().running() => Some(RUNNING),
            Action::RunCurrent | Action::RunAll => t.editor.field().is_empty().then_some("The editor is empty"),
            Action::ReopenTab => (self.tabs.closed_count().0 == 0).then_some("No tab was closed"),
            Action::RenameTab => mcp_tab(self),
            Action::NextTab | Action::PrevTab | Action::LastTab => only,
            Action::MoveTab { right } => only.or_else(|| match right {
                true => (self.tabs.active_index() == last).then_some("It is the last one"),
                false => (self.tabs.active_index() == 0).then_some("It is the first one"),
            }),
            Action::History { .. } => self.history.path().is_none().then_some("History is not kept"),
            // An open viewer closes whatever shows.
            Action::CellViewer => shown(self).err().filter(|_| !self.viewer_open),
            Action::Chart | Action::ChartMenu | Action::Copy { .. } => shown(self).err(),
            // While one runs, the key asks about cancelling it.
            Action::Export => subject().filter(|_| self.export.is_none()),
            Action::Pin if local => Some("It is in Local already"),
            Action::Pin | Action::Upload if t.is_mcp() => Some(MCP),
            Action::Pin => match t.subject() {
                Ok(r) => t.rerun_of(r).is_err().then_some("Its query cannot run again by itself"),
                Err(n) => Some(no_result(t, n)),
            },
            Action::Upload if local => subject(),
            Action::Upload => (!self.takes_upload()).then_some("This connection takes no rows"),
            Action::DuplicateConnection => {
                let selected = !self.panes.side_folded && matches!(self.sidebar.selected(), Some(Row::Conn { .. }));
                (!selected).then_some("Select one there first")
            }
            Action::McpRequests => (self.mcp.waiting() == 0).then_some("No request waits"),
            Action::TimeRange => (t.page().is_none() && t.time_range().is_none() && t.store_range_here().is_none()).then_some(NO_RANGE),
            Action::QueryStore if t.is_mcp() => Some(MCP),
            Action::QueryStore => (t.page().is_none() && (local || t.engine() != Engine::Mssql)).then_some("Only SQL Server keeps one"),
            Action::ShowView(v) => (!self.views().contains(&v)).then_some(SWITCHED_OFF),
            Action::Commands
            | Action::Keys
            | Action::Settings
            | Action::Switcher
            | Action::Escape
            | Action::NewTab
            | Action::CloseTab
            | Action::TabMenu
            | Action::EditorMenu
            | Action::FindTab
            | Action::Tab(_)
            | Action::Completion
            | Action::OpenFile
            | Action::SaveFile { .. }
            | Action::Focus { .. }
            | Action::Find
            | Action::RefreshSchema
            | Action::NewConnection
            | Action::FontBigger
            | Action::FontSmaller
            | Action::FontReset
            | Action::ToggleSidebar => None,
        }
    }

    /// The tab that shows and the id of its connection.
    fn tab_and_connection(&self) -> (TabId, String) {
        let t = self.tabs.active();
        (t.id(), t.connection().id.clone())
    }

    /// Line `index` of the palette was chosen: the palette closes, the keyboard goes back to
    /// where it was, and it is done as from there. What cannot be done, and a line that only
    /// tells, keep the palette open, and the status bar says why or where.
    pub(super) fn command_chosen(&mut self, host: &mut dyn Host, index: usize, now: Instant) {
        let Some(Modal::Commands(list)) = self.modals.last() else { return };
        // A COMMIT that a close or a switch waited for ended meanwhile.
        if list.about != self.tab_and_connection() {
            self.pop_modal(host);
            return self.note("The tab changed since the list opened: nothing was done", false, now);
        }
        let Some(line) = list.lines.get(index) else {
            let table = list.tables.get(index - list.lines.len()).cloned();
            self.pop_modal(host);
            if let Some((path, name)) = table {
                self.show_in_tree(host, &path, &name);
            }
            return;
        };
        let (does, key) = (line.does.clone(), line.key.clone());
        if let Some(why) = self.why_not(&does) {
            let what = line.text.trim_end_matches('…');
            return self.note(format!("{what}: {}", lower_first(why)), false, now);
        }
        match does {
            Do::Tell(how) | Do::TellOf(how, _) => return self.note(how, false, now),
            Do::TellFile(name, when) => {
                let path = kvero_platform::paths::config_dir().join(name);
                return self.note(format!("They are in {}, {when}", crate::files::display(&path)), false, now);
            }
            _ => {}
        }
        self.pop_modal(host);
        match does {
            Do::Act(a) => self.act_from_the_palette(host, a, now),
            Do::Item(cmd, _) => {
                let cmd = cmd(self);
                self.menu_chosen(host, cmd, now);
            }
            Do::Press(part, _) => self.press_key(host, part, &key, now),
            Do::OnPage => {
                self.set_focus(host, Focus::Editor);
                if let Some(k) = key_named(&key) {
                    self.page_key(host, &k, now);
                }
            }
            Do::Starter(text) => self.insert_starter(host, text),
            Do::Cancel => self.cancel_what_runs(now),
            Do::EndTransaction { commit } => self.end_transaction(host, commit, now),
            Do::FilterRows => {
                self.set_focus(host, Focus::Results);
                self.open_filter();
            }
            Do::FilterTree => self.ask_schema_filter(host),
            Do::Messages => {
                self.tabs.active_mut().show(ResultPane::Messages);
                self.set_focus(host, Focus::Results);
            }
            Do::Sort => {
                if let Some(col) = self.tabs.active().current_result().map(|r| r.grid.cursor().col) {
                    self.sort_by(host, col, now);
                }
            }
            Do::Maximize => self.toggle_maximized(host),
            Do::Tell(_) | Do::TellOf(..) | Do::TellFile(..) => {}
        }
        // A menu it opened goes on by key.
        if let Some(menu) = &mut self.menu
            && menu.hovered().is_none()
        {
            *menu = menu.clone().highlight_first();
        }
    }

    /// Does `a` as its key would have where the keyboard was: a page that shows does it its own
    /// way, and what is about the editor goes there.
    fn act_from_the_palette(&mut self, host: &mut dyn Host, a: Action, now: Instant) {
        let page = self.tabs.active().page().is_some();
        let on_page = page && (self.focus_in_use() == Focus::Editor || matches!(a, Action::RunCurrent | Action::RunAll | Action::TimeRange));
        if on_page && self.page_action(host, a, now) {
            return;
        }
        if matches!(a, Action::Completion | Action::EditorMenu | Action::Find) {
            self.set_focus(host, Focus::Editor);
        }
        self.act(host, a, now);
    }

    /// The key called `key` pressed in `part` of the window, which takes the keyboard: the
    /// editor's own keys, and the grid's and the chart's.
    pub(super) fn press_key(&mut self, host: &mut dyn Host, part: Focus, key: &str, now: Instant) {
        self.set_focus(host, part);
        if let Some(k) = key_named(key) {
            self.focused_input(host, &Input::Key(k), now);
        }
    }

    /// Why the transaction of the tab that shows cannot be committed (or rolled back) now.
    fn why_no_end(&self, commit: bool) -> Option<&'static str> {
        let t = self.tabs.active();
        match t.tx() {
            TxState::Idle => Some("No transaction is open"),
            _ if t.is_mcp() => Some(MCP),
            _ if t.activity().running() => Some(RUNNING),
            TxState::Failed if commit => Some("It failed: it can only be rolled back"),
            TxState::Open | TxState::Failed => None,
        }
    }

    /// Commits the transaction of the tab that shows, or rolls it back, as the user's own
    /// statement: it goes the way of the editor's, so a COMMIT on a protected connection asks
    /// first ([`AppState::safety_question`]).
    pub(super) fn end_transaction(&mut self, host: &mut dyn Host, commit: bool, now: Instant) {
        if let Some(why) = self.why_no_end(commit) {
            return self.note(why, false, now);
        }
        self.run_now(host, RunText::internal(if commit { "COMMIT" } else { "ROLLBACK" }), now);
        // The question says where the statement is from: not from the editor, as others are.
        if let Some(Modal::Safety { card, what: Confirm::Run { .. } }) = self.modals.last_mut() {
            card.subtitle = "ends this tab's transaction".into();
        }
    }

    /// The menu of "transaction open" in the status bar, over it: Commit and Roll back.
    pub(super) fn transaction_menu(&mut self) {
        let item = |label: &str, commit: bool| {
            let it = MenuItem::new(label, "");
            let it = match self.why_no_end(commit) {
                Some(why) => it.disabled().why(why),
                None => it,
            };
            Entry::Item(it, MenuCmd::EndTransaction { commit })
        };
        let entries = vec![item("Commit", true), item("Roll back", false)];
        let tab = self.tabs.active().id();
        let at = self.status_menu_at(StatusCmd::Transaction);
        let gap = (2.0 * self.scale).round() as i32;
        self.menu = Some(Menu::with_flip(scoped(entries, |_| Scope::Tab(tab)), (at.x, at.bottom()), (at.right(), at.y - gap)));
    }

    /// Whether something runs that Esc cancels once nothing is open over it.
    pub(super) fn something_runs(&self) -> bool {
        let t = self.tabs.active();
        t.busy() || t.activity() == Activity::Connecting || t.page().is_some_and(|p| p.busy()) || self.export.is_some()
    }

    /// Cancels the query that runs, else the export.
    pub(super) fn cancel_what_runs(&mut self, now: Instant) {
        let t = self.tabs.active();
        if t.busy() || t.activity() == Activity::Connecting || t.page().is_some_and(|p| p.busy()) {
            return self.cancel(now);
        }
        if self.export.is_some() {
            self.cancel_export(now);
        }
    }
}

/// `why` as it goes on after a colon.
fn lower_first(why: &str) -> String {
    let mut c = why.chars();
    c.next().map(|first| first.to_lowercase().chain(c).collect()).unwrap_or_default()
}

/// Whether `k` is the key that opens the palette, and closes it.
pub(super) fn is_the_key(k: &KeyInput) -> bool {
    k.key == Key::Named(NamedKey::F1) && k.mods.is_empty()
}
