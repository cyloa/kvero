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

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::config::Settings;
use kvero_core::export::RowFormat;
use kvero_core::result::ResultState;
use kvero_core::secrets::Secrets;
use kvero_engine::{Command, Event, RunEvent, RunId, TabEvent, TabId};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::menu::Menu;
use kvero_ui::widgets::statusbar::StatusBar;
use kvero_ui::widgets::tabs::Tabs;
use kvero_ui::widgets::{Host, Input};

use crate::connections::Connections;
use crate::control::ControlEvent;
use crate::export::Job;
use crate::find::FindBar;
use crate::keymap::{Action, Focus};
use crate::mcp_hub::CallRef;
use crate::prompts::PromptDialog;
use crate::schema::Schemas;
use crate::session::SessionFile;
use crate::sidebar::{Row, Sidebar};
use crate::tab::{Activity, TabKind};
use crate::viewer::CellViewer;

/// A `Ui` for drawing and input, from the state's text, theme, scale and glide.
macro_rules! ui {
    ($s:ident, $now:expr) => {
        Ui { text: &mut $s.text, theme: &$s.theme, scale: $s.scale, now: $now, glide: $s.glide }
    };
}

mod azure;
mod azure_menu;
mod chart;
mod chart_setup;
mod commands;
mod compare;
mod config;
mod draw;
mod export;
mod files;
mod focus;
mod key_sheet;
mod keys;
pub mod mcp;
mod menu;
mod modal;
mod operation;
mod panes;
mod picker;
mod pins;
mod pointer;
mod problems;
mod query_store;
mod query_watch;
mod range;
mod results;
mod schema;
mod scripts;
pub use scripts::OUTPUT_LINES as SCRIPT_OUTPUT_LINES;
mod settings;
mod sidebar;
mod starters;
mod store_page;
mod tab_menu;
mod tabs;
#[cfg(feature = "testing")]
mod testing;
mod transactions;
mod upload;
mod views;

pub use commands::CommandList;
pub use modal::{Choice, Confirm, Modal, Modals};
pub use picker::FilePicker;
pub use query_store::{LogsList, StoreList};
pub use tab_menu::TabFinder;
pub use tabs::TabSet;
#[cfg(feature = "testing")]
pub use testing::MenuLine;
pub use transactions::AfterTx;

