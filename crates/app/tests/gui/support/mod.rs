//! The rig every test of the app shares: the app on a real engine (on SQLite files and Local, or
//! the servers of a Docker rig) or on a script of the engine's part, driven by synthetic keys,
//! clicks and control-socket requests, and drawn offscreen after every step as the window would,
//! so the grid's geometry (which decides fetching more rows) is real.
//!
//! What a test reads of the app goes through the rig's readers, and what it does through input,
//! engine events, MCP requests or the few writers of `kvero`'s `testing` feature. No test
//! touches the state's fields, so a change to the state's shape changes this module, not the
//! tests.
//!
//! - **One environment.** `Rig::builder()` makes a temporary folder with the config, the state,
//!   the history and the engine's files in it ([`EngineOptions::isolated`]), with secrets in
//!   memory only (or, with `.keyring()`, a keyring in memory) and no `ssh_config`: nothing of
//!   the user's is read or written. File prompts start in that folder too.
//! - **One clock.** Inputs, events and frames are given [`Rig::now`]: the time, plus what the
//!   test let pass with [`Rig::pass`] (an MCP card is armed that way).
//! - **One way to wait.** Every pump has a deadline ([`T`]) and says what it waited for.
//! - **One way to answer.** The engine's questions are answered through their dialogs, and
//!   buttons are found by their names ([`Rig::tab_to`]), never by counting Tabs.
//! - **The modal on top is asked for by what it holds** (`r.modal::<PinForm>()`,
//!   `r.top::<Confirm>()`): [`ModalKind`] says which variant holds which.
//!
//! Here are the rig, how it starts, its input and its readers. `pump` takes the engine's events
//! in and answers its questions; `script` plays the engine's part against the commands the app
//! sent, and makes every event a scripted test hands the app; `modals` finds the modal on top
//! and its buttons; `picker` plays the system's file dialog; `mcp` is the control socket's side; `helpers` holds what the feature
//! modules share besides the rig.

mod helpers;
mod mcp;
mod modals;
mod picker;
mod pump;
mod script;

pub use helpers::*;
pub use mcp::*;
pub use modals::*;
pub use picker::*;
pub use pump::*;
pub use script::*;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use kvero::connections::Connections;
use kvero::export::Job;
use kvero::find::FindBar;
use kvero::keymap::Focus;
use kvero::layout::Layout;
use kvero::pins::Pinning;
use kvero::problems::FileProblems;
use kvero::schema::ConnSchema;
use kvero::session::Session;
use kvero::sidebar::{Row, Sidebar};
use kvero::state::{AppState, EngineLink, Options, TabSet};
use kvero::tab::QueryTab;
use kvero::viewer::CellViewer;
use kvero_core::config::{ConnectionsFile, Settings};
use kvero_core::secrets::Secrets;
use kvero_engine::{Command, Delivery, Engine, EngineOptions, Event, PinInfo, Split};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::Editor;
use kvero_ui::widgets::{Input, MemoryHost};
use kvero_ui::window::{ModifiersState as M, MouseButton, NamedKey};

/// How long a test waits for the engine before it fails.
pub const T: Duration = Duration::from_secs(30);
pub const NONE: M = M::empty();

/// Records the commands instead of sending them: the script reads them, and so do the tests.
#[derive(Clone, Default)]
pub struct Recorder(pub Arc<Mutex<Vec<Command>>>);

impl EngineLink for Recorder {
    fn send(&self, cmd: Command) {
        self.0.lock().unwrap().push(cmd);
    }
}

/// A scripted rig's link: the recorder, and the engine's part in changing the kept secrets,
/// which the script would otherwise have to play after every form that saves one.
struct Scripted {
    rec: Recorder,
    secrets: Arc<Secrets>,
}

impl EngineLink for Scripted {
    fn send(&self, cmd: Command) {
        if let Command::Secret(op) = &cmd {
            op.hold(&self.secrets);
            let _ = op.clone().apply(&self.secrets);
        }
        self.rec.send(cmd);
    }
}

/// The real engine, sharing the handle with the rig so it can be shut down at the end.
struct Shared(Arc<Engine>);

impl EngineLink for Shared {
    fn send(&self, cmd: Command) {
        self.0.send(cmd);
    }
}

/// Where a real engine's core thread stops after an event while a test holds it
/// ([`Rig::hold_engine`]): the engine calls its wake on that thread.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    turned: Condvar,
}

#[derive(Default)]
struct GateState {
    shut: bool,
    /// The core thread stands at the gate.
    reached: bool,
}

