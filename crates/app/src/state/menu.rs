//! The context menus of the sidebar, the schema tree, the grid and the messages (the chart's is
//! `chart`'s, the list of time ranges `range`'s, a tab's in the strip `tab_menu`'s, the editor's
//! `starters`'). Each item is built with what it does ([`MenuCmd`]) and what that acts on
//! ([`Scope`]), which choosing it hands back: adding or moving an item cannot make another one do
//! something else, and one whose tab or tree no longer shows does nothing.

use std::time::Instant;

use kvero_core::config::{McpAccess, scripts_before};
use kvero_core::export::{CsvOptions, RowFormat};
use kvero_core::query::refine::{How, Value, path_text, refine};
use kvero_core::query_store::Span;
use kvero_core::upload::Dialect;
use kvero_core::value::Cell;
use kvero_engine::{SessionId, TabId, TxState};
use kvero_ui::widgets::menu::{Entry, Menu, MenuAction, MenuItem};
use kvero_ui::widgets::{Host, Input, Reply, Ui};
use kvero_ui::window::{Key, NamedKey};

use crate::keymap::Focus;
use crate::results::details::{self, At};
use crate::results::{Messages, ResultKey, stale_note};
use kvero_core::config::azure::{AzField, AzScope, AzValue, is_built};

use super::azure::server_entry;
use super::azure_menu::AzChoice;
use crate::sidebar::{AzNode, Group, Row, Section};
use crate::tab::{News, NoResult, QueryTab};

use super::AppState;
use super::chart::ChartCmd;
use super::operation::operation_query;
use super::query_store::{Ask, StoreOf};
use super::tab_menu::Closing;