use config::SeenProfiles;
use focus::FocusTarget;
use menu::Scoped;
use panes::Panes;
use pins::Pins;
use pointer::StatusCmd;
use sidebar::{HistoryFile, SideHistory};
use transactions::Commits;
use upload::CancelledUpload;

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
    /// `settings.toml`, which `settings` were read from and the settings form writes.
    pub settings_file: PathBuf,
    /// Shared with the engine.
    pub secrets: Arc<Secrets>,
    pub theme: Theme,
    /// What was wrong in the files the settings and the theme were read from.
    pub problems: Vec<crate::problems::FileProblems>,
    /// `history.db`, which the engine records into and Ctrl+R searches.
    pub history: Option<PathBuf>,
    /// The session file: the tabs are restored from it and saved to it.
    pub session: Option<PathBuf>,
    /// The folder the Azure view keeps its listing of each cloud in; None keeps none.
    pub azure: Option<PathBuf>,
    /// The record of what the user agreed an MCP client may do; None keeps it for this session.
    pub agreed: Option<PathBuf>,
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
    settings: Settings,
    /// `settings.toml`.
    settings_file: PathBuf,
    /// The SSH keepalive and whether the process may dump core, as Kvero started with them: it
    /// goes by those until it starts again.
    started_with: (u64, bool),
    font_step: f32,
    link: Box<dyn EngineLink>,
    conns: Connections,
    secrets: Arc<Secrets>,
    tabs: TabSet,
    strip: Tabs,
    sidebar: Sidebar,
    /// Where the panes are, and the pointer over them.
    panes: Panes,
    /// What a control of the result strip does, once the pointer rests on it.
    tip: kvero_ui::widgets::tooltip::Tooltip,
    /// The part the user asked to have the keyboard; [`AppState::focus_in_use`] is the one that
    /// has it.
    focus: Focus,
    /// The panels over the window, the one on top last.
    modals: Modals,
    /// The context menu that shows, and what its items do to what.
    menu: Option<Menu<Scoped>>,
    /// Why greyed items of the menu that shows cannot be chosen, by their labels (the kinds a
    /// result cannot draw), said once the pointer rests on one.
    menu_tips: Vec<(String, String)>,
    /// The chart setup, while open.
    setup: Option<chart_setup::SetupState>,
    /// The pins in Local, those under way, and what follows their refreshes.
    pins: Pins,
    /// Uploads cancelled while they ran.
    cancelled_uploads: Vec<CancelledUpload>,
    /// The number the next run or refresh sent to the engine gets; they rise.
    next_id: u64,
    notice: Option<Notice>,
    status: StatusBar<StatusCmd>,
    next_test: u64,
    /// The "Find…" of the connection form whose list waits for the engine's answer: closing the
    /// list any way drops it ([`AppState::sync_find`]).
    finding: Option<u64>,
    /// The last run of each script before connecting, and those asked to run now.
    scripts: scripts::ScriptRuns,
    /// Steps glide (the default; off in tests), as every `Ui` the state makes says.
    glide: bool,
    /// Who the widgets were last told has the keyboard ([`AppState::reconcile_focus`]); none
    /// before a host is at hand.
    focused: Option<FocusTarget>,
    /// Pin ages are measured from this instead of the clock (snapshots).
    fixed_time: Option<SystemTime>,
    /// The schema of each connection used so far, and completion waiting for their levels.
    schemas: Schemas,
    /// The keys the results of each KQL connection showed in their `dynamic` columns, for
    /// completion; apart from the schemas, which MCP answers read.
    dynamic_keys: crate::complete::DynamicKeys,
    /// `history.db`, which the engine records into, as the window reads it.
    history: HistoryFile,
    /// The sidebar's last statements.
    side_history: SideHistory,
    /// The session file the tabs are restored from and saved to.
    session_file: SessionFile,
    /// When the running query's clock in the status bar shows its next second.
    clock_due: Option<Instant>,
    /// Where relative paths in the file prompt start, and where it starts: the folder of the
    /// last file opened or saved.
    base_dir: PathBuf,
    /// The files opened or saved last, the latest first, which Open lists; kept in the session.
    recent_files: Vec<PathBuf>,
    /// The system's file dialog, and the form it is open for.
    picker: picker::Picker,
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
    /// COMMITs sent before a tab closes, switches or the app quits.
    commits: Commits,
    /// Every open transaction was committed or given up: the window may close.
    quit_ready: bool,
    /// The profiles as the tabs and schemas last followed them.
    seen: SeenProfiles,
    /// The MCP bridges, their requests, the MCP tabs and their runs.
    mcp: crate::mcp_hub::Hub,
    /// The window is in front (a waiting request is then not notified on the desktop).
    window_focused: bool,
    /// The tab whose time range an entry of the history just changed, and until when the box
    /// in its bar is lit for it.
    range_lit: Option<(kvero_engine::TabId, Instant)>,
    /// The pointer is over the box in the bar of the time range.
    range_hover: bool,
    /// The starter queries an empty editor on Azure Monitor Logs lists, as the last frame drew
    /// them.
    starters: crate::starters::StarterList,
    /// The activity bar at the window's left, as the last frame drew it.
    activity: crate::activity::ActivityBar,
    /// The Azure view's listings under way, and whether the engine is yet to be told of what
    /// they built.
    azure: azure::AzureRuns,
    /// What waits for the answers about a Query Store.
    store: query_store::StoreState,
    /// The watch of who runs a database's queries.
    watch: query_watch::Watch,
    /// What is wrong in the configuration files.
    problems: problems::Problems,
}

