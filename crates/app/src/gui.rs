//! The window: a thin shell around [`AppState`]. It starts the engine with a wake that reaches
//! the event loop, turns window events into widget input, hands engine events over as they
//! arrive, and follows theme changes. Everything else is the state's.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kvero_core::config::{ConnectionsFile, Settings};
use kvero_core::secrets::Secrets;
use kvero_engine::{Engine, EngineOptions, Event as EngineEvent};
use kvero_platform::picker;
use kvero_platform::themewatch::ThemeWatcher;
use kvero_ui::canvas::Canvas;
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::InputState;
use kvero_ui::window::{self, App, Context, CursorIcon, Event, Waker, WindowOptions};

use crate::control::{ControlEvent, ControlServer};
use crate::problems::FileProblems;
use crate::state::{AppState, FilePicker, Options};

/// What other threads tell the window.
pub enum Msg {
    /// The engine has events waiting.
    Engine,
    /// The colours may have changed.
    Theme,
    /// An MCP client's bridge sent something on the control socket.
    Control,
    /// The system's file dialog was answered.
    Picked,
}

/// The system's file dialog, whose answers wake the window.
struct SystemPicker {
    waker: Waker<Msg>,
    answers: Sender<(u64, picker::Answer)>,
    /// The window the dialog goes over, once it is known.
    owner: Rc<Cell<Option<picker::Owner>>>,
    /// The dialog opened last: it closes when this goes.
    dialog: Option<picker::Dialog>,
}

impl FilePicker for SystemPicker {
    fn open(&mut self, id: u64, request: picker::Request) -> Result<(), String> {
        self.dialog = None;
        let (waker, answers) = (self.waker.clone(), self.answers.clone());
        let request = picker::Request { owner: self.owner.get(), ..request };
        self.dialog = Some(picker::open(request, move |answer| {
            if answers.send((id, answer)).is_ok() {
                waker.send(Msg::Picked);
            }
        })?);
        Ok(())
    }

    fn close(&mut self) {
        self.dialog = None;
    }
}

struct Shell {
    state: AppState,
    events: Receiver<EngineEvent>,
    /// The control socket's events; `None` when it could not start (another Kvero serves
    /// MCP clients, or there is no runtime folder).
    control: Option<Receiver<ControlEvent>>,
    /// The answers of the system's file dialog, each with the dialog's number.
    picked: Receiver<(u64, picker::Answer)>,
    /// The window as such a dialog names the one it goes over.
    owner: Rc<Cell<Option<picker::Owner>>>,
    input: InputState,
    /// Kept for as long as the window lives: its thread watches the theme files.
    _theme: Option<ThemeWatcher>,
}

impl App for Shell {
    type Msg = Msg;

    fn set_scale(&mut self, scale: f32) {
        self.state.set_scale(scale);
    }

    fn resize(&mut self, w: u32, h: u32) {
        self.state.resize(w, h);
    }

    fn draw(&mut self, c: &mut Canvas) {
        self.state.draw(c, Instant::now());
    }

    fn animate(&mut self, now: Instant) -> bool {
        self.state.animate(now)
    }

    fn animating(&self) -> bool {
        self.state.animating()
    }

    fn event(&mut self, cx: &mut Context, ev: Event) -> bool {
        let now = Instant::now();
        match &ev {
            Event::CloseRequested => {
                // Open transactions are asked about first; the answer may close the window later.
                if self.state.request_quit(cx) {
                    self.quit(cx);
                }
                return true;
            }
            Event::Focused(f) => {
                self.owner.set(cx.dialog_owner());
                return self.state.window_focus(cx, *f, now);
            }
            _ => {}
        }
        let redraw = match self.input.translate(&ev, now) {
            Some(input) => self.state.input(cx, &input, now),
            None => false,
        };
        self.quit_if_ready(cx);
        redraw
    }