impl Gate {
    /// The engine's wake: goes by an open gate, waits at a shut one.
    fn pass(&self) {
        let mut s = self.state.lock().unwrap();
        while s.shut {
            s.reached = true;
            self.turned.notify_all();
            s = self.turned.wait(s).unwrap();
        }
        s.reached = false;
    }
}

/// The engine stands still until this goes.
pub struct EngineHold(Arc<Gate>);

impl Drop for EngineHold {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().shut = false;
        self.0.turned.notify_all();
    }
}

/// Sets up what the engine holds before the app starts: given the rig's folder, the engine and
/// its events.
type Prepare = Box<dyn FnOnce(&Path, &Engine, &Receiver<Event>)>;

/// The app as the window drives it, the folder its files live in, and the last frame drawn.
pub struct Rig {
    /// First, so the engine stops (with the last handle to it) before the folder goes.
    app: AppState,
    events: Option<Receiver<Event>>,
    engine: Option<Arc<Engine>>,
    gate: Arc<Gate>,
    pub host: MemoryHost,
    /// The app's secrets: in memory, shared with the engine as in the binary.
    pub secrets: Arc<Secrets>,
    /// The commands a scripted rig's app sent (none on a real engine).
    pub rec: Recorder,
    /// The engine's part, for a scripted rig.
    pub script: Script,
    /// What the MCP client was answered.
    pub answers: Answers,
    /// The call number of the next MCP request.
    pub next_call: u64,
    /// Every question a pump answered, by kind, in order.
    pub asked: Vec<&'static str>,
    /// What the test let pass on the rig's clock.
    ahead: Duration,
    pub w: u32,
    pub h: u32,
    pub buf: Vec<u32>,
    /// The rig's folder; shared with the app's next run on it.
    pub dir: Arc<tempfile::TempDir>,
}

/// How a [`Rig`] starts: its folder and config file, the settings, the theme and scale, the
/// app's secrets and an MCP client. `start` puts the app on a real engine, `scripted` on a
/// recorder with the script playing the engine.
pub struct Builder {
    connections: Option<String>,
    settings: Settings,
    theme: Theme,
    problems: Vec<FileProblems>,
    scale: f32,
    /// The window's size, logical pixels.
    window: (u32, u32),
    secrets: Option<Arc<Secrets>>,
    folder: Option<Arc<tempfile::TempDir>>,
    mcp: Option<String>,
    mcp_client: Option<String>,
    prepare: Option<Prepare>,
}

impl Builder {
    /// `connections.toml` as written before the app starts; `$DIR` stands for the rig's folder.
    /// Without it the file is empty, or as the earlier run on the same folder left it.
    pub fn connections(mut self, text: &str) -> Builder {
        self.connections = Some(text.to_string());
        self
    }

    /// The settings of the app and of the engine `start` gives it.
    pub fn settings(mut self, settings: Settings) -> Builder {
        self.settings = settings;
        self
    }

    /// What was wrong in the files the settings and the theme were read from.
    pub fn problems(mut self, problems: Vec<FileProblems>) -> Builder {
        self.problems = problems;
        self
    }

    /// The theme, and the scale of a window of 1280 by 800 logical pixels.
    pub fn theme(mut self, theme: Theme, scale: f32) -> Builder {
        self.theme = theme;
        self.scale = scale;
        self
    }

    /// A window of `w` by `h` logical pixels instead of 1280 by 800: a short one, for a panel
    /// taller than it.
    pub fn window(mut self, w: u32, h: u32) -> Builder {
        self.window = (w, h);
        self
    }

    /// The app's secrets, shared with the test so it can see what was kept: in memory, never
    /// the desktop's keyring. Without it the rig makes a store that keeps secrets for the
    /// session only, so no question offers "Remember".
    pub fn secrets(mut self, secrets: Arc<Secrets>) -> Builder {
        self.secrets = Some(secrets);
        self
    }

    /// Secrets over a keyring in memory, so the questions offer "Remember" as with the system's
    /// keyring.
    pub fn keyring(self) -> Builder {
        self.secrets(Arc::new(Secrets::memory_keyring()))
    }

    /// The rig on the folder of an earlier one, which goes on holding it: the app's next run.
    pub fn folder(mut self, dir: Arc<tempfile::TempDir>) -> Builder {
        self.folder = Some(dir);
        self
    }

    /// An MCP client connected, which said hello from `project` (PLAN-MCP section 6).
    pub fn mcp(mut self, project: &str) -> Builder {
        self.mcp = Some(project.to_string());
        self
    }

