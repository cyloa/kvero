//! The application state: everything the window shows and does, without the window. It takes
//! UI input ([`AppState::input`]) and engine events ([`AppState::engine_event`]), sends engine
//! commands through an [`EngineLink`], and draws a frame into a canvas ([`AppState::draw`]).
//! The winit shell in `gui` only translates window events and wakes; tests drive this directly,
//! through their rig, and read it through `testing` (the `testing` feature), so the fields stay
//! private.
//!
//! This module holds the state itself and the dispatchers that take input and events in. What
//! each part of the window does is in a child module of its own (`tabs`, `focus`, `modal`,
//! `menu`, `pointer`, `keys`, `results`, …), which sees the state's fields as this module does.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::config::{Connection, Settings, SshProfile};
use kvero_core::export::RowFormat;
use kvero_core::result::ResultState;
use kvero_core::secrets::Secrets;
use kvero_engine::{Command, Event, History, PinInfo, RefreshId, RunEvent, RunId, TabId, UploadId};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::menu::Menu;
use kvero_ui::widgets::splitter::Splitter;
use kvero_ui::widgets::statusbar::StatusBar;
use kvero_ui::widgets::tabs::Tabs;
use kvero_ui::widgets::{Host, Input};

use crate::connections::Connections;
use crate::control::ControlEvent;
use crate::export::Job;
use crate::find::FindBar;
use crate::keymap::{Action, Focus};
use crate::layout::{self, Layout};
use crate::mcp_hub::CallRef;
use crate::pins::Pinning;
use crate::prompts::PromptDialog;
use crate::schema::ConnSchema;
use crate::sidebar::{Row, Sidebar};
use crate::tab::{Activity, TabKind};
use crate::viewer::CellViewer;

/// A `Ui` for drawing and input, from the state's text, theme, scale and glide.
macro_rules! ui {
    ($s:ident, $now:expr) => {
        Ui { text: &mut $s.text, theme: &$s.theme, scale: $s.scale, now: $now, glide: $s.glide }
    };
}

mod chart;
mod chart_setup;
mod config;
mod draw;
mod export;
mod files;
mod focus;
mod keys;
pub mod mcp;
mod menu;
mod modal;
mod pins;
mod pointer;
mod range;
mod results;
mod schema;
mod scripts;
pub use scripts::OUTPUT_LINES as SCRIPT_OUTPUT_LINES;
mod sidebar;
mod tabs;
#[cfg(feature = "testing")]
mod testing;
mod transactions;
mod upload;

pub use modal::{Choice, Confirm, Modal};
pub use tabs::TabSet;
#[cfg(feature = "testing")]
pub use testing::MenuLine;
pub use transactions::AfterTx;

use focus::FocusTarget;
use menu::Scoped;
use pins::RefreshThen;
use pointer::Capture;
use pointer::StatusCmd;
use schema::CompletionWait;
use transactions::CommitWait;

/// Where commands for the engine go: the engine itself, or a recorder in tests.
pub trait EngineLink {
    fn send(&self, cmd: Command);
}

impl EngineLink for kvero_engine::Engine {
    fn send(&self, cmd: Command) {
        kvero_engine::Engine::send(self, cmd);
    }
}

/// What the state starts from.
pub struct Options {
    /// `connections.toml`.
    pub connections: std::path::PathBuf,
    /// The recent-connections list, if it is kept.
    pub recent: Option<std::path::PathBuf>,
    /// `~/.ssh/config`, for its host aliases.
    pub ssh_config: Option<std::path::PathBuf>,
    pub settings: Settings,
    /// Shared with the engine.
    pub secrets: Arc<Secrets>,
    pub theme: Theme,
    /// `history.db`, which the engine records into and Ctrl+R searches.
    pub history: Option<PathBuf>,
    /// The session file: the tabs are restored from it and saved to it.
    pub session: Option<PathBuf>,
    /// Where relative paths in the file prompt start until a file is opened or saved: the
    /// folder the app was started in.
    pub base_dir: PathBuf,
}

/// A short note in the status bar: what a key did or why it did nothing.
#[derive(Clone, Debug)]
struct Notice {
    text: String,
    error: bool,
    until: Instant,
    /// What a later event follows the note up on, while it still shows; None for a note that
    /// nothing follows up.
    about: Option<About>,
}