    fn message(&mut self, cx: &mut Context, msg: Msg) -> bool {
        let now = Instant::now();
        match msg {
            Msg::Engine => {
                let mut redraw = false;
                while let Ok(ev) = self.events.try_recv() {
                    redraw |= self.state.engine_event(cx, ev, now);
                }
                // A COMMIT before quitting may just have ended.
                self.quit_if_ready(cx);
                redraw
            }
            Msg::Theme => {
                let (theme, problems) = load_theme();
                cx.set_frame(theme.window_frame());
                self.state.set_theme(theme);
                self.state.tell_problems(vec![problems], now);
                true
            }
            Msg::Control => {
                let mut redraw = false;
                if let Some(rx) = &self.control {
                    while let Ok(ev) = rx.try_recv() {
                        redraw |= self.state.control_event(cx, ev, now);
                    }
                }
                redraw
            }
            Msg::Picked => {
                let mut redraw = false;
                while let Ok((id, answer)) = self.picked.try_recv() {
                    redraw |= self.state.file_picked(cx, id, answer, now);
                }
                redraw
            }
        }
    }

    fn wake(&mut self, cx: &mut Context) -> bool {
        self.state.wake(cx, Instant::now())
    }

    fn wake_deadline(&self) -> Option<Instant> {
        self.state.wake_deadline()
    }

    fn release_memory(&mut self) {
        self.state.text.release_memory();
    }

    fn cursor(&self) -> CursorIcon {
        self.state.cursor()
    }
}

impl Shell {
    /// Closes the window: the tabs come back next time, and an export under way stops and
    /// removes its unfinished file.
    fn quit(&mut self, cx: &mut Context) {
        self.state.quit();
        cx.exit();
    }

    /// The open transactions were committed or given up since the window was asked to close.
    fn quit_if_ready(&mut self, cx: &mut Context) {
        if self.state.quit_ready() {
            self.quit(cx);
        }
    }
}

/// The user's `settings.toml` ([`settings_from`]).
pub fn load_settings() -> (Settings, FileProblems) {
    settings_from(&Settings::default_path())
}

/// The settings in the file at `path` and what is wrong there, said on stderr too; the defaults
/// when it cannot be read.
pub fn settings_from(path: &Path) -> (Settings, FileProblems) {
    const FILE: &str = "settings.toml";
    let (settings, problems) = match Settings::load(path) {
        Ok((settings, problems)) => (settings, FileProblems::found(FILE, problems)),
        Err(e) => (Settings::default(), FileProblems::unreadable(FILE, e.reason(), Some("the default settings are used"))),
    };
    problems.print();
    (settings, problems)
}

/// The theme of the system's colours files ([`theme_from`]).
fn load_theme() -> (Theme, FileProblems) {
    theme_from(&kvero_platform::themewatch::theme_files())
}

/// The theme of the first of `files` there is, and what is wrong in the first of them, Kvero's
/// own `colors.toml`, said on stderr too. The others are the system's: not the user's to mend.
pub fn theme_from(files: &[PathBuf]) -> (Theme, FileProblems) {
    const FILE: &str = "colors.toml";
    let read = Theme::from_files(files);
    let problems = match read.unreadable {
        Some(why) => FileProblems::unreadable(FILE, why, Some("the system's theme is used, or the built-in one")),
        None => FileProblems::found(FILE, read.problems),
    };
    problems.print();
    (read.theme, problems)
}

/// What the window's state starts from: the system's paths for every file. `problems`: what was
/// wrong in the files `settings` and `theme` are from.
pub fn options(settings: Settings, secrets: Arc<Secrets>, theme: Theme, problems: Vec<FileProblems>) -> Options {
    Options {
        connections: ConnectionsFile::default_path(),
        recent: Some(kvero_platform::paths::state_dir().join("recent-connections")),
        ssh_config: Some(kvero_platform::paths::ssh_dir().join("config")),
        settings,
        settings_file: Settings::default_path(),
        secrets,
        theme,
        problems,
        history: Some(kvero_engine::History::default_path()),
        session: Some(kvero_platform::paths::state_dir().join("session")),
        azure: Some(kvero_platform::paths::state_dir().join("azure")),
        agreed: Some(kvero_platform::paths::state_dir().join("mcp-agreed.toml")),
        base_dir: std::env::current_dir().unwrap_or_else(|_| kvero_platform::paths::expand_tilde("~")),
    }
}