    /// The name the MCP client of `.mcp(project)` gave in `initialize`, sent with its hello as
    /// the bridge sends it: not made fit to show.
    pub fn mcp_client(mut self, name: &str) -> Builder {
        self.mcp_client = Some(name.to_string());
        self
    }

    /// Runs `f` on the rig's folder and the real engine before the app starts, to put data where
    /// the test needs it.
    pub fn prepare(mut self, f: impl FnOnce(&Path, &Engine, &Receiver<Event>) + 'static) -> Builder {
        self.prepare = Some(Box::new(f));
        self
    }

    /// The app on a real engine, on the same folder and secrets. `None` on a machine without
    /// fonts, with a note: the test skips (`let Some(mut r) = ... else { return };`).
    pub fn start(mut self) -> Option<Rig> {
        let ui_text = Text::for_test(14.0)?;
        let dir = self.make_folder();
        // No test runs the user's own `az`: one without a fake CLI of its own gets one that is
        // not there, which fails at once.
        if self.settings.azure_cli.is_none() {
            self.settings.azure_cli = Some(kvero_engine::testing::no_azure_cli(dir.path()));
        }
        let secrets = self.secrets.clone().unwrap_or_else(|| Arc::new(Secrets::session_only("tests")));
        let mut eo = EngineOptions::isolated(dir.path());
        eo.settings = self.settings.clone();
        eo.secrets = secrets.clone();
        // A fake CLI of the test's own runs as if the user had let it before.
        if let (Some(cli), Some(record)) = (&eo.settings.azure_cli, &eo.trusted_scripts)
            && Path::new(cli).exists()
        {
            kvero_engine::testing::allow_azure_cli(record, cli);
        }
        let gate = Arc::new(Gate::default());
        let at_gate = gate.clone();
        eo.wake = Arc::new(move || at_gate.pass());
        let text = std::fs::read_to_string(connections_path(dir.path())).unwrap_or_default();
        if let Ok(file) = ConnectionsFile::parse(&text) {
            eo.connections = file.connections().to_vec();
            eo.ssh = file.ssh_profiles().to_vec();
        }
        let (engine, events) = Engine::start(eo).expect("the engine starts");
        if let Some(f) = self.prepare.take() {
            f(dir.path(), &engine, &events);
        }
        let engine = Arc::new(engine);
        let link = Box::new(Shared(engine.clone()));
        let mut r = self.rig(dir, secrets, link, ui_text, Recorder::default(), Some((engine, events)));
        r.gate = gate;
        Some(r)
    }

    /// The app on a recorder instead of an engine: the test plays the engine's events, with
    /// the script or by hand. `None` without fonts, as with [`Builder::start`].
    pub fn scripted(mut self) -> Option<Rig> {
        let ui_text = Text::for_test(14.0)?;
        let dir = self.make_folder();
        let secrets = self.secrets.clone().unwrap_or_else(|| Arc::new(Secrets::session_only("tests")));
        let rec = Recorder::default();
        let link = Box::new(Scripted { rec: rec.clone(), secrets: secrets.clone() });
        Some(self.rig(dir, secrets, link, ui_text, rec, None))
    }

    /// The rig's folder, with the config file written.
    fn make_folder(&mut self) -> Arc<tempfile::TempDir> {
        let dir = self.folder.take().unwrap_or_else(|| Arc::new(tempfile::tempdir().unwrap()));
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        let path = connections_path(dir.path());
        match &self.connections {
            Some(text) => std::fs::write(&path, with_dir(text, dir.path())).unwrap(),
            None if !path.exists() => std::fs::write(&path, "").unwrap(),
            None => {}
        }
        dir
    }

    fn rig(
        self,
        dir: Arc<tempfile::TempDir>,
        secrets: Arc<Secrets>,
        link: Box<dyn EngineLink>,
        text: Text,
        rec: Recorder,
        real: Option<(Arc<Engine>, Receiver<Event>)>,
    ) -> Rig {
        // The real engine and its events, on a rig that has one.
        let (engine, events) = real.map_or((None, None), |(e, ev)| (Some(e), Some(ev)));
        let opts = options(dir.path(), self.settings, self.theme, self.problems, secrets.clone());
        let mut app = AppState::new(opts, text, link);
        let answers = Answers::default();
        app.set_control(Box::new(answers.clone()));
        let mut r = Rig {
            app,
            events,
            engine,
            gate: Arc::default(),
            host: MemoryHost::default(),
            secrets,
            rec,
            script: Script::default(),
            answers,
            next_call: 1,
            asked: Vec::new(),
            ahead: Duration::ZERO,
            w: 0,
            h: 0,
            buf: Vec::new(),
            dir,
        };
        r.size(self.window.0, self.window.1, self.scale);
        if let Some(project) = self.mcp {
            r.control(kvero::control::ControlEvent::Connected(BRIDGE));
            r.request(kvero_core::assist::Request::Hello { project, client: self.mcp_client });
        }
        r
    }
}