/// What a menu item's command acts on, which still has to show when the item is chosen. A menu
/// takes every key and click while it is open, but the engine's events go on: the COMMIT that
/// closing or switching a tab waited for ends, and the tab closes (another one shows in its
/// place), or it fails, and that tab shows again to say so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// What is there whichever tab shows: the sidebar's connections, groups, pins and history,
    /// the tabs the strip has no room for.
    Window,
    /// Tab `.0` while it is open, whether it shows or not: the tab strip's menu of a tab.
    Open(TabId),
    /// Tab `.0`, while it is the one that shows: its messages, time range and temporary tables,
    /// and what the sidebar does to it (a connection or a statement opened in it, an upload into
    /// it).
    Tab(TabId),
    /// Tab `.0` while it shows and is on its session `.1`: a query of a Query Store page, whose
    /// number is of the server that session is on. Where the connection's profile goes to
    /// another server, the tab gets another session, and there the number is another query's.
    Session(TabId, SessionId),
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
    /// A new connection's form, for one in this group.
    NewConnection(Option<String>),
    LocalTab,
    /// Refreshes these pins; all of them when none is named.
    RefreshPins(Vec<String>),
    /// Refresh on a row of the Azure view: its part, or everything for none.
    RefreshAzure(Option<AzNode>),
    /// A setting of the Azure view with choices, on a row (the view's own for none): the
    /// second menu, at the same place.
    AzureChoose {
        node: Option<AzNode>,
        choice: AzChoice,
        at: (i32, i32),
    },
    /// Back from that second menu to the one it was chosen in, at the same place.
    AzureBack {
        node: Option<AzNode>,
        choice: AzChoice,
        at: (i32, i32),
    },
    /// Gives up the listing that runs.
    StopAzure,
    /// Writes a setting of the Azure view; `what` is the note that says it was done.
    AzureSet {
        scope: AzScope,
        field: AzField,
        value: Option<AzValue>,
        what: String,
    },
    AzureSignIn,
    /// How the Azure view groups and which kinds it shows.
    AzureShow(crate::azure_tree::AzShow),
    /// The connection form, filled from a listed resource or database, for a profile of its own.
    AzureSaveAs(String),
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
    /// Node `.0` of the schema tree, a line of a Query Store: its query opened and run, or its
    /// script written into a tab.
    OpenStoreNode(u64),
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
    /// The block whose KQL error named a table or a column in App Insights' other naming, in
    /// the target's names ([`crate::tab::QueryTab::rewrite_names`]).
    RewriteNames,
    /// A tab from the "+N" menu of the tabs that do not fit the strip.
    ActivateTab(TabId),
    /// The tab strip's menu of a tab: its name typed in place, a copy of it, the tab pinned or
    /// not, another connection for it (the switcher, over the tab), closing it or other tabs,
    /// the closed tab reopened, the path of its file copied.
    RenameTab(TabId),
    DuplicateTab(TabId),
    PinTab(TabId, bool),
    TabConnection(TabId),
    CloseTab(TabId),
    CloseTabs(TabId, Closing),
    ReopenTab,
    CopyTabPath(TabId),
    /// The strip's own menu, past its tabs: a new tab, a tab found by its name.
    NewTab,
    FindTab,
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
    /// "Open the row" and "Close the row" on the grid: the selected rows (Space).
    ToggleRows,
    /// "Close the row" on a line of open row `.0` (a row of the grid's).
    CloseRow(u64),
    /// Text from an open row's line onto the clipboard, and what the status bar says of it.
    CopyText {
        text: String,
        what: String,
    },
    /// "Add | where …" and its kin: the statement the result that shows came from, `from`,
    /// becomes `to` in the editor, and runs; `written` is what was added, for the status bar.
    Refine {
        from: String,
        to: String,
        written: String,
    },
    /// "Show this operation" on a row of a result on Azure Monitor Logs: the query that lists
    /// the items of the row's operation, made when the menu opened.
    ShowOperation(String),
    /// What is asked about the query of a row of a result over a Query Store.
    AskStore(StoreOf, Ask),
    /// "Catch every run…" for the query a watch looks at, whatever result the tab shows.
    CatchWatched(StoreOf, i64),
    /// "Show this plan": the plan's XML of result row `row` in the cell viewer.
    ShowStorePlan(u64),
    /// The recorded text of query `query`, in a tab of its own.
    OpenStoreText {
        of: StoreOf,
        query: i64,
        text: String,
    },
    /// Who ran it, from the watch in this table of Local.
    WhoRan(String),
    StopWatch,
    /// Clears the message that a watch ended.
    WatchRead,
    /// Shows that message whole.
    WatchReason,
    /// Searches for `piece` of a statement in the telemetry of a connection still to be chosen.
    FindInLogs {
        query: i64,
        piece: String,
        ago: String,
    },
    /// The range over a Query Store that stands in the statement under the caret, picked anew.
    StoreRange(Span),
    /// A starter query from the editor's menu, by its text.
    InsertStarter(&'static str),
    /// The editor's menu: its statement or all of it run, one of the editor's own keys, and on
    /// to the tab's menu.
    RunEditor {
        all: bool,
    },
    EditorKey(&'static str),
    TabMenu,
    /// "Pin into Local…" on the grid.
    PinResult,
    /// The transaction of the tab, from the status bar.
    EndTransaction {
        commit: bool,
    },
    /// What the menus of the Query Store's page offer beyond the store's own items.
    Page(super::store_page::PageCmd),
}

/// The longest a menu item shows of what it writes into the query; more is cut with `…`.
const WRITTEN_CHARS: usize = 80;

/// What an item says it writes into the query, `how`, on one line; and all it writes, for its
/// tooltip, where the label does not say it all. What fits in [`WRITTEN_CHARS`] is said as it
/// is written; anything longer says what it does, its clause's word and the end left out: a cut
/// at its end would take the operator and the value, which tell `== 2` from `!= 2` (a value
/// deep in a dynamic has a long path).
fn written_label(written: &str, how: How) -> (String, Option<String>) {
    let one: String = written.chars().map(|c| if c == '\n' || c == '\r' { '⏎' } else { c }).collect();
    if one.chars().count() <= WRITTEN_CHARS {
        return (format!("Add {one}"), None);
    }
    let word = |s: &str| s.split(' ').next().unwrap_or("").to_string();
    let clause = match one.strip_prefix("| ") {
        Some(rest) => format!("| {}", word(rest)),
        None => word(&one),
    };
    let what = match how {
        How::Only => "only this value",
        How::Without => "all but this value",
        How::Extend => "this value as a column",
    };
    (format!("Add {clause} …: {what}"), Some(one))
}

/// An item labelled `label`, with the key that does the same, doing `cmd`.
pub(super) fn item(label: &str, hint: &str, cmd: MenuCmd) -> Entry<MenuCmd> {
    Entry::Item(MenuItem::new(label, hint), cmd)
}

/// `entries`, each acting on what `scope` says for its command.
pub(super) fn scoped(entries: Vec<Entry<MenuCmd>>, scope: impl Fn(&MenuCmd) -> Scope) -> Vec<Entry<Scoped>> {
    let scoped = |e| match e {
        Entry::Item(it, cmd) => Entry::Item(it, (scope(&cmd), cmd)),
        Entry::Separator => Entry::Separator,
        Entry::Title(t) => Entry::Title(t),
        Entry::About(t) => Entry::About(t),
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

/// What a key does between a menu and the second one a choice of it opens: Right opens the one
/// the highlighted item stands for, and Esc and Left go back from it.
fn between_menus(menu: &Menu<Scoped>, input: &Input) -> Option<Scoped> {
    let Input::Key(k) = input else { return None };
    let mut items = menu.entries().iter().enumerate().filter_map(|(i, e)| match e {
        Entry::Item(_, chosen) => Some((i, chosen)),
        _ => None,
    });
    let found = match &k.key {
        Key::Named(NamedKey::Escape | NamedKey::ArrowLeft) => items.find(|(_, (_, cmd))| matches!(cmd, MenuCmd::AzureBack { .. })),
        Key::Named(NamedKey::ArrowRight) => {
            items.find(|(i, (_, cmd))| menu.hovered() == Some(*i) && matches!(cmd, MenuCmd::AzureChoose { .. } | MenuCmd::TabMenu))
        }
        _ => None,
    };
    found.map(|(_, chosen)| chosen.clone())
}

impl AppState {
    pub(super) fn menu_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let Some(menu) = &mut self.menu else { return false };
        let reply = match between_menus(menu, input) {
            Some(chosen) => Reply::Action(MenuAction::Chosen(chosen)),
            None => menu.handle(&mut ui, host, input),
        };
        match reply {
            Reply::Action(MenuAction::Chosen((scope, cmd))) => {
                self.menu = None;
                self.menu_tips.clear();
                match self.scope_gone(&scope) {
                    Some(why) => self.note(why, false, now),
                    None => self.menu_chosen(host, cmd, now),
                }
                // A menu a key opened out of this one goes on by key: from what is set.
                if matches!(input, Input::Key(_))
                    && let Some(menu) = &mut self.menu
                    && menu.hovered().is_none()
                {
                    menu.set_hovered(menu.entries().iter().position(|e| matches!(e, Entry::Item(it, _) if it.checked == Some(true))));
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
            Scope::Open(tab) => self.tabs.get(*tab).is_none().then_some("That tab was closed"),
            Scope::Tab(tab) | Scope::Session(tab, _) | Scope::Result(tab, _) | Scope::Tree(tab, _) if *tab != t.id() => match self.tabs.get(*tab) {
                Some(_) => Some("That tab no longer shows: nothing was done"),
                None => Some("That tab was closed"),
            },
            Scope::Result(_, key) if t.shown_result_key() != Some(*key) => Some("That result no longer shows: nothing was done"),
            Scope::Tree(_, connection) if *connection != t.connection().id => Some("That connection's schema no longer shows: nothing was done"),
            Scope::Session(_, session) if t.session() != *session => Some("The connection changed since the menu opened: nothing was done"),
            Scope::Tab(_) | Scope::Session(..) | Scope::Result(..) | Scope::Tree(..) => None,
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
                    item("New connection…", "Ctrl+N", MenuCmd::NewConnection(None)),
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
            // Ctrl+N asks for one in no group: the item that starts in this one has no key.
            Row::Group(Group::Named(group)) => {
                let mut v = vec![item("New connection…", "", MenuCmd::NewConnection(Some(group.clone()))), Entry::Separator];
                v.extend(
                    McpAccess::ALL.iter().map(|a| item(&format!("MCP for the group: {}", a.key()), "", MenuCmd::GroupMcp { group: group.clone(), level: *a })),
                );
                v
            }
            Row::Section(Section::Connections) | Row::Group(Group::Local) => vec![item("New connection…", "Ctrl+N", MenuCmd::NewConnection(None))],
            Row::History(id) => vec![
                item("Insert at the caret", "Enter", MenuCmd::FromHistory { id, new_tab: false }),
                item("Open in a new tab", "Ctrl+Enter", MenuCmd::FromHistory { id, new_tab: true }),
                Entry::Separator,
                item("Search the history…", "Ctrl+R", MenuCmd::SearchHistory),
            ],
            Row::Section(Section::Azure) if self.conns.azure(kvero_core::config::Cloud::Global).is_some() => self.azure_header_menu(at),
            Row::Az(r) => self.azure_menu(&r.node, at),
            Row::Pin(name) if self.pins.get(&name).is_some_and(|p| p.watch.is_some()) => {
                let label = if takes_upload { "Upload into this tab…" } else { "Upload to…" };
                let upload = item(label, "", MenuCmd::UploadPin { name: name.clone(), here: takes_upload });
                self.watch_pin_menu(&name, upload)
            }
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

    /// The menu of a row of the Azure view: a resource opens as a connection; every row but a
    /// kind's heading has the settings of its level; a tenant, a subscription and a server
    /// refresh their part; each copies what names it in Azure.
    fn azure_menu(&self, node: &AzNode, at: (i32, i32)) -> Vec<Entry<MenuCmd>> {
        let mut v = self.azure_row_menu(node);
        let settings = self.azure_settings_entries(node, at);
        if !settings.is_empty() {
            // After the opening items, before Refresh.
            let at_refresh = v.iter().position(|e| matches!(e, Entry::Item(_, MenuCmd::RefreshAzure(_)))).unwrap_or(v.len());
            let mut block = settings;
            block.push(Entry::Separator);
            v.splice(at_refresh..at_refresh, block);
        }
        v
    }

    /// [`AppState::azure_menu`] without the settings. A resource saved as a profile has the
    /// profile's form in their place.
    fn azure_row_menu(&self, node: &AzNode) -> Vec<Entry<MenuCmd>> {
        let copy = |label: &str, text: String, what: &str| item(label, "", MenuCmd::CopyText { text, what: format!("Copied {what}") });
        // Where the listing failed as the Azure CLI has to sign in again.
        let sign_in = || {
            let command = self.sidebar.azure_look(node).and_then(|l| l.sign_in.clone());
            command.map(|c| item("Copy sign-in command", "", MenuCmd::CopyText { what: format!("Copied `{c}`: run it in a terminal, then Refresh"), text: c }))
        };
        // The profile's form for a resource one names, else a profile made of the listed one.
        let save = |id: &str| match is_built(id) {
            true => item("Save as connection…", "", MenuCmd::AzureSaveAs(id.to_string())),
            false => item("Edit the connection…", "", MenuCmd::EditConnection(id.to_string())),
        };
        let refresh = item("Refresh", "", MenuCmd::RefreshAzure(Some(node.clone())));
        match node {
            AzNode::Resource(id) => {
                let mut v = vec![
                    item("Open", "Enter", MenuCmd::OpenConnection { id: id.clone(), new_tab: false }),
                    item("Open in a new tab", "Ctrl+Enter", MenuCmd::OpenConnection { id: id.clone(), new_tab: true }),
                    Entry::Separator,
                    refresh,
                ];
                if let Some(b) = self.conns.listed(id)
                    && let Some(listed) = self.conns.azure(kvero_core::config::Cloud::Global).and_then(|a| a.listing.entries.get(b.entry)).map(|e| &e.item)
                {
                    v.push(Entry::Separator);
                    match (&listed.target, &listed.host) {
                        (Some(t), _) => v.push(copy("Copy ID", t.clone(), "the ID")),
                        (None, Some(h)) => v.push(copy("Copy server address", h.clone(), "the server's address")),
                        (None, None) => {}
                    }
                    v.push(copy("Copy resource ID", listed.arm_id.clone(), "the resource ID"));
                    // A workspace-based App Insights resource's Log Analytics workspace, when the
                    // listing has it.
                    if let Some(ws) = self.azure_workspace_of(id) {
                        v.insert(2, item("Open its workspace", "", MenuCmd::OpenConnection { id: ws, new_tab: true }));
                    }
                    v.push(Entry::Separator);
                    v.push(save(id));
                }
                v
            }
            AzNode::Tenant(t) => {
                [Some(refresh), sign_in(), Some(Entry::Separator), Some(copy("Copy ID", t.clone(), "the tenant ID"))].into_iter().flatten().collect()
            }
            AzNode::Subscription(s) => {
                [Some(refresh), sign_in(), Some(Entry::Separator), Some(copy("Copy ID", s.clone(), "the subscription ID"))].into_iter().flatten().collect()
            }
            AzNode::Server(sub, host) => {
                let mut v = Vec::new();
                // A managed instance's row opens the whole instance.
                let opens = self.sidebar.azure_look(node).and_then(|l| l.conn.as_ref()).map(|c| c.id.clone());
                if let Some(id) = opens.clone() {
                    v.push(item("Open", "Enter", MenuCmd::OpenConnection { id: id.clone(), new_tab: false }));
                    v.push(item("Open in a new tab", "Ctrl+Enter", MenuCmd::OpenConnection { id, new_tab: true }));
                    v.push(Entry::Separator);
                }
                v.extend([refresh, Entry::Separator, copy("Copy server address", host.clone(), "the server's address")]);
                let listed = self.conns.azure(kvero_core::config::Cloud::Global).and_then(|a| server_entry(&a.listing, sub, host));
                if let Some(e) = listed {
                    v.push(copy("Copy resource ID", e.item.arm_id.clone(), "the resource ID"));
                }
                if let Some(id) = opens {
                    v.push(Entry::Separator);
                    v.push(save(&id));
                }
                v
            }
            AzNode::Kind(..) | AzNode::Group(..) => vec![refresh],
        }
    }

    /// The menu of the tabs the strip has no room for, at `at`: each by its name and
    /// connection, an open transaction's mark and what came in since it showed, which the
    /// strip cannot show for them.
    pub(super) fn tab_menu(&mut self, at: (i32, i32)) {
        let labels = self.tab_labels();
        let entry = |i: usize| {
            let (name, connection) = labels.get(i)?;
            let t = self.tabs.get(self.tabs.id_at(i)?)?;
            let tx = match t.tx() {
                TxState::Open => Some("TX"),
                TxState::Failed => Some("TX!"),
                TxState::Idle => None,
            };
            let news = t.news().map(|n| match n {
                News::Ended => "done",
                News::Failed => "failed",
            });
            let hint = tx.into_iter().chain(news).chain([connection.as_str()]).collect::<Vec<_>>().join(" · ");
            Some(item(name, &hint, MenuCmd::ActivateTab(self.tabs.id_at(i)?)))
        };
        let entries = self.strip.hidden().into_iter().filter_map(entry).collect();
        self.menu = Some(Menu::new(scoped(entries, |_| Scope::Window), at));
    }

    /// The menu of node `node` of the schema tree of `connection` at `at`; a table's starts
    /// with its first rows (`first_rows`, what that entry is called), which it highlights, and
    /// that of a line of a Query Store with what Enter does there (`opens`).
    pub(super) fn schema_menu(&mut self, connection: &str, node: u64, first_rows: Option<&str>, opens: Option<&str>, named: bool, at: (i32, i32)) {
        let mut entries = Vec::new();
        let is_table = first_rows.is_some();
        if let Some(label) = first_rows {
            entries.push(item(label, "", MenuCmd::SelectFirstRows(node)));
        }
        if let Some(label) = opens {
            entries.push(item(label, "Enter", MenuCmd::OpenStoreNode(node)));
            entries.push(Entry::Separator);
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
    pub(super) fn takes_upload(&self) -> bool {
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
        // A row's columns under it; and for one cell, its value into the query.
        let mut tips = Vec::new();
        if let Some(r) = self.tabs.active().current_result() {
            // Named for what Space does: the selected rows, or the cursor's of a large selection.
            let open = r.grid.toggle_rows().is_some_and(|mut rows| rows.all(|row| r.grid.is_open(row)));
            entries.push(item(if open { "Close the row" } else { "Open the row" }, "Space", MenuCmd::ToggleRows));
            let one = r.grid.selection().filter(|s| s.rows.start() == s.rows.end() && s.cols.start() == s.cols.end());
            if let Some(sel) = one
                && let Some(row) = r.row_at(*sel.rows.start())
            {
                let col = *sel.cols.start();
                let cell = r.set.cell(row, col).unwrap_or(Cell::Null);
                entries.extend(self.refine_entries(col, Value::Cell(cell), false, &mut tips));
            }
            // Azure Monitor Logs: every item of the cursor's row's operation, in a new tab.
            if let Some((_, query)) = r.row_at(r.grid.cursor().row).and_then(|row| operation_query(self.tabs.active(), row, self.wall())) {
                entries.push(item("Show this operation", "", MenuCmd::ShowOperation(query)));
            }
            // SQL Server's Query Store: the questions about the cursor's row's query.
            if let Some(row) = r.row_at(r.grid.cursor().row) {
                entries.extend(self.store_entries(row, &mut tips));
            }
            entries.push(Entry::Separator);
        }
        // A Local result goes to a server's temporary table (PLAN-UPLOAD).
        if self.tabs.active().connection().id == kvero_engine::LOCAL_CONNECTION_ID {
            entries.push(item("Upload to…", "Ctrl+Shift+L", MenuCmd::UploadTo));
        }
        entries.extend([
            item(if self.viewer_open { "Hide the cell viewer" } else { "Show the cell viewer" }, "F3", MenuCmd::ToggleViewer),
            item("Show as a chart", "F4", MenuCmd::Chart(ChartCmd::Toggle)),
        ]);
        // Times with an offset in local time, for the grid and the chart alike.
        if let Some(r) = self.tabs.active().current_result().filter(|r| r.has_times()) {
            let local = r.local_time();
            entries.push(Entry::Item(MenuItem::new("Times in local time", "").checked(local), MenuCmd::Chart(ChartCmd::LocalTime(!local))));
        }
        // A server's result goes to Local, to be joined with others there.
        let t = self.tabs.active();
        if t.connection().id != kvero_engine::LOCAL_CONNECTION_ID && !t.is_mcp() {
            entries.push(item("Pin into Local…", "Ctrl+Shift+P", MenuCmd::PinResult));
        }
        entries.push(item("Export…", "Ctrl+E", MenuCmd::Export));
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
        self.menu_tips = tips;
    }

    /// The menu of line `line` of the grid's open row `row`, at `at`: copy its value (and its
    /// column's name, or its path inside the column's JSON), write it into the query, close
    /// the row.
    pub(super) fn detail_menu(&mut self, row: u64, line: usize, at: (i32, i32)) {
        let t = self.tabs.active();
        let tab = t.id();
        let (Some(key), Some(r)) = (t.shown_result_key(), t.current_result()) else { return };
        let Some(result_row) = r.row_at(row) else { return };
        let nodes = details::nodes(&r.set, result_row);
        let Some(node) = nodes.get(line) else { return };
        let col = node.line.col;
        let mut tips = Vec::new();
        let mut entries = Vec::new();
        match &node.at {
            At::Column => {
                entries.push(item("Copy the value", "Ctrl+C", MenuCmd::CopyCells(RowFormat::SpreadsheetTsv { header: false })));
                entries.push(item("Copy the column's name", "", MenuCmd::CopyColumnName));
                entries.push(Entry::Separator);
                let cell = r.set.cell(result_row, col).unwrap_or(Cell::Null);
                entries.extend(self.refine_entries(col, Value::Cell(cell), false, &mut tips));
                // On the line of the operation's id (Azure Monitor Logs): its items, in a new tab.
                if let Some((_, query)) = operation_query(t, result_row, self.wall()).filter(|(id_col, _)| *id_col == col) {
                    entries.push(item("Show this operation", "", MenuCmd::ShowOperation(query)));
                }
                // On the line of a query's number: what can be asked about it.
                if r.set.columns()[col].name.eq_ignore_ascii_case("query_id") {
                    entries.extend(self.store_entries(result_row, &mut tips));
                }
            }
            At::Inner(path) => {
                let root = details::json_of(&r.set, result_row, col);
                if let Some((root, v)) = root.as_ref().and_then(|root| Some((root, details::value_at(root, path)?))) {
                    // The path as the tab's server reads it, for pasting into its query.
                    let p = path_text(t.engine(), &r.set.columns()[col], path);
                    entries.push(item("Copy the value", "", MenuCmd::CopyText { text: details::copy_text(&v), what: format!("Copied the value of {p}") }));
                    entries.push(item("Copy the path", "", MenuCmd::CopyText { text: p.clone(), what: format!("Copied {p}") }));
                    entries.push(Entry::Separator);
                    entries.extend(self.refine_entries(col, Value::Inner(path, root), true, &mut tips));
                }
            }
            At::More => {}
        }
        if !entries.is_empty() {
            entries.push(Entry::Separator);
        }
        entries.push(item(if self.viewer_open { "Hide the cell viewer" } else { "Show the cell viewer" }, "F3", MenuCmd::ToggleViewer));
        entries.push(item("Close the row", "Space", MenuCmd::CloseRow(row)));
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
        self.menu_tips = tips;
    }

    /// The items that write `value` of column `col` of the result that shows into its query
    /// (PLAN.md section 5, "Results grid"): `Add | where c == …` and `Add | where c != …` (SQL's
    /// `=`, `<>`, `IS NULL` in its WHERE), and for a value `inner` a dynamic, `Add | extend …`.
    /// One that cannot be written is greyed, its tooltip in `tips` saying why.
    fn refine_entries(&self, col: usize, value: Value<'_>, inner: bool, tips: &mut Vec<(String, String)>) -> Vec<Entry<MenuCmd>> {
        let t = self.tabs.active();
        let Some(r) = t.current_result() else { return Vec::new() };
        let engine = t.engine();
        let server = t.info().and_then(|i| i.server_version.clone());
        let not_here = if t.is_mcp() {
            Some("an MCP tab's query is the agent's".to_string())
        } else if r.source.is_none() {
            Some("its statement is not in the editor".to_string())
        } else {
            None
        };
        let mut hows = vec![How::Only, How::Without];
        if inner && engine.sql_dialect().is_none() {
            hows.push(How::Extend);
        }
        let mut out = Vec::new();
        for how in hows {
            let refined = match &not_here {
                Some(why) => Err(why.clone()),
                None => refine(engine, server.as_deref(), &r.sql, r.set.columns(), col, value, how).map_err(|e| e.to_string()),
            };
            match refined {
                Ok(x) => {
                    let (label, all) = written_label(&x.written, how);
                    if let Some(all) = all {
                        tips.push((label.clone(), all));
                    }
                    out.push(item(&label, "", MenuCmd::Refine { from: r.sql.clone(), to: x.sql, written: x.written }));
                }
                Err(why) => {
                    let label = if how == How::Extend { "Add it as a column of its own" } else { "Filter the query by this value" };
                    if !tips.iter().any(|(l, _)| l == label) {
                        out.push(Entry::Item(MenuItem::new(label, "").disabled(), MenuCmd::ToggleRows));
                        tips.push((label.to_string(), format!("Not here: {why}")));
                    }
                }
            }
        }
        out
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

    /// The messages' menu at `at`, for the message under the pointer at (x, y). After a KQL
    /// error that named something in App Insights' other naming, it starts with rewriting the
    /// block in the target's names ([`AppState::rewrite_item`]), as the tab's menu does.
    pub(super) fn messages_menu(&mut self, at: (i32, i32), x: f64, y: f64) {
        let t = self.tabs.active();
        let (tab, m) = (t.id(), t.messages());
        let message = m.message_at(x, y);
        let on = |item: MenuItem, yes: bool, cmd| Entry::Item(if yes { item } else { item.disabled() }, cmd);
        let entries = Self::rewrite_item(t).into_iter().flatten().chain([
            on(MenuItem::new("Copy", "Ctrl+C"), m.selected_text().is_some(), MenuCmd::CopySelectedText),
            on(MenuItem::new("Copy this message", ""), message.is_some(), MenuCmd::CopyMessage(message)),
            on(MenuItem::new("Copy all messages", ""), !m.lines.is_empty(), MenuCmd::CopyMessages),
            Entry::Separator,
            on(MenuItem::new("Select all", "Ctrl+A"), !m.lines.is_empty(), MenuCmd::SelectAllMessages),
        ]);
        self.menu = Some(Menu::new(on_tab(tab, entries.collect()), at));
    }

    /// "Rewrite the block in this workspace's names" (or this App Insights resource's) and a
    /// separator after it, while tab `t`'s last KQL error named a table or a column in the
    /// other naming and its text is still the one that ran ([`QueryTab::rewrite_offered`]).
    pub(super) fn rewrite_item(t: &QueryTab) -> Option<[Entry<MenuCmd>; 2]> {
        Some([item(&Self::rewrite_label(t)?, "", MenuCmd::RewriteNames), Entry::Separator])
    }

    /// What that item is called, while it is offered.
    pub(super) fn rewrite_label(t: &QueryTab) -> Option<String> {
        Some(format!("Rewrite the block in this {}'s names", crate::tab::target_words(t.rewrite_offered()?)))
    }

    /// Does `cmd`, whose scope still shows ([`AppState::menu_input`] checked it, or the palette
    /// of actions made it for what shows).
    pub(super) fn menu_chosen(&mut self, host: &mut dyn Host, cmd: MenuCmd, now: Instant) {
        let tab = self.tabs.active().id();
        match cmd {
            MenuCmd::OpenConnection { id, new_tab } => self.open_connection(host, &id, new_tab),
            MenuCmd::EditConnection(id) => self.edit_connection(host, &id, false),
            MenuCmd::DuplicateConnection(id) => self.duplicate_connection(host, &id, now),
            MenuCmd::RunScript { connection, script } => self.run_script_now(&connection, &script, now),
            MenuCmd::ShowScriptOutput(script) => self.show_script_output(host, &script),
            MenuCmd::DeleteConnection(id) => self.confirm_delete(host, &id),
            MenuCmd::NewConnection(group) => self.new_connection(host, group, now),
            MenuCmd::LocalTab => {
                self.local_tab(host);
            }
            MenuCmd::RefreshPins(names) => self.refresh_pins(host, names, now),
            MenuCmd::RefreshAzure(node) => self.refresh_azure(node.as_ref()),
            MenuCmd::AzureChoose { node, choice, at } => self.azure_choices(node, choice, at),
            MenuCmd::AzureBack { node, choice, at } => self.azure_back(node, choice, at),
            MenuCmd::StopAzure => self.stop_azure(host, now),
            MenuCmd::AzureSet { scope, field, value, what } => self.set_azure_setting(host, scope, field, value, &what, now),
            MenuCmd::AzureSignIn => self.azure_sign_in(host, now),
            MenuCmd::AzureShow(show) => {
                self.azure.show = show;
                self.rebuild_sidebar();
                // The session keeps it.
                self.touched();
            }
            MenuCmd::AzureSaveAs(id) => self.save_azure_as(host, &id, now),
            MenuCmd::QueryPin(name) => self.query_pin(host, &name),
            MenuCmd::DropPin(name) => self.confirm_drop(host, &name),
            MenuCmd::CancelPin(name) => self.cancel_pin(&name),
            MenuCmd::FromHistory { id, new_tab } => self.side_history_chosen(host, id, new_tab, now),
            MenuCmd::SearchHistory => self.open_history(host, false, now),
            MenuCmd::GroupMcp { group, level } => self.set_group_mcp(host, &group, level, now),
            MenuCmd::SelectFirstRows(node) => self.select_first_rows(host, node, now),
            MenuCmd::InsertName(node) => self.insert_schema_name(host, node),
            MenuCmd::CopyName(node) => self.copy_schema_name(host, node, now),
            MenuCmd::OpenStoreNode(node) => {
                self.store_node_chosen(host, node, now);
            }
            MenuCmd::RefreshSchema => self.refresh_schema(now),
            MenuCmd::CopyCells(format) => self.copy_cells(host, format, now),
            MenuCmd::CopyColumnName => self.copy_column_name(host, now),
            MenuCmd::ToggleViewer => self.toggle_viewer(host),
            MenuCmd::Export => self.open_export(host, now),
            MenuCmd::CopySelectedText => self.copy_from_messages(host, Messages::selected_text, "Copied the selected text", now),
            MenuCmd::CopyMessage(k) => self.copy_from_messages(host, |m| Some(m.lines.get(k?)?.text.clone()), "Copied the message", now),
            MenuCmd::CopyMessages => self.copy_from_messages(host, Messages::copy_all, "Copied the messages", now),
            MenuCmd::SelectAllMessages => self.tabs.active_mut().messages_mut().select_all(),
            MenuCmd::RewriteNames => self.rewrite_names(host, now),
            MenuCmd::ActivateTab(to) => self.activate(host, to),
            MenuCmd::RenameTab(to) => self.start_rename(host, to),
            MenuCmd::DuplicateTab(of) => self.duplicate_tab(host, of, now),
            MenuCmd::PinTab(of, on) => self.pin_tab(of, on),
            MenuCmd::NewTab => self.new_tab(host),
            MenuCmd::FindTab => self.open_tab_finder(host),
            MenuCmd::TabConnection(of) => {
                self.activate(host, of);
                self.open_switcher(host, now);
            }
            MenuCmd::CloseTab(of) => self.request_close(host, of, now),
            MenuCmd::CloseTabs(of, which) => self.close_tabs(host, of, which, now),
            MenuCmd::ReopenTab => self.reopen_closed(host, now),
            MenuCmd::CopyTabPath(of) => self.copy_tab_path(host, of, now),
            MenuCmd::Chart(cmd) => self.chart_command(host, cmd, now),
            MenuCmd::TimeRange(range) => self.pick_range(tab, range),
            MenuCmd::CustomRange => self.open_custom_range(host, tab),
            MenuCmd::UploadTo => self.upload_to(host, now),
            MenuCmd::UploadFrom => self.upload_from(host, now),
            MenuCmd::UploadPin { name, here } => self.upload_pin(host, &name, here, now),
            MenuCmd::UploadAgain(table) => self.upload_again(host, tab, &table, now),
            MenuCmd::DropTemporary(table) => self.drop_temporary(tab, &table, now),
            MenuCmd::ToggleRows => {
                if let Some(r) = self.tabs.active_mut().current_result_mut() {
                    let (grid, src) = r.grid_and_source();
                    grid.toggle_selected(&src, now);
                }
            }
            MenuCmd::CloseRow(row) => {
                if let Some(r) = self.tabs.active_mut().current_result_mut() {
                    let (grid, src) = r.grid_and_source();
                    if grid.is_open(row) {
                        grid.toggle_row(&src, row, now);
                    }
                }
            }
            MenuCmd::CopyText { text, what } => self.copy_and_note(host, &text, &what, now),
            MenuCmd::Refine { from, to, written } => self.refine_query(host, &from, &to, &written, now),
            MenuCmd::ShowOperation(query) => self.show_operation(host, &query, now),
            MenuCmd::AskStore(of, ask) => self.store_item_chosen(host, of, ask, now),
            MenuCmd::CatchWatched(of, query) => self.ask_of_store(host, of, Ask::Catch(query), now),
            MenuCmd::OpenStoreText { of, query, text } => self.open_recorded_text(host, &of, query, &text, now),
            MenuCmd::ShowStorePlan(row) => self.show_store_plan(host, row, now),
            MenuCmd::WhoRan(table) => self.open_who_ran(host, &table, now),
            MenuCmd::StopWatch => self.stop_watch(),
            MenuCmd::WatchRead => self.watch_read(),
            MenuCmd::WatchReason => self.show_watch_reason(host),
            MenuCmd::FindInLogs { query, piece, ago } => self.find_in_logs(host, query, piece, ago, now),
            MenuCmd::StoreRange(span) => self.pick_store_range(host, span, now),
            MenuCmd::Page(cmd) => self.page_command(host, cmd, now),
            MenuCmd::InsertStarter(text) => self.insert_starter(host, text),
            MenuCmd::RunEditor { all } => self.run(host, all, now),
            MenuCmd::EditorKey(key) => self.press_key(host, Focus::Editor, key, now),
            MenuCmd::TabMenu => self.tab_menu_from_keys(),
            MenuCmd::PinResult => self.open_pin(host, now),
            MenuCmd::EndTransaction { commit } => self.end_transaction(host, commit, now),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A filter's item says what it writes where that fits; a longer one says what it does,
    /// so that `== 2` and `!= 2` deep in a dynamic still differ, all of it in its tooltip.
    #[test]
    fn a_long_filter_says_what_it_does() {
        assert_eq!(written_label("| where name == 'GET /'", How::Only), ("Add | where name == 'GET /'".to_string(), None));
        assert_eq!(written_label("AND x =\n 1", How::Only).0, "Add AND x =⏎ 1");
        let at = "tolong(parse_json(tostring(parse_json(tostring(customDimensions.cart)).inner)).items)";
        let (only, all) = written_label(&format!("| where {at} == 2"), How::Only);
        let (without, _) = written_label(&format!("| where {at} != 2"), How::Without);
        let (extend, _) = written_label(&format!("| extend items = {at}"), How::Extend);
        assert_eq!(
            [only.as_str(), without.as_str(), extend.as_str()],
            ["Add | where …: only this value", "Add | where …: all but this value", "Add | extend …: this value as a column"]
        );
        assert_eq!(all, Some(format!("| where {at} == 2")));
        assert_eq!(written_label(&format!("WHERE {at} = 2"), How::Only).0, "Add WHERE …: only this value");
    }
}