/// Opens the window and runs until it closes. The engine shuts down (and deletes Local) when
/// the state goes.
pub fn run() -> Result<(), String> {
    let (settings, settings_problems) = load_settings();
    // Result rows and passwords are in this process's memory: no core dumps, and no other
    // process of the user reads it through /proc or a debugger (PLAN-MCP section 8).
    if !settings.crash_dumps {
        kvero_platform::process::set_non_dumpable();
    }
    let secrets = if std::env::var("KVERO_KEYRING").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        Arc::new(Secrets::session_only("turned off by KVERO_KEYRING"))
    } else {
        Arc::new(Secrets::new())
    };
    // The families the settings name; the state sets each face's size.
    let fonts = kvero_platform::fonts::ui_fonts_named(settings.ui_font.as_deref(), settings.mono_font.as_deref());
    let text = Text::with_fonts(&fonts, settings.ui_size * 4.0 / 3.0).ok_or("no usable font was found")?;
    // The title bar Windows draws takes the theme's colours from the window's first frame.
    let (theme, theme_problems) = load_theme();
    let problems = vec![settings_problems, theme_problems];
    // On Windows the icon is resource 1 of the program (`build.rs`).
    let window_options = WindowOptions { frame: Some(theme.window_frame()), icon_resource: Some(1), ..WindowOptions::default() };
    window::run(window_options, move |waker| {
        let wake = Arc::new(Mutex::new(waker.clone()));
        let mut opts = EngineOptions::new(Arc::new(move || {
            if let Ok(w) = wake.lock() {
                w.send(Msg::Engine);
            }
        }));
        // The profiles go to the engine as the state reads them (`SetConfig`).
        opts.connections = Vec::new();
        opts.settings = settings.clone();
        opts.secrets = secrets.clone();
        let (engine, events) = Engine::start(opts).unwrap_or_else(|e| {
            eprintln!("kvero: cannot start the engine: {e}");
            std::process::exit(1);
        });
        let theme_waker = Mutex::new(waker.clone());
        let watcher = ThemeWatcher::new(move || {
            if let Ok(w) = theme_waker.lock() {
                w.send(Msg::Theme);
            }
        });
        let mut state = AppState::new(options(settings, secrets, theme, problems), text, Box::new(engine));
        // The other files' were printed as they were read.
        state.problems().iter().filter(|p| p.file == "connections.toml").for_each(FileProblems::print);
        // An MCP client reaches the app here (`kvero mcp`); only the first running app serves it.
        let control_waker = Mutex::new(waker.clone());
        let control = match ControlServer::start(&kvero_platform::paths::control_socket(), move || {
            if let Ok(w) = control_waker.lock() {
                w.send(Msg::Control);
            }
        }) {
            Ok((server, rx)) => {
                state.set_control(Box::new(server));
                Some(rx)
            }
            Err(e) => {
                eprintln!("kvero: MCP clients cannot reach this window: {e}");
                None
            }
        };
        state.set_notifier(Box::new(|connection: &str| {
            kvero_platform::notify::desktop("An MCP client asks to run SQL", &format!("on {connection}. The request waits in Kvero."));
        }));
        let (answers, picked) = channel();
        let owner = Rc::new(Cell::new(None));
        if picker::available() {
            state.set_picker(Box::new(SystemPicker { waker: waker.clone(), answers, owner: owner.clone(), dialog: None }));
        }
        Shell { state, events, control, picked, owner, input: InputState::default(), _theme: watcher }
    })
}