impl Rig {
    /// The app on an empty config with the default settings, theme and scale, until the
    /// builder says otherwise.
    pub fn builder() -> Builder {
        Builder {
            connections: None,
            settings: Settings::default(),
            theme: Theme::default(),
            problems: Vec::new(),
            scale: 1.0,
            window: (1280, 800),
            secrets: None,
            folder: None,
            mcp: None,
            mcp_client: None,
            prepare: None,
        }
    }

    /// The app's next run on this rig's folder, on a recorder: the session it saved comes back.
    pub fn next_run(&self) -> Rig {
        Rig::builder().folder(self.dir.clone()).scripted().expect("the fonts this rig was drawn in")
    }

    /// The window is now `w` by `h` logical pixels at scale 1: smaller than what was opened in
    /// it needs, for one.
    pub fn resize(&mut self, w: u32, h: u32) {
        self.size(w, h, 1.0);
    }

    fn size(&mut self, w: u32, h: u32, scale: f32) {
        self.w = (w as f32 * scale) as u32;
        self.h = (h as f32 * scale) as u32;
        self.app.set_glide(false);
        self.app.set_scale(scale);
        self.app.resize(self.w, self.h);
        let now = self.now();
        self.app.window_focus(&mut self.host, true, now);
        self.draw();
    }

    /// Stops the real engine until the hold goes: what the app sends meanwhile waits in order,
    /// and the engine takes all of it before anything it does for the first of it. For a test
    /// of two commands that must reach the engine together.
    pub fn hold_engine(&self) -> EngineHold {
        let engine = self.engine.as_ref().expect("a rig on a real engine");
        self.gate.state.lock().unwrap().shut = true;
        // A run for a tab there is none of is refused at once, which the app takes no notice of:
        // an event, so the core thread comes to the gate.
        let (delivery, split) = (Delivery::Grid, Split::Batches);
        engine.send(Command::Run { tab: u64::MAX, run: u64::MAX, sql: String::new(), delivery, split, range: None, history: false });
        let s = self.gate.state.lock().unwrap();
        let (s, late) = self.gate.turned.wait_timeout_while(s, T, |s| !s.reached).unwrap();
        assert!(!late.timed_out(), "the engine comes to the gate");
        drop(s);
        EngineHold(self.gate.clone())
    }

    // The clock ---------------------------------------------------------------------------------

    /// The time every input, event and frame is given: the clock, plus what [`Rig::pass`] let
    /// pass.
    pub fn now(&self) -> Instant {
        Instant::now() + self.ahead
    }

    /// Lets `d` pass on the rig's clock, without waiting for it.
    pub fn pass(&mut self, d: Duration) {
        self.ahead += d;
    }

    // Input -------------------------------------------------------------------------------------

    /// Steps glide, as they do in the app (`on`), or jump, as the rig starts.
    pub fn set_glide(&mut self, on: bool) {
        self.app.set_glide(on);
    }

    /// Draws the frames of what glides, as the window asks for them, until nothing does; no more
    /// than three seconds of them on the rig's clock.
    pub fn glide_out(&mut self) {
        for _ in 0..180 {
            if !self.app.animating() {
                return;
            }
            self.pass(Duration::from_millis(16));
            let now = self.now();
            self.app.animate(now);
            self.draw();
        }
    }

    pub fn draw(&mut self) {
        self.buf.resize((self.w * self.h) as usize, 0);
        let now = self.now();
        let mut c = Canvas::new(&mut self.buf, self.w as i32, self.h as i32);
        self.app.draw(&mut c, now);
    }

    /// Hands the app UI input, takes the engine events that came meanwhile, and draws.
    pub fn send(&mut self, input: Input) {
        let now = self.now();
        self.send_at(input, now);
    }

    /// As [`Rig::send`], at the time `at`.
    pub fn send_at(&mut self, input: Input, at: Instant) {
        self.app.input(&mut self.host, &input, at);
        self.pump_now();
        self.draw();
    }

    /// Hands the app UI input with no frame before or after it: for input that lands on what
    /// the last frame showed, after the state under it changed.
    pub fn input_undrawn(&mut self, input: Input) {
        let now = self.now();
        self.app.input(&mut self.host, &input, now);
    }