/// What a notice says is under way, for the event that ends it to say so in its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum About {
    /// The rest of the tab's paused result (of this run) is loading: once none of the tab's
    /// results loads any more, "All N rows are loaded" replaces the note.
    LoadingRest(TabId, RunId),
}

const NOTICE: Duration = Duration::from_secs(5);

/// How often a sort or filter running on its thread is looked at.
const VIEW_POLL: Duration = Duration::from_millis(30);

/// The smallest and largest font size steps, in points from the configured size.
const FONT_STEPS: (f32, f32) = (-5.0, 14.0);

pub struct AppState {
    /// The UI's text; the window has it give its glyphs back when it was not drawn for a while.
    pub(crate) text: Text,
    theme: Theme,
    scale: f32,
    w: i32,
    h: i32,
    settings: Settings,
    font_step: f32,
    link: Box<dyn EngineLink>,
    conns: Connections,
    secrets: Arc<Secrets>,
    tabs: TabSet,
    strip: Tabs,
    sidebar: Sidebar,
    side_split: Splitter,
    edit_split: Splitter,
    /// The divider between the chart and the grid under it in the split view.
    chart_split: Splitter,
    /// The results pane takes the editor's room (the strip's Maximize); a click in the editor,
    /// or its keys, give it back.
    maximized: bool,
    /// What a control of the result strip does, once the pointer rests on it.
    tip: kvero_ui::widgets::tooltip::Tooltip,
    /// The part the user asked to have the keyboard; [`AppState::focus_in_use`] is the one that
    /// has it.
    focus: Focus,
    modals: Vec<Modal>,
    /// The context menu that shows, and what its items do to what.
    menu: Option<Menu<Scoped>>,
    /// Why greyed items of the menu that shows cannot be chosen, by their labels (the kinds a
    /// result cannot draw), said once the pointer rests on one.
    menu_tips: Vec<(String, String)>,
    /// The chart setup, while open.
    setup: Option<chart_setup::SetupState>,
    pins: Vec<PinInfo>,
    /// Uploads cancelled while they ran, with their tab and table: one that had finished before
    /// the cancel came still made its table, which is dropped when its end arrives.
    cancelled_uploads: Vec<(UploadId, TabId, String)>,
    /// Pins and refreshes under way, as the engine last reported them.
    pinning: Vec<Pinning>,
    /// The number the next run or refresh sent to the engine gets; they rise.
    next_id: u64,
    notice: Option<Notice>,
    status: StatusBar<StatusCmd>,
    layout: Layout,
    capture: Option<Capture>,
    pointer: (f64, f64),
    next_test: u64,
    /// The last run of each script before connecting, and those asked to run now.
    scripts: scripts::ScriptRuns,
    /// Steps glide (the default; off in tests), as every `Ui` the state makes says.
    glide: bool,
    /// Who the widgets were last told has the keyboard ([`AppState::reconcile_focus`]); none
    /// before a host is at hand.
    focused: Option<FocusTarget>,
    /// Pin ages are measured from this instead of the clock (snapshots).
    fixed_time: Option<SystemTime>,
    /// The schema of each connection used so far, by connection id.
    schemas: HashMap<String, ConnSchema>,
    completion_wait: Option<CompletionWait>,
    history_path: Option<PathBuf>,
    /// The history file as the sidebar reads it, opened when it is first shown.
    history: Option<History>,
    /// The last statements of the connection named with them, for the sidebar.
    side_history: (Option<String>, Vec<crate::sidebar::HistoryLine>),
    /// A run ended since the sidebar's history was read: it is read again before the next frame.
    side_history_stale: bool,
    session_path: Option<PathBuf>,
    /// When the session is to be saved (a few seconds after an edit).
    session_due: Option<Instant>,
    /// When the running query's clock in the status bar shows its next second.
    clock_due: Option<Instant>,
    /// Where relative paths in the file prompt start, and where it starts: the folder of the
    /// last file opened or saved.
    base_dir: PathBuf,
    /// The cell viewer (F3) and whether it shows.
    viewer: CellViewer,
    viewer_open: bool,
    /// The find bar over the editor (Ctrl+F), while open.
    find: Option<FindBar>,
    /// The export under way.
    export: Option<Job>,
    /// A chart's picture being made into a PNG for the clipboard (Ctrl+Alt+C).
    picture: chart::PictureJob,
    /// What the next export dialog starts from: the choices of the last export, kept in the
    /// session.
    export_choices: crate::export::ExportChoices,
    /// The refreshes sent and not ended, by their number. The engine runs a refresh's Local
    /// query only when every pin refreshed, so the query's text goes to the tab when its
    /// RefreshDone says so.
    refreshes: HashMap<RefreshId, RefreshThen>,
    /// COMMITs sent before a tab closes, switches or the app quits.
    commits: Vec<CommitWait>,
    /// Every open transaction was committed or given up: the window may close.
    quit_ready: bool,
    /// The profiles as the tabs and schemas last followed them, to see where a change moves a
    /// connection to.
    seen: (Vec<Connection>, Vec<SshProfile>),
    /// The MCP bridges, their requests, the MCP tabs and their runs.
    mcp: crate::mcp_hub::Hub,
    /// The window is in front (a waiting request is then not notified on the desktop).
    window_focused: bool,
    /// The tab whose time range an entry of the history just changed, and until when the box
    /// in its bar is lit for it.
    range_lit: Option<(kvero_engine::TabId, Instant)>,
    /// The pointer is over the box in the bar of the time range.
    range_hover: bool,
}

