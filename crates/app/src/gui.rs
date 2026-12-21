//! The window: a thin shell around [`AppState`]. It starts the engine with a wake that reaches
//! the event loop, turns window events into widget input, hands engine events over as they
//! arrive, and follows theme changes. Everything else is the state's.

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kvero_core::config::{ConnectionsFile, Settings};
use kvero_core::secrets::Secrets;
use kvero_engine::{Engine, EngineOptions, Event as EngineEvent};
use kvero_platform::themewatch::ThemeWatcher;
use kvero_ui::canvas::Canvas;
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::InputState;
use kvero_ui::window::{self, App, Context, CursorIcon, Event, WindowOptions};

use crate::control::{ControlEvent, ControlServer};
use crate::state::{AppState, Options};

/// What other threads tell the window.
pub enum Msg {
    /// The engine has events waiting.
    Engine,
    /// The colours may have changed.
    Theme,
    /// An MCP client's bridge sent something on the control socket.
    Control,
}

struct Shell {
    state: AppState,
    events: Receiver<EngineEvent>,
    /// The control socket's events; `None` when it could not start (another Kvero serves
    /// MCP clients, or there is no runtime folder).
    control: Option<Receiver<ControlEvent>>,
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
            Event::Focused(f) => return self.state.window_focus(cx, *f, now),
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
                let theme = Theme::load();
                cx.set_frame(theme.window_frame());
                self.state.set_theme(theme);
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

/// `settings.toml`, its problems said on stderr; the defaults when it cannot be read.
pub fn load_settings() -> Settings {
    match Settings::load(&Settings::default_path()) {
        Ok((settings, problems)) => {
            for p in problems {
                eprintln!("kvero: settings.toml: {p}");
            }
            settings
        }
        Err(e) => {
            eprintln!("kvero: {e}; using default settings");
            Settings::default()
        }
    }
}

/// What the window's state starts from: the system's paths for every file.
pub fn options(settings: Settings, secrets: Arc<Secrets>, theme: Theme) -> Options {
    Options {
        connections: ConnectionsFile::default_path(),
        recent: Some(kvero_platform::paths::state_dir().join("recent-connections")),
        ssh_config: Some(kvero_platform::paths::ssh_dir().join("config")),
        settings,
        secrets,
        theme,
        history: Some(kvero_engine::History::default_path()),
        session: Some(kvero_platform::paths::state_dir().join("session")),
        azure: Some(kvero_platform::paths::state_dir().join("azure")),
        base_dir: std::env::current_dir().unwrap_or_else(|_| kvero_platform::paths::expand_tilde("~")),
    }
}

/// Opens the window and runs until it closes. The engine shuts down (and deletes Local) when
/// the state goes.
pub fn run() -> Result<(), String> {
    let settings = load_settings();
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
    let theme = Theme::load();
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
        let mut state = AppState::new(options(settings, secrets, theme), text, Box::new(engine));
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
        Shell { state, events, control, input: InputState::default(), _theme: watcher }
    })
}