    pub fn key(&mut self, k: NamedKey, mods: M) {
        self.send(Input::named(k, mods));
    }

    pub fn chord(&mut self, s: &str, mods: M) {
        self.send(Input::chord(s, mods));
    }

    /// Types text; a line break is Enter.
    pub fn type_text(&mut self, s: &str) {
        for ch in s.chars() {
            match ch {
                '\n' => self.key(NamedKey::Enter, NONE),
                c => self.send(Input::typed(&c.to_string())),
            }
        }
    }

    pub fn click(&mut self, x: i32, y: i32, button: MouseButton) {
        let (x, y) = (x as f64, y as f64);
        self.send(Input::PointerMove { x, y });
        self.send(Input::Press { x, y, button, clicks: 1, mods: NONE });
        self.send(Input::Release { x, y, button });
    }

    /// F6 until `f` has the keyboard.
    pub fn focus(&mut self, f: Focus) {
        for _ in 0..4 {
            if self.app.focus() == f {
                return;
            }
            self.key(NamedKey::F6, NONE);
        }
        assert_eq!(self.app.focus(), f);
    }

    /// The window loses the focus and gets it back, which reads the config file again.
    pub fn refocus(&mut self) {
        let now = self.now();
        self.app.window_focus(&mut self.host, false, now);
        self.app.window_focus(&mut self.host, true, now);
    }

    /// The window gains or loses the focus at the time `at`, and draws.
    pub fn window_focus_at(&mut self, focused: bool, at: Instant) {
        self.app.window_focus(&mut self.host, focused, at);
        self.draw();
    }

    /// Writes the config file anew (`$DIR` replaced) and lets the app read it, as when the
    /// window comes back to the front. No wait for a new modification time: the app tells a
    /// change by the file's bytes, also one that keeps its size and stamp.
    pub fn rewrite_config(&mut self, connections: &str) {
        std::fs::write(connections_path(self.dir.path()), with_dir(connections, self.dir.path())).unwrap();
        self.refocus();
        self.pump_now();
        self.draw();
    }

    /// Replaces the active editor's text, as a paste would.
    pub fn set_sql(&mut self, sql: &str) {
        self.active_editor_mut().set_text(sql);
    }

    /// The active tab sends its runs with `range` from now on, as the time range picker does.
    pub fn set_time_range(&mut self, range: kvero_core::driver::TimeRange) {
        let i = self.app.tabs().active_index();
        self.app.set_time_range(i, range);
    }

    /// Whether the box in the bar of the time range is lit now: an entry of the history just
    /// changed the active tab's range.
    pub fn range_lit(&self) -> bool {
        self.app.range_lit(self.now())
    }

    /// What the bar of the time range says, if it shows: the box's label, and why the query
    /// sets the range when it does.
    pub fn range_bar(&self) -> Option<(String, Option<String>)> {
        self.app.range_bar()
    }

    /// The keys completion knows of the `dynamic` column `column` on connection `connection`.
    pub fn dynamic_keys(&self, connection: &str, column: &str) -> Vec<String> {
        self.app.dynamic_keys(connection, column)
    }

    /// The items of the menu that shows.
    pub fn menu_items(&self) -> Option<Vec<kvero::state::MenuLine>> {
        self.app.menu_items()
    }

    /// The starter queries the active tab's empty editor lists, by their titles, and where the
    /// last frame drew the line of each that shows.
    pub fn starter_lines(&self) -> (Vec<&'static str>, Vec<Rect>) {
        self.app.starter_lines()
    }

    /// Where the menu that shows was drawn last.
    pub fn menu_rect(&self) -> Option<Rect> {
        self.app.menu_rect()
    }

    /// Where the menu that shows drew its item `label`, greyed or not.
    pub fn menu_item_rect(&self, label: &str) -> Option<Rect> {
        self.app.menu_item_rect(label)
    }

    /// The editor of tab `i`, to put text and a caret into it as a paste and a click would.
    pub fn editor_mut(&mut self, i: usize) -> &mut Editor {
        self.app.editor_mut(i)
    }

    /// The active tab's editor, as [`Rig::editor_mut`].
    pub fn active_editor_mut(&mut self) -> &mut Editor {
        let i = self.app.tabs().active_index();
        self.editor_mut(i)
    }

    /// Clicks the sub-tab of the active tab's result `n` (from 0).
    pub fn show_result(&mut self, n: usize) {
        let strip = self.app.layout().result_tabs;
        let y = strip.y + strip.h / 2;
        let x = (strip.x..strip.right())
            .find(|&x| self.tab().result_tabs().hit(x as f64, y as f64) == Some(kvero::results::View::Result(n)))
            .unwrap_or_else(|| panic!("no sub-tab for result {n}"));
        self.click(x + 2, y, MouseButton::Left);
    }