impl AppState {
    /// The state with `text` set up for the UI fonts, sending to `link`. The first tab opens on
    /// the most recently used connection (or the first, or Local), without connecting.
    pub fn new(opts: Options, text: Text, link: Box<dyn EngineLink>) -> AppState {
        let conns = Connections::load(opts.connections, opts.recent, opts.ssh_config);
        let mut s = AppState {
            text,
            theme: opts.theme,
            scale: 1.0,
            w: 0,
            h: 0,
            settings: opts.settings,
            font_step: 0.0,
            link,
            conns,
            secrets: opts.secrets,
            tabs: TabSet::new(),
            strip: Tabs::new(),
            sidebar: Sidebar::new(),
            side_split: layout::side_splitter(),
            edit_split: layout::editor_splitter(),
            chart_split: layout::chart_splitter(),
            maximized: false,
            tip: kvero_ui::widgets::tooltip::Tooltip::new(),
            focus: Focus::Editor,
            modals: Vec::new(),
            menu: None,
            menu_tips: Vec::new(),
            setup: None,
            pins: Vec::new(),
            cancelled_uploads: Vec::new(),
            pinning: Vec::new(),
            next_id: 1,
            notice: None,
            status: StatusBar::default(),
            layout: Layout::default(),
            capture: None,
            pointer: (-1.0, -1.0),
            next_test: 1,
            scripts: scripts::ScriptRuns::default(),
            glide: true,
            focused: None,
            fixed_time: None,
            schemas: HashMap::new(),
            completion_wait: None,
            history_path: opts.history,
            history: None,
            side_history: (None, Vec::new()),
            side_history_stale: false,
            session_path: opts.session,
            session_due: None,
            clock_due: None,
            base_dir: opts.base_dir,
            viewer: CellViewer::new(),
            viewer_open: false,
            find: None,
            export: None,
            picture: chart::PictureJob::default(),
            export_choices: Default::default(),
            refreshes: HashMap::new(),
            commits: Vec::new(),
            quit_ready: false,
            seen: (Vec::new(), Vec::new()),
            mcp: crate::mcp_hub::Hub::default(),
            window_focused: true,
            range_lit: None,
            range_hover: false,
        };
        s.seen = (s.conns.list().to_vec(), s.conns.file.ssh_profiles().to_vec());
        s.send_config();
        if let Some(e) = s.conns.load_error.clone() {
            s.note(format!("connections.toml: {e}"), true, Instant::now());
        }
        if !s.restore_session() {
            let first =
                s.conns.recent.iter().find_map(|id| s.conns.get(id)).or_else(|| s.conns.list().first().cloned()).unwrap_or_else(kvero_engine::local_connection);
            s.open_tab(TabKind::User { proposed: false }, first);
        }
        s.rebuild_sidebar();
        s.apply_font();
        s.settle();
        s
    }

    fn send(&self, cmd: Command) {
        self.link.send(cmd);
    }

    /// A number for a run or refresh about to be sent: the engine's events about it carry it.
    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The window gained or lost the focus. Coming back, the open cards wait a moment again,
    /// and a changed `connections.toml` is read again: it was probably just edited by hand.
    pub fn window_focus(&mut self, host: &mut dyn Host, focused: bool, now: Instant) -> bool {
        self.reconcile_focus(host);
        self.window_focused = focused;
        if focused {
            self.arm_cards(now);
        }
        let redraw = focused && self.check_config(host, now);
        self.settle();
        self.reconcile_focus(host);
        redraw
    }

