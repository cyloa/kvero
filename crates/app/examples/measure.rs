//! Offscreen measurements of the whole application (docs/dev/measurements.md): the start as
//! `kvero` does it (settings, font lookup, the engine, the state with its connections, history
//! and a restored session), up to the first frame drawn into memory at 2560x1440; the resident
//! memory then; after a 100,000 x 30 result is loaded in full and drawn; and after its tab is
//! closed. No window is opened: the display connection and the shared-memory buffers are not in
//! these numbers.
//!
//! `cargo run --release -p kvero --example measure -- --prepare` writes a session of five
//! tabs into the state directory; without arguments it measures. Point `XDG_CONFIG_HOME`,
//! `XDG_STATE_HOME` and `XDG_RUNTIME_DIR` at scratch folders to keep it off your own files. It
//! prints the wall clock at the first frame (`first-frame-unix-ns`) for a shell to subtract its
//! own start time from. It reads the tabs through the state's `testing` feature, which an
//! example gets from the app's dev-dependencies.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kvero::session::{SavedTab, Session};
use kvero::state::AppState;
use kvero_core::result::ResultState;
use kvero_core::secrets::Secrets;
use kvero_engine::{Engine, EngineOptions, LOCAL_CONNECTION_ID};
use kvero_ui::canvas::Canvas;
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::{Input, MemoryHost};
use kvero_ui::window::{ModifiersState as M, NamedKey};

const W: u32 = 2560;
const H: u32 = 1440;

fn mib(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

fn rss() -> u64 {
    kvero_platform::memory::rss().unwrap_or(0)
}

/// 100,000 rows of 30 columns: ids, numbers, short and longer text, dates and NULLs.
fn big_query() -> String {
    let mut cols = vec!["x AS id".to_string()];
    for i in 1..30 {
        cols.push(match i % 6 {
            0 => format!("x * {i} AS n{i}"),
            1 => format!("'name ' || (x % 997) || ' {i}' AS s{i}"),
            2 => format!("(x % 1000) * 1.25 AS d{i}"),
            3 => format!("CASE WHEN x % 4 = 0 THEN NULL ELSE date('2026-01-01', '+' || (x % 365) || ' days') END AS t{i}"),
            4 => format!("printf('%08X', x * 2654435761 % 4294967296) AS h{i}"),
            _ => format!("'status ' || (x % 7) AS c{i}"),
        });
    }
    format!("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 100000) SELECT {} FROM c", cols.join(", "))
}

fn main() {
    let started = Instant::now();
    if std::env::args().nth(1).as_deref() == Some("--prepare") {
        let tabs = (0..5)
            .map(|i| SavedTab {
                connection: LOCAL_CONNECTION_ID.into(),
                name: None,
                text: format!("-- tab {i}\nSELECT {i} AS n,\n       'tab {i}' AS label;\n"),
                caret: (1, 0),
                file: None,
                modified: false,
                stamp: None,
                digest: None,
                chart: None,
                chart_columns: Default::default(),
                range: None,
                pinned: false,
                page: None,
            })
            .collect();
        let s =
            Session { tabs, active: 0, sidebar: Some(270.0), editor: Some(260.0), folded: Vec::new(), export: None, closed: Vec::new(), ..Session::default() };
        let path = kvero_platform::paths::state_dir().join("session");
        s.save(&path).expect("write the session");
        println!("wrote {}", path.display());
        return;
    }

    // As `gui::run`, without the window.
    let (settings, _) = kvero::gui::load_settings();
    let secrets = Arc::new(Secrets::session_only("measuring"));
    let fonts = kvero_platform::fonts::ui_fonts_named(settings.ui_font.as_deref(), settings.mono_font.as_deref());
    let text = Text::with_fonts(&fonts, settings.ui_size * 4.0 / 3.0).expect("fonts");
    let mut opts = EngineOptions::new(Arc::new(|| {}));
    opts.settings = settings.clone();
    opts.secrets = secrets.clone();
    let (engine, events) = Engine::start(opts).expect("engine");
    let mut app = AppState::new(kvero::gui::options(settings, secrets, Theme::load(), Vec::new()), text, Box::new(engine));
    let mut host = MemoryHost::default();
    app.set_scale(1.0);
    app.resize(W, H);
    app.window_focus(&mut host, true, Instant::now());
    let mut buf = vec![0u32; (W * H) as usize];
    let draw = |app: &mut AppState, buf: &mut Vec<u32>| {
        let mut c = Canvas::new(buf, W as i32, H as i32);
        app.draw(&mut c, Instant::now());
    };
    draw(&mut app, &mut buf);
    let first = started.elapsed();
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    println!("first-frame-unix-ns {unix}");
    println!("tabs restored: {}", app.tabs().len());
    println!("main to first frame: {:.1} ms", first.as_secs_f64() * 1000.0);
    let rss_first = rss();
    println!("rss after the first frame: {}", mib(rss_first));
    if std::env::args().nth(1).as_deref() == Some("--first-frame") {
        return;
    }

    // A tab with the large result, loaded in full ("Load the rest"), drawn.
    app.input(&mut host, &Input::chord("t", M::CONTROL), Instant::now());
    let i = app.tabs().active_index();
    app.editor_mut(i).set_text(&big_query());
    let t0 = Instant::now();
    app.input(&mut host, &Input::named(NamedKey::Enter, M::CONTROL | M::SHIFT), Instant::now());
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let t = &app.tabs()[i];
        if t.results().first().is_some_and(|r| r.set.state() == ResultState::Paused) {
            app.load_all(i);
        }
        let t = &app.tabs()[i];
        if !t.busy() && t.summary().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "the result did not load");
        if let Ok(ev) = events.recv_timeout(Duration::from_millis(100)) {
            app.engine_event(&mut host, ev, Instant::now());
            while let Ok(ev) = events.try_recv() {
                app.engine_event(&mut host, ev, Instant::now());
            }
        }
        app.animate(Instant::now());
    }
    let loaded = t0.elapsed();
    draw(&mut app, &mut buf);
    let t = &app.tabs()[i];
    let r = &t.results()[0];
    assert_eq!(r.set.state(), ResultState::Complete, "{:?}", t.messages().lines);
    println!("result: {} rows x {} columns, {} in chunks, loaded in {:.2} s", r.set.rows(), r.set.columns().len(), mib(r.set.bytes()), loaded.as_secs_f64());
    let rss_loaded = rss();
    println!("rss with the result loaded and drawn: {}", mib(rss_loaded));

    // Closed: the tab and its result go.
    app.input(&mut host, &Input::chord("w", M::CONTROL), Instant::now());
    draw(&mut app, &mut buf);
    // Let the engine drop its side of the session.
    std::thread::sleep(Duration::from_millis(300));
    while let Ok(ev) = events.try_recv() {
        app.engine_event(&mut host, ev, Instant::now());
    }
    draw(&mut app, &mut buf);
    let rss_closed = rss();
    println!("rss after closing the tab: {}", mib(rss_closed));
    kvero_platform::memory::trim();
    println!("rss after that and malloc_trim: {}", mib(rss()));
    println!("tabs now: {}", app.tabs().len());
}