    /// Selects `row` in the connection list, the part of the sidebar above the schema tree,
    /// with the sidebar focused.
    pub fn sidebar_select(&mut self, row: Row) {
        self.focus(Focus::Sidebar);
        self.app.focus_sidebar_list();
        self.app.select_in_sidebar(&row);
    }

    /// Puts the cursor of the sidebar's connection list on `row`, leaving the focus as it is.
    pub fn sidebar_cursor(&mut self, row: Row) {
        self.app.select_in_sidebar(&row);
    }

    /// Gives the sidebar's keys to its connection list instead of the schema tree.
    pub fn sidebar_list(&mut self) {
        self.app.focus_sidebar_list();
    }

    /// Puts the cursor of `conn`'s tree on node `id`, as the arrow keys would.
    pub fn select_in_tree(&mut self, conn: &str, id: u64) {
        let now = self.now();
        self.app.select_in_tree(conn, id, now);
    }

    /// Shows `table` of `path` in the active connection's tree, as a list of tables elsewhere
    /// would.
    pub fn show_in_tree(&mut self, path: &kvero_core::schema::SchemaPath, table: &str) {
        self.app.show_in_tree(&mut self.host, path, table);
        self.draw();
    }

    /// Forgets the schemas loaded so far, as at the start.
    pub fn forget_schemas(&mut self) {
        self.app.forget_schemas();
    }

    /// Pin ages are measured from `at`, so images of them hold still.
    pub fn fix_wall_clock(&mut self, at: SystemTime) {
        self.app.fix_wall_clock(at);
    }

    /// The window asks to close; whether it may at once.
    pub fn request_quit(&mut self) -> bool {
        self.app.request_quit(&mut self.host)
    }

    /// The window closes.
    pub fn quit(&mut self) {
        self.app.quit();
    }

    /// Whether every open transaction was committed or given up, so the window may close.
    pub fn quit_ready(&self) -> bool {
        self.app.quit_ready()
    }

    /// The items of the menu that is open, separators left out, with their enabled and ticked
    /// state; empty with none open. [`Rig::menu_items`] gives the lines as the list shows them.
    pub fn menu_entries(&self) -> Vec<kvero_ui::widgets::menu::MenuItem> {
        self.app.menu_entries().0
    }

    /// The label of the open menu's item that is lit, if one is.
    pub fn menu_lit(&self) -> Option<String> {
        self.app.menu_entries().1.map(|it| it.label)
    }

    /// Picks the item `label` of the menu that is open, with the keys: Down until it is lit,
    /// then Enter. It has to be there, and enabled.
    pub fn menu_pick(&mut self, label: &str) {
        let item = self.menu_entries().into_iter().find(|it| it.label == label);
        assert!(item.as_ref().is_some_and(|it| it.enabled), "{label:?} is not in the menu, or not enabled: {:?}", self.menu_entries());
        for _ in 0..40 {
            if self.app.menu_entries().1.is_some_and(|it| it.label == label) {
                return self.key(NamedKey::Enter, NONE);
            }
            self.key(NamedKey::ArrowDown, NONE);
        }
        panic!("{label:?} was never lit");
    }

    /// The result that shows takes `render` as its render hint, as a KQL driver attaches the
    /// chart its query's `render` asks for.
    pub fn set_render(&mut self, render: Option<kvero_core::result::chart::Render>) {
        self.app.set_render(render);
        self.draw();
    }

    /// Saves the session now.
    pub fn save_session(&mut self) {
        self.app.save_session();
    }

    /// A deadline came at `at`, as the window's wake-up says; whether a frame is wanted.
    pub fn wake(&mut self, at: Instant) -> bool {
        self.app.wake(&mut self.host, at)
    }

    /// When the window would wake the app next.
    pub fn wake_deadline(&self) -> Option<Instant> {
        self.app.wake_deadline()
    }

    /// Whether the results pane takes the editor's room (the result strip's Maximize).
    pub fn results_maximized(&self) -> bool {
        self.app.results_maximized()
    }

    /// The tooltip that shows.
    pub fn tooltip(&self) -> Option<&str> {
        self.app.tooltip()
    }

    /// Whether the chart setup is open.
    pub fn setup_open(&self) -> bool {
        self.app.setup_open()
    }

    /// What the open chart setup shows.
    pub fn setup_model(&self) -> Option<kvero::results::chart::setup::SetupModel> {
        self.app.setup_model()
    }

