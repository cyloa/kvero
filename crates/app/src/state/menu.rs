//! The context menus of the sidebar, the schema tree, the grid and the messages (the chart's is
//! `chart`'s, the list of time ranges `range`'s). Each item is built with what it does ([`MenuCmd`])
//! and what that acts on ([`Scope`]), which choosing it hands back: adding or moving an item cannot
//! make another one do something else, and one whose tab or tree no longer shows does nothing.

use std::time::Instant;

use kvero_core::config::{McpAccess, scripts_before};
use kvero_core::export::{CsvOptions, RowFormat};
use kvero_core::upload::Dialect;
use kvero_engine::TabId;
use kvero_ui::widgets::menu::{Entry, Menu, MenuAction, MenuItem};
use kvero_ui::widgets::{Host, Input, Reply, Ui};

use crate::results::{Messages, ResultKey, stale_note};
use crate::sidebar::{Group, Row};
use crate::tab::NoResult;

use super::AppState;
use super::chart::ChartCmd;

/// What a menu item's command acts on, which still has to show when the item is chosen. A menu
/// takes every key and click while it is open, but the engine's events go on: the COMMIT that
/// closing or switching a tab waited for ends, and the tab closes (another one shows in its
/// place), or it fails, and that tab shows again to say so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// What is there whichever tab shows: the sidebar's connections, groups, pins and history,
    /// the tabs the strip has no room for.
    Window,
    /// Tab `.0`, while it is the one that shows: its messages, time range and temporary tables,
    /// and what the sidebar does to it (a connection or a statement opened in it, an upload into
    /// it).
    Tab(TabId),
    /// Result `.1` of tab `.0`, while it is the one that shows there, live or stale: its grid and
    /// its chart. A run's first result takes the place of the one before with no key pressed,
    /// and so does an MCP client's run in an MCP tab.
    Result(TabId, ResultKey),
    /// The schema tree of connection `.1` as tab `.0` shows it, while that tab shows and is
    /// still on that connection: the nodes an item names are that tree's, a name goes into that
    /// tab's editor, written for its session, and a temporary table is its session's. Another
    /// tab on the same connection shows another session's temporary tables, and a COMMIT that
    /// switching the tab waited for can move it to another connection under the menu.
    Tree(TabId, String),
}

/// What a menu item stands for: what its command acts on, and the command.
pub(super) type Scoped = (Scope, MenuCmd);

/// What a menu item does when it is chosen, to what its [`Scope`] names.
#[derive(Clone, Debug)]
pub(super) enum MenuCmd {
    OpenConnection {
        id: String,
        new_tab: bool,
    },
    EditConnection(String),
    DuplicateConnection(String),
    /// "Run now": one of the scripts a connect of the connection runs.
    RunScript {
        connection: String,
        script: String,
    },
    ShowScriptOutput(String),
    /// Asks before deleting.
    DeleteConnection(String),
    NewConnection,
    LocalTab,
    /// Refreshes these pins; all of them when none is named.
    RefreshPins(Vec<String>),
    QueryPin(String),
    /// Asks before dropping.
    DropPin(String),
    /// Stops a pin under way.
    CancelPin(String),
    /// A statement of the sidebar's history, by its id there.
    FromHistory {
        id: i64,
        new_tab: bool,
    },
    SearchHistory,
    GroupMcp {
        group: String,
        level: McpAccess,
    },
    /// Node `.0` of the schema tree, a table: its first rows in a new tab.
    SelectFirstRows(u64),
    /// Node `.0` of the schema tree: its name into the editor, or onto the clipboard.
    InsertName(u64),
    CopyName(u64),
    RefreshSchema,
    CopyCells(RowFormat),
    CopyColumnName,
    ToggleViewer,
    Export,
    CopySelectedText,
    /// The message under the pointer when the menu opened, if there was one.
    CopyMessage(Option<usize>),
    CopyMessages,
    SelectAllMessages,
    /// A tab from the "+N" menu of the tabs that do not fit the strip.
    ActivateTab(TabId),
    /// The chart of the result that shows: on or off, its kind, its stacking.
    Chart(ChartCmd),
    /// The tab runs with this range from now on (the list of time ranges).
    TimeRange(kvero_core::driver::TimeRange),
    /// "Custom…" in the list of time ranges: the form for two times.
    CustomRange,
    /// "Upload to…" on the grid of a Local tab.
    UploadTo,
    /// "Upload from Local into this tab…".
    UploadFrom,
    /// "Upload…" on pin `name`: into the tab that shows when `here` ("Upload into this tab…"),
    /// else to a target the picker offers ("Upload to…"), as the item said when the menu
    /// opened, whichever tab shows by the time it is chosen.
    UploadPin {
        name: String,
        here: bool,
    },
    /// "Upload again" and "Drop" on a temporary table of the tab, by its name as statements
    /// write it.
    UploadAgain(String),
    DropTemporary(String),
}