impl AppState {
    /// The state with `text` set up for the UI fonts, sending to `link`. The first tab opens on
    /// the most recently used connection (or the first, or Local), without connecting.
    pub fn new(opts: Options, text: Text, link: Box<dyn EngineLink>) -> AppState {
        let mut conns = Connections::load(opts.connections, opts.recent, opts.ssh_config);
        if let Some(record) = opts.agreed {
            conns.remember_agreed(record);
        }
        // The listed connections from the cache, before the first `SetConfig` and the restore:
        // the engine answers an id it does not know with `OpenFailed`. Every one is built until
        // the restored tabs say which they use.
        conns.read_azure(opts.azure);
        conns.build_azure(&|_| true);
        let seen = SeenProfiles::of(&conns);
        let mut s = AppState {
            text,
            theme: opts.theme,
            scale: 1.0,
            started_with: (opts.settings.keepalive_secs, opts.settings.crash_dumps),
            settings: opts.settings,
            settings_file: opts.settings_file,
            font_step: 0.0,
            link,
            conns,
            secrets: opts.secrets,
            tabs: TabSet::new(),
            strip: Tabs::new(),
            sidebar: Sidebar::new(),
            panes: Panes::new(),
            tip: kvero_ui::widgets::tooltip::Tooltip::new(),
            focus: Focus::Editor,
            modals: Modals::default(),
            menu: None,
            menu_tips: Vec::new(),
            setup: None,
            pins: Pins::default(),
            cancelled_uploads: Vec::new(),
            next_id: 1,
            notice: None,
            status: StatusBar::default(),
            next_test: 1,
            finding: None,
            scripts: scripts::ScriptRuns::default(),
            glide: true,
            focused: None,
            fixed_time: None,
            schemas: Schemas::default(),
            dynamic_keys: crate::complete::DynamicKeys::default(),
            history: HistoryFile::new(opts.history),
            side_history: SideHistory::default(),
            session_file: SessionFile::new(opts.session),
            clock_due: None,
            base_dir: opts.base_dir,
            recent_files: Vec::new(),
            picker: Default::default(),
            viewer: CellViewer::new(),
            viewer_open: false,
            find: None,
            export: None,
            picture: chart::PictureJob::default(),
            export_choices: Default::default(),
            commits: Commits::default(),
            quit_ready: false,
            seen,
            mcp: crate::mcp_hub::Hub::default(),
            window_focused: true,
            range_lit: None,
            range_hover: false,
            starters: Default::default(),
            activity: Default::default(),
            azure: Default::default(),
            store: Default::default(),
            watch: Default::default(),
            problems: Default::default(),
        };
        s.panes.bar = s.views().len() > 1;
        s.send_config();
        if !s.restore_session() {
            let first = s
                .conns
                .recent
                .iter()
                .find_map(|id| s.conns.standing_for(id))
                .or_else(|| s.conns.profiles().first().cloned())
                .unwrap_or_else(kvero_engine::local_connection);
            s.open_tab(TabKind::User { proposed: false }, first, tabs::Place::End);
        }
        s.starting_filler();
        // Now that the tabs say which listed connections they use.
        s.rebuild_azure();
        s.seen = SeenProfiles::of(&s.conns);
        s.send_config();
        s.rebuild_sidebar();
        s.apply_font();
        // Once there is a tab whose messages can hold them. The connections come first: without
        // them there is little else to do.
        let found = [vec![s.connection_problems()], opts.problems].concat();
        s.tell_problems(found, Instant::now());
        s.settle();
        s
    }

    /// Sends `cmd` to the engine, after a `SetConfig` the Azure view's listing left due: a
    /// command that names a connection a row offers finds it there (PLAN-AZURE-VIEW
    /// section 5).
    fn send(&self, cmd: Command) {
        if matches!(cmd, Command::SetConfig { .. }) {
            self.azure.config_due.set(false);
        } else if self.azure.config_due.get() {
            self.send_config();
        }
        self.link.send(cmd);
    }