    fn wall(&self) -> SystemTime {
        self.fixed_time.unwrap_or_else(SystemTime::now)
    }

    fn note(&mut self, text: impl Into<String>, error: bool, now: Instant) {
        self.notice = Some(Notice { text: text.into(), error, until: now + NOTICE, about: None });
    }

    /// Notes `text`, which says that what `about` names is under way: the event that ends it
    /// follows it up while it still shows.
    fn note_about(&mut self, text: impl Into<String>, about: About, now: Instant) {
        self.notice = Some(Notice { text: text.into(), error: false, until: now + NOTICE, about: Some(about) });
    }

    /// Whether the status bar still shows the note about `about`.
    fn noted(&self, about: About) -> bool {
        self.notice.as_ref().is_some_and(|n| n.about == Some(about))
    }

    /// Drops the status bar's note if it is about loading the rest of `tab`'s result.
    fn clear_loading_note(&mut self, tab: TabId) {
        if self.notice.as_ref().is_some_and(|n| matches!(n.about, Some(About::LoadingRest(t, _)) if t == tab)) {
            self.notice = None;
        }
    }

    /// The status bar's notice, for tests.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|n| n.text.as_str())
    }

    pub fn wake_deadline(&self) -> Option<Instant> {
        // A sort or filter on its thread, a filter waiting for typing to pause, a value the
        // cell viewer's thread makes ready, the history search looking past the lines, and a
        // chart's picture being made for the clipboard.
        let views = (self.tabs.iter().any(|t| t.output.results.iter().any(|r| r.view_work().is_some()))
            || self.viewer.waiting()
            || self.modals.iter().any(|m| matches!(m, Modal::History(h) if h.searching()))
            || self.picture_pending())
        .then(|| Instant::now() + VIEW_POLL);
        let card = self.card_deadline(Instant::now());
        let lit = self.range_lit.map(|(_, until)| until);
        let tip = self.tip.deadline();
        [self.notice.as_ref().map(|n| n.until), self.session_due, views, card, self.clock_due, lit, tip].into_iter().flatten().min()
    }

    /// A deadline came: an old notice goes, a session due is saved, sorts and filters on their
    /// threads are taken in, as are the value the cell viewer's thread made ready and what the
    /// history search found past the lines, a chart's picture made ready goes on the clipboard
    /// (through `host`), the running query's clock moves on, a card that was waiting is drawn
    /// armed, the time range's box is no longer lit. (An export is the engine's: its progress
    /// comes as events.)
    pub fn wake(&mut self, host: &mut dyn Host, now: Instant) -> bool {
        if self.session_due.is_some_and(|d| d <= now) {
            self.save_session();
        }
        let mut redraw = self.clock_due.is_some_and(|d| d <= now) || self.cards_armed_since_drawn(now);
        self.clock_due = self.next_clock_tick(now);
        for t in &mut self.tabs {
            for r in &mut t.output.results {
                redraw |= r.poll_view(now);
            }
        }
        redraw |= self.viewer.poll();
        redraw |= self.poll_picture(host, now);
        for m in &mut self.modals {
            if let Modal::History(h) = m {
                redraw |= h.poll();
            }
        }
        if self.notice.as_ref().is_some_and(|n| n.until <= now) {
            self.notice = None;
            redraw = true;
        }
        if self.range_lit.is_some_and(|(_, until)| until <= now) {
            self.range_lit = None;
            redraw = true;
        }
        // The pointer rested on a control of the result strip: what it does shows.
        if self.tip.deadline().is_some_and(|d| d <= now) {
            let (x, y) = self.pointer;
            let text = self.tip_at(x, y);
            redraw |= self.tip.show_if_due(now, || text);
        }
        self.settle();
        redraw
    }

    /// When the clock of the active tab's running query next shows another second: the window
    /// is only drawn on events, and the clock is none. No clock while the query is paused.
    fn next_clock_tick(&self, now: Instant) -> Option<Instant> {
        let Activity::Running { since } = self.tabs.active().activity() else { return None };
        Some(since + Duration::from_secs(now.saturating_duration_since(since).as_secs() + 1))
    }

    /// UI input. Whether a new frame is wanted.
    pub fn input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        self.reconcile_focus(host);
        if let Some(p) = input.position() {
            self.pointer = p;
        }
        // A tooltip goes with a key, a click or a scroll, and waits again as the pointer moves.
        let mut redraw = match input {
            Input::PointerMove { .. } => false,
            _ => self.tip.hide(),
        };
        redraw |= if self.menu.is_some() {
            self.menu_input(host, input, now)
        } else if self.setup.is_some() && self.modals.is_empty() {
            self.setup_input(input, now)
        } else if !self.modals.is_empty() {
            let redraw = self.modal_input(host, input, now);
            self.card_touched(input);
            redraw
        } else {
            match input {
                Input::Key(k) => self.key(host, k, now),
                Input::Ime(_) => self.focused_input(host, input, now),
                _ => self.pointer_input(host, input, now),
            }
        };
        // A text field anywhere (the editor, a filter, a dialog's field) that could not copy
        // has nowhere to say so: its host kept the error for the status bar.
        if let Some(e) = host.take_copy_failure() {
            self.note(format!("Could not copy: {e}"), true, now);
            redraw = true;
        }
        self.settle();
        self.reconcile_focus(host);
        redraw
    }

    /// An event from the engine: the tabs see it first, then the MCP hub, which answers the
    /// clients from it. Whether a new frame is wanted.
    pub fn engine_event(&mut self, host: &mut dyn Host, ev: Event, now: Instant) -> bool {
        self.reconcile_focus(host);
        // The engine records a run in the history before it says the run is done.
        if matches!(ev.run(), Some((_, _, RunEvent::Done { .. }))) {
            self.side_history_stale = true;
        }
        let redraw = match &ev {
            Event::Tab { tab, session, event } => self.tab_event(host, *tab, *session, event, now),
            Event::RunRefused { tab, run, why } => self.run_refused(host, *tab, *run, *why, now),
            Event::TestStep { test, passed } => {
                self.test_step(*test, *passed);
                true
            }
            Event::TestDone { test, result } => {
                self.test_done(host, *test, result);
                true
            }
            Event::Prompt { prompt, kind } => {
                let d = PromptDialog::new(*prompt, kind.clone(), &self.secrets.status());
                self.push_modal(host, Modal::Prompt(Box::new(d)));
                true
            }
            Event::Pins(v) => {
                self.pins_changed(v);
                true
            }
            Event::PinProgress { name, connection_name, stage } => {
                self.pin_progress(name, connection_name, *stage);
                true
            }
            Event::PinDone { name, end } => {
                self.pin_done(name, end, now);
                true
            }
            Event::PinRefused { name, error } => self.pin_refused(name, error, now),
            Event::RefreshDone { refresh, end } => {
                self.refresh_done(*refresh, end, now);
                true
            }
            Event::Upload { upload, event } => self.upload_event(host, *upload, event, now),
            Event::ExportProgress { export, rows } => self.export_progress(*export, *rows),
            Event::ExportDone { export, end } => self.export_done(*export, end, now),
            Event::Error(error) => {
                self.note(error.to_string(), true, now);
                true
            }
            Event::Schema { connection, request, result } => {
                if self.schema_arrived(connection, request, result, now) {
                    self.mcp_tables_arrived(connection, request, result, now);
                }
                true
            }
            Event::Script(e) => self.script_event(e, now),
            Event::Checked { .. } | Event::Described { .. } => false,
            Event::Estimated { .. } => true,
            Event::Stopped => false,
        };
        self.mcp_event(&ev, now);
        // An MCP tab that is free again (its run ended, or only its paused result is left)
        // takes its next approved request, now that both the tab and the hub know.
        if let Some((tab, _, RunEvent::Done { .. } | RunEvent::ResultState { state: ResultState::Paused, .. })) = ev.run()
            && self.mcp.has_waiting(tab)
        {
            self.mcp_next(tab);
        }
        self.settle();
        self.reconcile_focus(host);
        redraw
    }

    /// Something came on the control socket. Whether a new frame is wanted.
    pub fn control_event(&mut self, host: &mut dyn Host, ev: ControlEvent, now: Instant) -> bool {
        self.reconcile_focus(host);
        let redraw = match ev {
            ControlEvent::Connected(b) => {
                self.mcp.bridge_connected(b);
                false
            }
            ControlEvent::Disconnected(b) => {
                self.mcp_bridge_gone(host, b, now);
                true
            }
            ControlEvent::Request { bridge, call, request } => {
                self.mcp_request(host, CallRef { bridge, call }, request, now);
                true
            }
        };
        self.settle();
        self.reconcile_focus(host);
        redraw
    }

    fn act(&mut self, host: &mut dyn Host, a: Action, now: Instant) {
        match a {
            Action::Switcher => self.open_switcher(host, now),
            Action::RunCurrent => self.run(host, false, now),
            Action::RunAll => self.run(host, true, now),
            Action::Escape => self.escape(host, now),
            Action::NewTab => self.new_tab(host),
            Action::CloseTab => self.request_close(host, self.tabs.active().id()),
            Action::NextTab => self.activate_at(host, (self.tabs.active_index() + 1) % self.tabs.len()),
            Action::PrevTab => self.activate_at(host, (self.tabs.active_index() + self.tabs.len() - 1) % self.tabs.len()),
            Action::Tab(i) => self.activate_at(host, i),
            Action::LastTab => self.activate_at(host, self.tabs.len() - 1),
            Action::Completion => self.complete(true, now),
            Action::History { all } => self.open_history(host, all, now),
            Action::OpenFile => self.open_file_prompt(host),
            Action::SaveFile { as_new } => self.save_file(host, as_new, now),
            Action::CellViewer => self.toggle_viewer(host),
            Action::Chart => self.toggle_chart(host, now),
            Action::ChartMenu => self.kind_menu(None, now),
            Action::Find => self.open_find(host),
            Action::RefreshSchema => self.refresh_schema(now),
            Action::Export => self.open_export(host, now),
            Action::Focus { back } => {
                // From the part that has the keyboard, past results that have nothing to focus.
                let mut f = self.focus_in_use().next(back);
                if f == Focus::Results && !self.tabs.active().results_focusable() {
                    f = f.next(back);
                }
                self.set_focus(host, f);
            }
            Action::Pin => self.open_pin(host, now),
            Action::Upload => self.open_upload(host, now),
            Action::NewConnection => self.new_connection(host, now),
            Action::DuplicateConnection => {
                if let Some(Row::Conn(id, _)) = self.sidebar.selected().cloned() {
                    self.duplicate_connection(host, &id, now);
                }
            }
            Action::FontBigger | Action::FontSmaller | Action::FontReset => {
                self.font_step = match a {
                    Action::FontBigger => (self.font_step + 1.0).min(FONT_STEPS.1),
                    Action::FontSmaller => (self.font_step - 1.0).max(FONT_STEPS.0),
                    _ => 0.0,
                };
                self.apply_font();
                let size = self.settings.ui_size + self.font_step;
                self.note(format!("Font size {size} pt"), false, now);
            }
            Action::Copy { headers } => self.copy_cells(host, RowFormat::SpreadsheetTsv { header: headers }, now),
            Action::McpRequests => self.open_mcp_card(host, now),
            Action::TimeRange => self.range_list(range::ListFrom::Bar, now),
        }
    }

    /// Makes what the next frame shows ready, after the state changed (an input, an event, a
    /// wake): the active connection's schema and the sidebar's history are there, completion
    /// that waited for the schema in the tab that shows is offered, the chart of
    /// the result that shows is grouped, the cell viewer shows the cell under the grid's cursor
    /// (or the chart's crosshair), the editor marks the statement the result that shows came
    /// from, and a paused result near its end asks for more.
    fn settle(&mut self) {
        self.ensure_active_schema();
        self.sync_temporary();
        self.completion_came_back();
        self.ensure_side_history();
        self.sync_chart();
        // The editor taking the keys (a click, a key, a new tab) brings it back: a maximized
        // results pane gives it its room.
        if self.maximized && matches!(self.focus, Focus::Editor | Focus::Find) {
            self.maximized = false;
        }
        if self.viewer_open {
            self.follow_cell();
        }
        self.tabs.active_mut().sync_source_mark();
        self.maintain();
    }

    /// Loads more of a paused result once the grid comes near its end.
    fn maintain(&mut self) {
        let t = self.tabs.active_mut();
        if t.take_fetch() {
            let tab = t.id();
            self.link.send(Command::FetchMore { tab });
        }
    }
}