/// An item labelled `label`, with the key that does the same, doing `cmd`.
fn item(label: &str, hint: &str, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, hint), cmd)
}

/// `entries`, each acting on what `scope` says for its command.
pub(super) fn scoped(entries: Vec<Entry<MenuCmd>>, scope: impl Fn(&MenuCmd) -> Scope) -> Vec<Entry<Scoped>> {
    let scoped = |e| match e {
        Entry::Item(it, cmd) => Entry::Item(it, (scope(&cmd), cmd)),
        Entry::Separator => Entry::Separator,
        Entry::Title(t) => Entry::Title(t),
    };
    entries.into_iter().map(scoped).collect()
}

/// `entries`, all acting on tab `tab`.
pub(super) fn on_tab(tab: TabId, entries: Vec<Entry<MenuCmd>>) -> Vec<Entry<Scoped>> {
    scoped(entries, |_| Scope::Tab(tab))
}

/// `entries`, all acting on result `key` of tab `tab`.
pub(super) fn on_result(tab: TabId, key: ResultKey, entries: Vec<Entry<MenuCmd>>) -> Vec<Entry<Scoped>> {
    scoped(entries, |_| Scope::Result(tab, key))
}

impl AppState {
    pub(super) fn menu_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let Some(menu) = &mut self.menu else { return false };
        match menu.handle(&mut ui, host, input) {
            Reply::Action(MenuAction::Chosen((scope, cmd))) => {
                self.menu = None;
                self.menu_tips.clear();
                match self.scope_gone(&scope) {
                    Some(why) => self.note(why, false, now),
                    None => self.menu_chosen(host, cmd, now),
                }
                true
            }
            Reply::Action(MenuAction::Closed) => {
                self.menu = None;
                self.menu_tips.clear();
                true
            }
            r => r.redraw() | self.menu_tip_moved(input, now),
        }
    }

    /// Why what `scope` names no longer shows, if it does not: its tab closed, or another tab
    /// shows, or one on another connection, whose tree shows in its place, or another result
    /// shows in its tab.
    fn scope_gone(&self, scope: &Scope) -> Option<&'static str> {
        let t = self.tabs.active();
        match scope {
            Scope::Window => None,
            Scope::Tab(tab) | Scope::Result(tab, _) | Scope::Tree(tab, _) if *tab != t.id() => match self.tabs.get(*tab) {
                Some(_) => Some("That tab no longer shows: nothing was done"),
                None => Some("That tab was closed"),
            },
            Scope::Result(_, key) if t.shown_result_key() != Some(*key) => Some("That result no longer shows: nothing was done"),
            Scope::Tree(_, connection) if *connection != t.connection().id => Some("That connection's schema no longer shows: nothing was done"),
            Scope::Tab(_) | Scope::Result(..) | Scope::Tree(..) => None,
        }
    }

    /// The menu of a sidebar row at `at`, if the row has one. Its items act on the window,
    /// but those that act on the tab that shows (open the connection or the statement in it,
    /// upload into it) act on that tab.
    pub(super) fn side_menu(&mut self, row: Row, at: (i32, i32)) {
        let tab = self.tabs.active().id();
        let takes_upload = self.takes_upload();
        let entries = match row {
            Row::Pin(name) if self.pins.is_pinning(&name) => vec![item("Cancel", "Delete", MenuCmd::CancelPin(name))],
            Row::Conn { id, .. } => {
                let mut v = vec![
                    item("Open", "Enter", MenuCmd::OpenConnection { id: id.clone(), new_tab: false }),
                    item("Open in a new tab", "Ctrl+Enter", MenuCmd::OpenConnection { id: id.clone(), new_tab: true }),
                    Entry::Separator,
                ];
                v.extend(self.script_entries(&id));
                v.extend([
                    item("Edit…", "F2", MenuCmd::EditConnection(id.clone())),
                    item("Duplicate", "Ctrl+D", MenuCmd::DuplicateConnection(id.clone())),
                    item("New connection…", "Ctrl+N", MenuCmd::NewConnection),
                    Entry::Separator,
                    Entry::Item(MenuItem::new("Delete…", "Delete").danger(), MenuCmd::DeleteConnection(id)),
                ]);
                v
            }
            Row::Local => {
                let mut v = vec![item("Open a Local tab", "Enter", MenuCmd::LocalTab), item("Refresh all pins", "", MenuCmd::RefreshPins(Vec::new()))];
                if takes_upload {
                    v.push(Entry::Separator);
                    v.push(item("Upload from Local into this tab…", "Ctrl+Shift+L", MenuCmd::UploadFrom));
                }
                v
            }
            Row::Group(Group::Named(group)) => McpAccess::ALL
                .iter()
                .map(|a| item(&format!("MCP for the group: {}", a.key()), "", MenuCmd::GroupMcp { group: group.clone(), level: *a }))
                .collect(),
            Row::History(id) => vec![
                item("Insert at the caret", "Enter", MenuCmd::FromHistory { id, new_tab: false }),
                item("Open in a new tab", "Ctrl+Enter", MenuCmd::FromHistory { id, new_tab: true }),
                Entry::Separator,
                item("Search the history…", "Ctrl+R", MenuCmd::SearchHistory),
            ],
            Row::Pin(name) => vec![
                item("Query in a Local tab", "Enter", MenuCmd::QueryPin(name.clone())),
                item("Refresh", "", MenuCmd::RefreshPins(vec![name.clone()])),
                item("Refresh all", "", MenuCmd::RefreshPins(Vec::new())),
                item(if takes_upload { "Upload into this tab…" } else { "Upload to…" }, "", MenuCmd::UploadPin { name: name.clone(), here: takes_upload }),
                Entry::Separator,
                Entry::Item(MenuItem::new("Drop…", "Delete").danger(), MenuCmd::DropPin(name)),
            ],
            _ => return,
        };
        let scope = |cmd: &MenuCmd| match cmd {
            MenuCmd::OpenConnection { new_tab: false, .. } | MenuCmd::FromHistory { new_tab: false, .. } | MenuCmd::UploadFrom => Scope::Tab(tab),
            MenuCmd::UploadPin { here: true, .. } => Scope::Tab(tab),
            _ => Scope::Window,
        };
        self.menu = Some(Menu::new(scoped(entries, scope), at));
    }

    /// The menu of the tabs the strip has no room for, at `at`: each by its name and
    /// connection.
    pub(super) fn tab_menu(&mut self, at: (i32, i32)) {
        let labels = self.tab_labels();
        let entries =
            self.strip.hidden().into_iter().filter_map(|i| Some(item(&labels.get(i)?.0, &labels[i].1, MenuCmd::ActivateTab(self.tabs.id_at(i)?)))).collect();
        self.menu = Some(Menu::new(scoped(entries, |_| Scope::Window), at));
    }

    /// The menu of node `node` of the schema tree of `connection` at `at`; a table's starts
    /// with its first rows, which it highlights.
    pub(super) fn schema_menu(&mut self, connection: &str, node: u64, is_table: bool, named: bool, at: (i32, i32)) {
        let mut entries = Vec::new();
        if is_table {
            entries.push(item("SELECT first 100 rows", "", MenuCmd::SelectFirstRows(node)));
        }
        if named {
            entries.push(item("Insert the name", "Enter", MenuCmd::InsertName(node)));
            entries.push(item("Copy the name", "", MenuCmd::CopyName(node)));
            entries.push(Entry::Separator);
        }
        entries.push(item("Refresh the schema", "F5", MenuCmd::RefreshSchema));
        let tab = self.tabs.active().id();
        let menu = Menu::new(scoped(entries, |_| Scope::Tree(tab, connection.to_string())), at);
        self.menu = Some(if is_table { menu.highlight_first() } else { menu });
    }

    /// The menu of a temporary table of the active tab in the schema tree (node `node`, its
    /// name as statements write it `table`), at `at`: the table is the tab's session's, and its
    /// node that tab's tree's.
    pub(super) fn temporary_menu(&mut self, connection: &str, node: u64, table: &str, gone: bool, at: (i32, i32)) {
        let tab = self.tabs.active().id();
        let mut entries = Vec::new();
        if !gone {
            entries.push(item("Insert the name", "Enter", MenuCmd::InsertName(node)));
            entries.push(item("Copy the name", "", MenuCmd::CopyName(node)));
            entries.push(Entry::Separator);
        }
        // The session that held it is gone: the upload is done again into the new one. A table
        // still there keeps its name, which another upload cannot take.
        if gone {
            entries.push(item("Upload again…", "", MenuCmd::UploadAgain(table.to_string())));
        }
        let drop = if gone { MenuItem::new("Remove from the list", "") } else { MenuItem::new("Drop", "").danger() };
        entries.push(Entry::Item(drop, MenuCmd::DropTemporary(table.to_string())));
        let scope = |cmd: &MenuCmd| match cmd {
            MenuCmd::InsertName(_) | MenuCmd::CopyName(_) => Scope::Tree(tab, connection.to_string()),
            _ => Scope::Tab(tab),
        };
        self.menu = Some(Menu::new(scoped(entries, scope), at));
    }

    /// Whether the active tab takes an upload: a tab of the user's on a server connection.
    fn takes_upload(&self) -> bool {
        let t = self.tabs.active();
        !t.is_mcp()
            && t.connection().id != kvero_engine::LOCAL_CONNECTION_ID
            && kvero_core::upload::target_problem(t.engine(), t.connection().read_only).is_none()
    }

    /// The grid's context menu at `at`, for the result that shows.
    pub(super) fn grid_menu(&mut self, at: (i32, i32)) {
        let tab = self.tabs.active().id();
        let Some(key) = self.tabs.active().shown_result_key() else { return };
        // The list is written as the tab's server reads it, for pasting into its SQL.
        let dialect = self.tabs.active().engine();
        let copy = |label: &str, hint: &str, format| item(label, hint, MenuCmd::CopyCells(format));
        let mut entries = vec![
            copy("Copy", "Ctrl+C", RowFormat::SpreadsheetTsv { header: false }),
            copy("Copy with column names", "Ctrl+Shift+C", RowFormat::SpreadsheetTsv { header: true }),
            copy("Copy as CSV", "", RowFormat::Csv(CsvOptions::clipboard())),
            copy("Copy as JSON", "", RowFormat::JsonArray),
            match dialect.sql_dialect() {
                Some(sql) => copy("Copy as SQL list ('a','b',…)", "", RowFormat::SqlList(sql)),
                None => copy("Copy as KQL list ('a','b',…)", "", RowFormat::KqlList),
            },
        ];
        // A derived table of the rows for the FROM or JOIN of a statement on the tab's server
        // (PLAN-UPLOAD section 8); MySQL's form depends on its version. KQL has no such table.
        if let Some(sql) = dialect.sql_dialect() {
            let version = self.tabs.active().info().and_then(|i| i.server_version.clone());
            entries.push(copy("Copy as VALUES table", "", RowFormat::ValuesTable(Dialect::for_server(sql, version.as_deref()))));
        }
        entries.extend([item("Copy column name", "", MenuCmd::CopyColumnName), Entry::Separator]);
        // A Local result goes to a server's temporary table (PLAN-UPLOAD).
        if self.tabs.active().connection().id == kvero_engine::LOCAL_CONNECTION_ID {
            entries.push(item("Upload to…", "Ctrl+Shift+L", MenuCmd::UploadTo));
        }
        entries.extend([
            item(if self.viewer_open { "Hide the cell viewer" } else { "Show the cell viewer" }, "F3", MenuCmd::ToggleViewer),
            item("Show as a chart", "F4", MenuCmd::Chart(ChartCmd::Toggle)),
            item("Export…", "Ctrl+E", MenuCmd::Export),
        ]);
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
    }

    /// The entries of a connection's menu for the scripts a connect of it runs, its SSH
    /// profiles' and its own (PLAN-CONNECT-SCRIPT section 3): "Run now", and "Show last output"
    /// once a run of it ended. Each names its script when there are several.
    fn script_entries(&self, id: &str) -> Vec<Entry<MenuCmd>> {
        let Some(c) = self.conns.file.connection(id) else { return Vec::new() };
        let uses = scripts_before(c, self.conns.file.ssh_profiles());
        if uses.is_empty() {
            return Vec::new();
        }
        let mut v = Vec::new();
        for name in uses.iter().map(|u| u.name) {
            let (run, show) = if uses.len() == 1 {
                (format!("Run {name} now"), "Show last output".to_string())
            } else {
                (format!("Run {name} now"), format!("Show last output of {name}"))
            };
            v.push(item(&run, "", MenuCmd::RunScript { connection: id.to_string(), script: name.to_string() }));
            let shown = MenuItem::new(&show, "");
            let shown = if self.scripts.ran(name) { shown } else { shown.disabled() };
            v.push(Entry::Item(shown, MenuCmd::ShowScriptOutput(name.to_string())));
        }
        v.push(Entry::Separator);
        v
    }

    /// The messages' menu at `at`, for the message under the pointer at (x, y).
    pub(super) fn messages_menu(&mut self, at: (i32, i32), x: f64, y: f64) {
        let t = self.tabs.active();
        let (tab, m) = (t.id(), t.messages());
        let message = m.message_at(x, y);
        let on = |item: MenuItem, yes: bool, cmd| Entry::Item(if yes { item } else { item.disabled() }, cmd);
        let entries = vec![
            on(MenuItem::new("Copy", "Ctrl+C"), m.selected_text().is_some(), MenuCmd::CopySelectedText),
            on(MenuItem::new("Copy this message", ""), message.is_some(), MenuCmd::CopyMessage(message)),
            on(MenuItem::new("Copy all messages", ""), !m.lines.is_empty(), MenuCmd::CopyMessages),
            Entry::Separator,
            on(MenuItem::new("Select all", "Ctrl+A"), !m.lines.is_empty(), MenuCmd::SelectAllMessages),
        ];
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// Does `cmd`, whose scope still shows ([`AppState::menu_input`] checked it).
    fn menu_chosen(&mut self, host: &mut dyn Host, cmd: MenuCmd, now: Instant) {
        let tab = self.tabs.active().id();
        match cmd {
            MenuCmd::OpenConnection { id, new_tab } => self.open_connection(host, &id, new_tab),
            MenuCmd::EditConnection(id) => self.edit_connection(host, &id, false),
            MenuCmd::DuplicateConnection(id) => self.duplicate_connection(host, &id, now),
            MenuCmd::RunScript { connection, script } => self.run_script_now(&connection, &script, now),
            MenuCmd::ShowScriptOutput(script) => self.show_script_output(host, &script),
            MenuCmd::DeleteConnection(id) => self.confirm_delete(host, &id),
            MenuCmd::NewConnection => self.new_connection(host, now),
            MenuCmd::LocalTab => {
                self.local_tab(host);
            }
            MenuCmd::RefreshPins(names) => self.refresh_pins(host, names, now),
            MenuCmd::QueryPin(name) => self.query_pin(host, &name),
            MenuCmd::DropPin(name) => self.confirm_drop(host, &name),
            MenuCmd::CancelPin(name) => self.cancel_pin(&name),
            MenuCmd::FromHistory { id, new_tab } => self.side_history_chosen(host, id, new_tab, now),
            MenuCmd::SearchHistory => self.open_history(host, false, now),
            MenuCmd::GroupMcp { group, level } => self.set_group_mcp(host, &group, level, now),
            MenuCmd::SelectFirstRows(node) => self.select_first_rows(host, node, now),
            MenuCmd::InsertName(node) => self.insert_schema_name(host, node),
            MenuCmd::CopyName(node) => self.copy_schema_name(host, node, now),
            MenuCmd::RefreshSchema => self.refresh_schema(now),
            MenuCmd::CopyCells(format) => self.copy_cells(host, format, now),
            MenuCmd::CopyColumnName => self.copy_column_name(host, now),
            MenuCmd::ToggleViewer => self.toggle_viewer(host),
            MenuCmd::Export => self.open_export(host, now),
            MenuCmd::CopySelectedText => self.copy_from_messages(host, Messages::selected_text, "Copied the selected text", now),
            MenuCmd::CopyMessage(k) => self.copy_from_messages(host, |m| Some(m.lines.get(k?)?.text.clone()), "Copied the message", now),
            MenuCmd::CopyMessages => self.copy_from_messages(host, Messages::copy_all, "Copied the messages", now),
            MenuCmd::SelectAllMessages => self.tabs.active_mut().messages_mut().select_all(),
            MenuCmd::ActivateTab(to) => self.activate(host, to),
            MenuCmd::Chart(cmd) => self.chart_command(host, cmd, now),
            MenuCmd::TimeRange(range) => self.pick_range(tab, range),
            MenuCmd::CustomRange => self.open_custom_range(host, tab),
            MenuCmd::UploadTo => self.upload_to(host, now),
            MenuCmd::UploadFrom => self.upload_from(host, now),
            MenuCmd::UploadPin { name, here } => self.upload_pin(host, &name, here, now),
            MenuCmd::UploadAgain(table) => self.upload_again(host, tab, &table, now),
            MenuCmd::DropTemporary(table) => self.drop_temporary(tab, &table, now),
        }
    }

    /// Copies `text` and says `what` was copied, or why it could not be.
    pub(super) fn copy_and_note(&mut self, host: &mut dyn Host, text: &str, what: &str, now: Instant) {
        match host.copy_text(text) {
            Ok(()) => self.note(what, false, now),
            Err(e) => self.note(format!("Could not copy: {e}"), true, now),
        }
    }

    /// "Copy column name": copies the names of the selected columns of the result that shows.
    fn copy_column_name(&mut self, host: &mut dyn Host, now: Instant) {
        let names = match self.tabs.active().shown() {
            Ok(r) => r.column_names(),
            Err(NoResult::Stale) => return self.note(stale_note("copy"), false, now),
            Err(NoResult::None) => None,
        };
        if let Some(n) = names {
            self.copy_and_note(host, &n, &format!("Copied {n}"), now);
        }
    }

    /// Copies what `text` takes from the messages of the tab that shows, and says `what` was
    /// copied; nothing when there is nothing to copy.
    fn copy_from_messages(&mut self, host: &mut dyn Host, text: impl FnOnce(&Messages) -> Option<String>, what: &str, now: Instant) {
        if let Some(text) = text(self.tabs.active().messages()) {
            self.copy_and_note(host, &text, what, now);
        }
    }
}