    /// A number for a run or refresh about to be sent: the engine's events about it carry it.
    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// One turn of the state, which every entry point that is given a host takes (an input, an
    /// engine or control event, a wake, the window's focus, a request to quit): `f` does its
    /// work between two reconciles of the focus, and what the next frame shows is made ready
    /// after it ([`AppState::settle`]). The first reconcile tells the widgets what changed
    /// since the last turn without a host at hand (before the first turn they were told
    /// nothing), so `f` finds them told who has the keyboard; the last one tells them what `f`
    /// changed.
    fn turn<R>(&mut self, host: &mut dyn Host, f: impl FnOnce(&mut Self, &mut dyn Host) -> R) -> R {
        self.reconcile_focus(host);
        let r = f(self, host);
        self.settle();
        self.reconcile_focus(host);
        r
    }

    /// The window gained or lost the focus. Coming back, the open cards wait a moment again,
    /// and a changed `connections.toml` is read again: it was probably just edited by hand.
    pub fn window_focus(&mut self, host: &mut dyn Host, focused: bool, now: Instant) -> bool {
        self.turn(host, |s, host| {
            s.window_focused = focused;
            if focused {
                s.modals.arm_cards(now);
            }
            let read = focused && s.check_config(host, now);
            s.ask_about_opening(host, now) || read
        })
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
        let views = (self.tabs.iter().any(|t| t.results().iter().any(|r| r.view_work().is_some()))
            || self.viewer.waiting()
            || self.tabs.iter().filter_map(|t| t.page()).any(|p| p.viewer.waiting() || p.view_work())
            || self.modals.iter().any(|m| matches!(m, Modal::History(h) if h.searching()))
            || self.picture_pending())
        .then(|| Instant::now() + VIEW_POLL);
        let card = self.modals.card_deadline(Instant::now());
        let lit = self.range_lit.map(|(_, until)| until);
        let tip = self.tip.deadline();
        let page = self.page_deadline();
        [self.notice.as_ref().map(|n| n.until), self.session_file.due(), views, card, self.clock_due, lit, tip, page].into_iter().flatten().min()
    }

    /// A deadline came: an old notice goes, a session due is saved, sorts and filters on their
    /// threads are taken in, as are the value the cell viewer's thread made ready and what the
    /// history search found past the lines, a chart's picture made ready goes on the clipboard
    /// (through `host`), the running query's clock moves on, a card that was waiting is drawn
    /// armed, the time range's box is no longer lit. (An export is the engine's: its progress
    /// comes as events.)
    pub fn wake(&mut self, host: &mut dyn Host, now: Instant) -> bool {
        self.turn(host, |s, host| {
            if s.session_file.due().is_some_and(|d| d <= now) {
                s.save_session();
            }
            let mut redraw = s.clock_due.is_some_and(|d| d <= now) || s.modals.cards_armed_since_drawn(now);
            s.clock_due = s.next_clock_tick(now);
            for t in &mut s.tabs {
                for r in t.results_mut() {
                    redraw |= r.poll_view(now);
                }
            }
            redraw |= s.viewer.poll();
            // The page's charts and its plan, made on their threads, and a choice that rested.
            for t in &mut s.tabs {
                if let Some(p) = t.page_mut() {
                    for v in p.views_mut() {
                        redraw |= v.poll_view(now);
                    }
                    redraw |= p.viewer.poll();
                }
            }
            redraw |= s.page_tick(now);
            redraw |= s.poll_picture(host, now);
            for m in &mut s.modals {
                if let Modal::History(h) = m {
                    redraw |= h.poll();
                }
            }
            if s.notice.as_ref().is_some_and(|n| n.until <= now) {
                s.notice = None;
                redraw = true;
            }
            if s.range_lit.is_some_and(|(_, until)| until <= now) {
                s.range_lit = None;
                redraw = true;
            }
            // The pointer rested on a control of the result strip: what it does shows.
            if s.tip.deadline().is_some_and(|d| d <= now) {
                let (x, y) = s.panes.pointer;
                let text = s.tip_at(x, y);
                redraw |= s.tip.show_if_due(now, || text);
            }
            redraw
        })
    }