    /// Where the open chart setup drew `hit`.
    pub fn setup_rect(&self, hit: kvero::results::chart::setup::SetupHit) -> Option<Rect> {
        self.app.setup_rect(hit)
    }

    /// The chip or button of the chart setup with the keyboard's focus ring.
    pub fn setup_focus(&self) -> Option<kvero::results::chart::setup::SetupHit> {
        self.app.setup_focus()
    }

    /// Presses `hit` of the open chart setup, as a click on it would, whether or not it shows.
    pub fn setup_press(&mut self, hit: kvero::results::chart::setup::SetupHit) {
        let now = self.now();
        self.app.press_setup(hit, now);
        self.draw();
    }

    // What the app shows -----------------------------------------------------------------------

    pub fn tabs(&self) -> &TabSet {
        self.app.tabs()
    }

    /// The active tab.
    pub fn tab(&self) -> &QueryTab {
        self.app.tabs().active()
    }

    /// The tab of id `tab`.
    pub fn tab_of(&self, tab: kvero_engine::TabId) -> &QueryTab {
        self.app.tabs().iter().find(|t| t.id() == tab).unwrap_or_else(|| panic!("tab {tab} is shown"))
    }

    /// The part of the window that has the keyboard.
    pub fn focused(&self) -> Focus {
        self.app.focus()
    }

    /// The status bar's notice.
    pub fn notice(&self) -> Option<&str> {
        self.app.notice()
    }

    /// Whether a chart's picture is being made for the clipboard (Ctrl+Alt+C).
    pub fn picture_pending(&self) -> bool {
        self.app.picture_pending()
    }

    /// The status bar's texts, left to right.
    pub fn status(&self) -> Vec<String> {
        self.app.status_texts(self.now())
    }

    /// The status bar's texts at the time `at`.
    pub fn status_at(&self, at: Instant) -> Vec<String> {
        self.app.status_texts(at)
    }

    /// Where the last frame drew the status bar's segment that says `text`.
    pub fn status_rect(&self, text: &str) -> Option<Rect> {
        self.app.status_rect(text)
    }

    /// Each tab as the strip drew it at the last frame: whether it shows the dot of a query
    /// that keeps its session, and the time of one that runs.
    pub fn tab_marks(&self) -> Vec<(bool, Option<String>)> {
        self.app.strip().tabs().iter().map(|t| (t.running, t.elapsed.clone().filter(|_| t.running))).collect()
    }

    /// Each tab as the strip drew it at the last frame: its name and its connection.
    pub fn tab_labels(&self) -> Vec<(String, String)> {
        self.app.strip().tabs().iter().map(|t| (t.title.clone(), t.detail.clone())).collect()
    }

    /// Each tab's badge as the strip drew it at the last frame: its word and colour.
    pub fn tab_badges(&self) -> Vec<Option<(String, u32)>> {
        self.app.strip().tabs().iter().map(|t| t.badge.clone()).collect()
    }

    /// Each tab's news as the strip drew it at the last frame: the colour of its mark.
    pub fn tab_news(&self) -> Vec<Option<u32>> {
        self.app.strip().tabs().iter().map(|t| t.news.map(|n| n.1)).collect()
    }

    /// Which tabs the strip drew pinned at the last frame.
    pub fn tab_pins(&self) -> Vec<bool> {
        self.app.strip().tabs().iter().map(|t| t.pinned).collect()
    }

    /// The pointer's shape where it is.
    pub fn cursor_icon(&self) -> kvero_ui::window::CursorIcon {
        self.app.cursor()
    }

    /// The tooltip of what is at (x, y), once the pointer rested there.
    pub fn rest_on(&mut self, x: i32, y: i32) -> Option<String> {
        self.send(Input::PointerMove { x: f64::from(x), y: f64::from(y) });
        let due = self.wake_deadline()?;
        self.pass(std::time::Duration::from_millis(600));
        self.wake(due.max(self.now()));
        self.tooltip().map(str::to_string)
    }

    /// Where the last frame drew the tab at place `i` of the strip.
    pub fn strip_tab(&self, i: usize) -> Rect {
        self.app.strip().tab_rect(i).unwrap_or_else(|| panic!("tab {i} shows in the strip"))
    }

    /// Where the last frame drew the strip's "+".
    pub fn strip_new(&self) -> Rect {
        self.app.strip().new_rect()
    }

    /// Whether the strip holds a tab pressed in it.
    pub fn strip_holds(&self) -> bool {
        self.app.strip().holds()
    }