    /// When the clock of the active tab's running query next shows another second: the window
    /// is only drawn on events, and the clock is none. No clock while the query is paused.
    fn next_clock_tick(&self, now: Instant) -> Option<Instant> {
        let Activity::Running { since } = self.tabs.active().activity() else { return None };
        Some(since + Duration::from_secs(now.saturating_duration_since(since).as_secs() + 1))
    }

    /// UI input. Whether a new frame is wanted.
    pub fn input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        self.turn(host, |s, host| {
            if let Some(p) = input.position() {
                s.panes.pointer = p;
            }
            // A tooltip goes with a key, a click or a scroll, and waits again as the pointer
            // moves.
            let mut redraw = match input {
                Input::PointerMove { .. } => false,
                _ => s.tip.hide(),
            };
            redraw |= if s.menu.is_some() {
                s.menu_input(host, input, now)
            } else if s.setup.is_some() && s.modals.is_empty() {
                s.setup_input(input, now)
            } else if !s.modals.is_empty() {
                s.modal_input(host, input, now)
            } else {
                match input {
                    Input::Key(k) => s.key(host, k, now),
                    Input::Ime(_) => s.focused_input(host, input, now),
                    _ => s.pointer_input(host, input, now),
                }
            };
            // A text field anywhere (the editor, a filter, a dialog's field) that could not copy
            // has nowhere to say so: its host kept the error for the status bar.
            if let Some(e) = host.take_copy_failure() {
                s.note(format!("Could not copy: {e}"), true, now);
                redraw = true;
            }
            s.ask_about_opening(host, now) || redraw
        })
    }

    /// An event from the engine. Whether a new frame is wanted.
    pub fn engine_event(&mut self, host: &mut dyn Host, ev: Event, now: Instant) -> bool {
        self.turn(host, |s, host| {
            let redraw = s.event(host, &ev, now);
            s.ask_about_opening(host, now) || redraw
        })
    }

    /// An event from the engine, each arm doing all of its work, the MCP hub's part included.
    /// Where the hub and the rest of the window both take an event, the order is:
    ///
    /// - A run's events and its refusal reach the hub first, then the tab. The hub's lane
    ///   follows a run by its number, also on a session the tab no longer has, and makes the
    ///   client's answer from the run's events alone, so the answer is made before anything the
    ///   tab does with the event (a COMMIT ending that closes the tab, and its lane with it).
    ///   A refusal has to reach the hub first in any case: only the hub knows a refusal that
    ///   is its own to send again (an MCP run refused as busy), which the tab then does not
    ///   report.
    /// - Only once both know does an MCP tab that is free again (its run ended, or only its
    ///   paused result is left) start its next approved request: whether it may start reads
    ///   the tab's activity and the lane's run ([`AppState::mcp_next`]).
    /// - A schema level goes into the schema cache first, and the requests that waited for
    ///   their tables are checked against the cache after ([`AppState::mcp_tables_arrived`]).
    ///
    /// The rest is the hub's alone (a check, a describe, an estimate) or the window's alone.
    fn event(&mut self, host: &mut dyn Host, ev: &Event, now: Instant) -> bool {
        match ev {
            Event::Tab { tab, session, event: tab_ev @ TabEvent::Run { run, event } } => {
                if let RunEvent::Done { .. } = event {
                    // The engine records a run in the history before it says the run is done.
                    self.side_history.mark_stale();
                }
                self.mcp.run_event(*tab, *run, event, now, &self.conns, &self.schemas);
                let redraw = self.tab_event(host, *tab, *session, tab_ev, now);
                if matches!(event, RunEvent::StatementStarted { index: 0, .. }) {
                    self.mcp_estimate(*tab, *run);
                }
                if matches!(event, RunEvent::Done { .. } | RunEvent::ResultState { state: ResultState::Paused, .. }) && self.mcp.has_waiting(*tab) {
                    self.mcp_next(*tab);
                }
                redraw
            }
            Event::Tab { tab, session, event } => self.tab_event(host, *tab, *session, event, now),
            Event::RunRefused { tab, run, why } => {
                let retried = self.mcp.run_refused(*tab, *run, *why);
                self.run_refused(host, *tab, *run, *why, retried, now)
            }
            Event::TestStep { test, passed } => {
                self.test_step(*test, *passed);
                true
            }
            Event::TestDone { test, result } => {
                self.test_done(host, *test, result);
                true
            }
            Event::AzureTargets { find, result } => self.targets_found(host, *find, result),
            Event::AzureListed { list, result } => self.azure_listed(host, *list, result, now),
            Event::AzurePartListed { list, part } => self.azure_part(host, *list, part, now),
            Event::AzureListDone { list } => self.azure_list_done(host, *list, now),
            Event::Prompt { prompt, kind } => {
                let d = PromptDialog::new(*prompt, kind.clone(), &self.secrets.status());
                self.push_modal(host, Modal::Prompt(Box::new(d)));
                true
            }
            Event::ClientPrompt { client, prompt, kind } => {
                let d = PromptDialog::new(*prompt, kind.clone(), &self.secrets.status()).raised_by(client);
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
            Event::Watching { watch, event } => self.watch_event(host, *watch, event, now),
            Event::QueryHashed { job, result } => self.query_hashed(host, *job, result, now),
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
                self.store_answered(host, connection, request, result.as_ref().err(), now);
                true
            }
            Event::Script(e) => self.script_event(e, now),
            Event::Checked { job, result } => {
                self.mcp.checked(*job, result, &self.conns, &self.schemas);
                false
            }
            Event::Described { job, result } => {
                self.mcp.described(*job, result, &self.conns);
                false
            }
            Event::Estimated { job, result } => {
                if let (Some((tab, run)), Ok(Some(e))) = (self.mcp.estimated(*job), result) {
                    self.mcp_estimated(tab, run, e);
                }
                true
            }
            Event::Stopped => false,
        }
    }

    /// Something came on the control socket. Whether a new frame is wanted.
    pub fn control_event(&mut self, host: &mut dyn Host, ev: ControlEvent, now: Instant) -> bool {
        self.turn(host, |s, host| match ev {
            ControlEvent::Connected(b) => {
                s.mcp.bridge_connected(b);
                false
            }
            ControlEvent::Disconnected(b) => {
                s.mcp_bridge_gone(host, b, now);
                true
            }
            ControlEvent::Request { bridge, call, request } => {
                s.mcp_request(host, CallRef { bridge, call }, request, now);
                true
            }
        })
    }

    fn act(&mut self, host: &mut dyn Host, a: Action, now: Instant) {
        if self.page_refuses(a, now) {
            return;
        }
        match a {
            Action::Commands => self.open_commands(host),
            Action::Keys => self.open_key_sheet(host),
            Action::Settings => self.open_settings(host, now),
            Action::Switcher => self.open_switcher(host, now),
            Action::RunCurrent => self.run(host, false, now),
            Action::RunAll => self.run(host, true, now),
            Action::Escape => self.escape(host, now),
            Action::NewTab => self.new_tab(host),
            Action::CloseTab => self.request_close(host, self.tabs.active().id(), now),
            Action::ReopenTab => self.reopen_closed(host, now),
            Action::RenameTab => {
                let tab = self.tabs.active().id();
                self.start_rename(host, tab);
            }
            Action::TabMenu => self.tab_menu_from_keys(),
            Action::EditorMenu => self.editor_menu_from_keys(),
            Action::FindTab => self.open_tab_finder(host),
            Action::MoveTab { right } => {
                let i = self.tabs.active_index();
                let to = if right { i + 1 } else { i.wrapping_sub(1) };
                self.move_tab(i, to);
            }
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
            Action::Find if self.focus_in_use() == Focus::Results => self.open_filter(),
            Action::Find => self.open_find(host),
            Action::RefreshSchema => self.refresh_schema(now),
            Action::Export => self.open_export(host, now),
            // From the sidebar into a page: its chart first, or its query going back.
            Action::Focus { back } if self.focus_in_use() == Focus::Sidebar && self.tabs.active().page().is_some() => {
                if let Some(p) = self.tabs.active_mut().page_mut() {
                    p.part_focus = if back { crate::store_page::PagePart::Query } else { crate::store_page::PagePart::Chart };
                }
                self.set_focus(host, Focus::Editor);
            }
            Action::Focus { back } => {
                // From the part that has the keyboard, past results that have nothing to focus.
                // A sidebar folded away is passed by as well.
                let skip =
                    |f: Focus, s: &AppState| (f == Focus::Results && !s.tabs.active().results_focusable()) || (f == Focus::Sidebar && s.panes.side_folded);
                let mut f = self.focus_in_use().next(back);
                while skip(f, self) {
                    f = f.next(back);
                }
                self.set_focus(host, f);
            }
            Action::Pin => self.open_pin(host, now),
            Action::Upload => self.open_upload(host, now),
            Action::NewConnection => self.new_connection(host, None, now),
            Action::DuplicateConnection => {
                if let Some(Row::Conn { id, .. }) = self.sidebar.selected().cloned() {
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
            Action::QueryStore => self.open_store_list(host, now),
            Action::ToggleSidebar => self.toggle_sidebar(host, now),
            Action::ShowView(v) => self.show_view(host, v, true),
        }
    }

    /// Makes what the next frame shows ready, after the state changed (an input, an event, a
    /// wake): the active connection's schema and the sidebar's history are there, completion
    /// that waited for the schema in the tab that shows is offered, the chart of
    /// the result that shows is grouped, the cell viewer shows the cell under the grid's cursor
    /// (or the chart's crosshair), the editor marks the statement the result that shows came
    /// from, the palette of actions greys what cannot be done now, and a paused result near its
    /// end asks for more (a chart's comparison, in any tab,
    /// for all of it).
    fn settle(&mut self) {
        // A tab held in the strip is let go where it is once a menu, a panel or a dialog takes
        // the pointer (its release too), or once it is no longer where the strip holds it (a
        // key moved it, a tab before it closed): the next frame would draw another tab under
        // the pointer.
        if let Some(pointer::Capture::Tabs(tab)) = self.panes.capture
            && (self.menu.is_some() || self.setup.is_some() || !self.modals.is_empty() || self.strip.held() != self.tabs.index_of(tab))
        {
            self.let_go_of_tab();
        }
        self.ensure_active_schema();
        self.sync_temporary();
        self.sync_find();
        self.sync_picker();
        self.completion_came_back();
        self.ensure_side_history();
        self.sync_chart();
        // The editor taking the keys (a click, a key, a new tab) brings it back: a maximized
        // results pane gives it its room.
        if self.panes.maximized && matches!(self.focus, Focus::Editor | Focus::Find) {
            self.panes.maximized = false;
        }
        if self.viewer_open {
            self.follow_cell();
        }
        self.tabs.active_mut().sync_source_mark();
        self.grey_commands();
        self.maintain();
    }

    /// Loads more of a paused result once the grid comes near its end, and of a chart's
    /// comparison in any tab, which needs every row.
    fn maintain(&mut self) {
        let t = self.tabs.active_mut();
        if t.take_fetch() {
            let tab = t.id();
            self.link.send(Command::FetchMore { tab });
        }
        for t in self.tabs.iter_mut() {
            if t.take_compare_fetch() {
                self.link.send(Command::FetchMore { tab: t.id() });
            }
        }
        self.maintain_pages();
    }
}