    /// The place of the tab the strip shows as active.
    pub fn strip_active(&self) -> usize {
        self.app.strip().active()
    }

    /// A double click at (x, y), the second press saying so.
    pub fn double_click(&mut self, x: i32, y: i32, mods: M) {
        let (x, y) = (f64::from(x), f64::from(y));
        self.send(Input::PointerMove { x, y });
        for clicks in [1, 2] {
            self.send(Input::Press { x, y, button: MouseButton::Left, clicks, mods });
            self.send(Input::Release { x, y, button: MouseButton::Left });
        }
    }

    pub fn sidebar(&self) -> &Sidebar {
        self.app.sidebar()
    }

    /// The schema of connection `conn`, if it was used.
    pub fn schema_of(&self, conn: &str) -> Option<&ConnSchema> {
        self.app.schema(conn)
    }

    /// Where the last frame put each part of the window.
    pub fn layout(&self) -> &Layout {
        self.app.layout()
    }

    pub fn find_bar(&self) -> Option<&FindBar> {
        self.app.find_bar()
    }

    pub fn viewer(&self) -> &CellViewer {
        self.app.viewer()
    }

    pub fn viewer_open(&self) -> bool {
        self.app.viewer_open()
    }

    /// The export under way.
    pub fn export_job(&self) -> Option<&Job> {
        self.app.export_job()
    }

    pub fn export_running(&self) -> bool {
        self.app.export_running()
    }

    /// The pins in Local.
    pub fn pins(&self) -> &[PinInfo] {
        self.app.pins()
    }

    /// The pins and refreshes under way.
    pub fn pinning(&self) -> &[Pinning] {
        self.app.pinning()
    }

    pub fn conns(&self) -> &Connections {
        self.app.conns()
    }

    pub fn theme(&self) -> &Theme {
        self.app.theme()
    }

    /// The UI's text, to measure with.
    pub fn text(&mut self) -> &mut Text {
        self.app.text_mut()
    }

    /// The session the app would save now.
    pub fn session(&self) -> Session {
        self.app.session()
    }

    /// When the session will be saved.
    pub fn session_due(&self) -> Option<Instant> {
        self.app.session_due()
    }

    /// Writes the last frame as `<name>.ppm` into the snapshot folder.
    /// The listed App Insights resources and workspaces reach the fake server `fake`.
    pub fn reach_azure_at(&mut self, fake: &kvero_testkit::FakeHttps) {
        self.app.reach_azure_at(fake.url(), fake.ca_file().display().to_string());
    }

    pub fn snap(&mut self, name: &str) {
        self.draw();
        let dir = std::env::var_os("KVERO_SNAPSHOT_DIR").map_or_else(|| std::env::temp_dir().join("kvero-app-snapshots"), PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.ppm")), kvero_ui::window::ppm(&self.buf, self.w, self.h)).unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // The state holds a handle to the engine too; the last one stops it.
        self.engine.take();
    }
}

/// What a pump types into one of the engine's questions.
/// The config file in the rig's folder.
pub fn connections_path(dir: &Path) -> PathBuf {
    dir.join("config").join("connections.toml")
}

/// The settings file in the rig's folder, which is not there until a test or the settings form
/// writes it.
pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("config").join("settings.toml")
}

/// `text` with `$DIR` as the rig's folder, written as it goes into a TOML string: a Windows
/// path's backslashes doubled, so `C:\users\…` is not read as escapes.
fn with_dir(text: &str, dir: &Path) -> String {
    text.replace("$DIR", &dir.display().to_string().replace('\\', "\\\\"))
}

/// The history database, which the app reads and the engine writes.
pub fn history_path(dir: &Path) -> PathBuf {
    dir.join("state").join("history.db")
}

/// The record of what the user agreed an MCP client may do.
pub fn agreed_path(dir: &Path) -> PathBuf {
    dir.join("state").join("mcp-agreed.toml")
}

/// The app's options on the rig's folder: the config, the state and the history are all there,
/// no `ssh_config` is read, and file prompts start there.
fn options(dir: &Path, settings: Settings, theme: Theme, problems: Vec<FileProblems>, secrets: Arc<Secrets>) -> Options {
    Options {
        connections: connections_path(dir),
        recent: Some(dir.join("state").join("recent")),
        ssh_config: None,
        settings,
        settings_file: settings_path(dir),
        secrets,
        theme,
        problems,
        history: Some(history_path(dir)),
        session: Some(dir.join("state").join("session")),
        azure: Some(dir.join("state").join("azure")),
        agreed: Some(agreed_path(dir)),
        base_dir: dir.to_path_buf(),
    }
}
