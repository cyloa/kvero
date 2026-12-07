//! Spike A (docs/dev/plans/PLAN.md section 12): the results grid over a synthetic 100,000 x 30
//! result, drawn offscreen at 2560x1440, timed. No window is opened, so the Wayland buffers and the
//! compositor are not in these numbers.
//!
//! `cargo run --release -p kvero-ui --example spike_a -- [--fast] [--first-frame]`
//!
//! `--fast` draws plain ASCII cells through the fast path (no harfrust), as the grid does by
//! default; without it every cell is shaped by cosmic-text. `--first-frame` stops
//! after the first frame and prints the wall clock then, for a start-up time measured from
//! outside the process (see `docs/dev/measurements.md`).

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::Ui;
use kvero_ui::widgets::grid::{Align, CellKind, Grid, GridSource};
use kvero_ui::window::{App, Context, Event, Offscreen};
use std::fmt::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ROWS: u64 = 100_000;
const COLS: usize = 30;
const W: u32 = 2560;
const H: u32 = 1440;

/// Cells made up from their position, the way a typical table reads: ids, codes, names,
/// amounts, dates, some NULLs, a few longer texts, a little non-ASCII.
struct Synthetic {
    names: Vec<String>,
}

const FIRST: [&str; 12] = ["Anna", "Ben", "Clara", "David", "Emma", "Felix", "Greta", "Hugo", "Ida", "Jonas", "Käthe", "Lukas"];
const LAST: [&str; 10] = ["Schmidt", "Meyer", "Weber", "Wagner", "Becker", "Schulz", "Hoffmann", "Koch", "Richter", "Müller"];
const WORDS: [&str; 16] = [
    "order", "shipped", "pending", "customer", "invoice", "returned", "warehouse", "priority", "standard", "express", "paid", "open", "closed", "north",
    "south", "review",
];

impl Synthetic {
    fn new() -> Synthetic {
        Synthetic {
            names: (0..COLS)
                .map(|c| format!("{}_{c}", ["id", "code", "name", "amount", "created_at", "qty", "status", "comment", "deleted_at", "ref"][c % 10]))
                .collect(),
        }
    }
}

fn mix(row: u64, col: usize) -> u64 {
    let mut x = row.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (col as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

impl GridSource for Synthetic {
    fn row_count(&self) -> u64 {
        ROWS
    }

    fn column_count(&self) -> usize {
        COLS
    }

    fn column_name(&self, col: usize) -> &str {
        &self.names[col]
    }

    fn column_align(&self, col: usize) -> Align {
        if matches!(col % 10, 0 | 3 | 5) { Align::Right } else { Align::Left }
    }

    fn cell(&self, row: u64, col: usize, out: &mut String) -> CellKind {
        let h = mix(row, col);
        match col % 10 {
            0 => {
                let _ = write!(out, "{}", row + 1 + col as u64 * 1_000_000);
                CellKind::Number
            }
            1 => {
                let _ = write!(out, "{:08X}-{:04X}", h as u32, (h >> 32) as u16);
                CellKind::Text
            }
            2 => {
                let _ = write!(out, "{} {}", FIRST[(h % 12) as usize], LAST[((h >> 8) % 10) as usize]);
                CellKind::Text
            }
            3 => {
                let _ = write!(out, "{}.{:02}", h % 1_000_000, (h >> 20) % 100);
                CellKind::Number
            }
            4 => {
                let _ = write!(out, "2026-{:02}-{:02} {:02}:{:02}:{:02}", h % 12 + 1, (h >> 4) % 28 + 1, (h >> 9) % 24, (h >> 14) % 60, (h >> 20) % 60);
                CellKind::Text
            }
            5 => {
                let _ = write!(out, "{}", h % 1000);
                CellKind::Number
            }
            6 => {
                out.push_str(WORDS[(h % 16) as usize]);
                CellKind::Text
            }
            7 => {
                for k in 0..(4 + h % 12) {
                    if k > 0 {
                        out.push(' ');
                    }
                    out.push_str(WORDS[((h >> (k * 4)) % 16) as usize]);
                }
                CellKind::Text
            }
            8 => {
                if !h.is_multiple_of(4) {
                    return CellKind::Null;
                }
                let _ = write!(out, "2026-{:02}-{:02}", h % 12 + 1, (h >> 4) % 28 + 1);
                CellKind::Text
            }
            _ => {
                let _ = write!(out, "R-{:06}", h % 1_000_000);
                CellKind::Text
            }
        }
    }
}

/// The window: the grid filling it, drawn without glides (each scroll step is measured where it
/// lands).
struct View {
    grid: Grid,
    text: Text,
    theme: Theme,
    src: Synthetic,
    rect: Rect,
    scale: f32,
}

impl App for View {
    type Msg = ();

    fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.text.set_px(14.0 * scale);
    }

    fn resize(&mut self, w: u32, h: u32) {
        self.rect = Rect::new(0, 0, w as i32, h as i32);
    }

    fn draw(&mut self, c: &mut Canvas) {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: self.scale, now: Instant::now(), glide: false };
        self.grid.draw(c, &mut ui, self.rect, &self.src);
    }

    fn event(&mut self, _: &mut Context, _: Event) -> bool {
        false
    }

    fn message(&mut self, _: &mut Context, _: ()) -> bool {
        false
    }
}

fn mb(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "?".into(), |b| format!("{:.1} MB", b as f64 / 1e6))
}

/// Median, 95th percentile and worst of `times`, in ms.
fn stats(times: &mut [Duration]) -> String {
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let p = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
    format!("median {:.2} ms, p95 {:.2} ms, max {:.2} ms (n={})", ms(p(0.5)), ms(p(0.95)), ms(times[times.len() - 1]), times.len())
}

fn main() {
    let start = Instant::now();
    let fast = std::env::args().any(|a| a == "--fast");
    let first_only = std::env::args().any(|a| a == "--first-frame");
    let text = Text::new(14.0).expect("fonts");
    let fonts_at = start.elapsed();
    let rss_fonts = kvero_platform::memory::rss();
    let mut v = View { grid: Grid::new(), text, theme: Theme::load(), src: Synthetic::new(), rect: Rect::default(), scale: 1.0 };
    v.grid.set_ascii_fast_path(fast);
    let mut off = Offscreen::new(W, H, 1.0);
    off.start(&mut v);
    off.frame(&mut v, Instant::now());
    let first = start.elapsed();
    if first_only {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        println!("first_frame_wall_ns {wall}");
        println!("main_to_first_frame_ms {:.2}", first.as_secs_f64() * 1e3);
        return;
    }
    let rss_first = kvero_platform::memory::rss();
    println!("mode: {}", if fast { "ASCII fast path + run cache" } else { "cosmic-text for every cell + run cache" });
    println!("main() to fonts resolved: {:.2} ms", fonts_at.as_secs_f64() * 1e3);
    println!("main() to first frame: {:.2} ms", first.as_secs_f64() * 1e3);
    println!("RSS with fonts loaded, before the frame buffer: {}", mb(rss_fonts));
    println!("RSS after first frame (with the {:.1} MB offscreen frame buffer): {}", (W * H * 4) as f64 / 1e6, mb(rss_first));
    let row_h = v.grid.row_height() as i64;
    println!("row height {row_h} px, runs shaped for the first frame: {}", v.grid.runs_shaped());

    let time = |v: &mut View, off: &mut Offscreen<()>, f: &mut dyn FnMut(&mut View)| {
        f(v);
        let t = Instant::now();
        off.frame(v, t);
        t.elapsed()
    };

    // A full redraw with every run kept (nothing changed but, say, the hover).
    let mut warm: Vec<Duration> = (0..60).map(|_| time(&mut v, &mut off, &mut |_| {})).collect();
    println!("full redraw, runs kept: {}", stats(&mut warm));
    // A full redraw shaping every visible cell (a new result, a font size change).
    let mut cold: Vec<Duration> = (0..20).map(|_| time(&mut v, &mut off, &mut |v| v.grid.forget_runs())).collect();
    println!("full redraw, every cell shaped: {}", stats(&mut cold));
    let shown_before = v.grid.runs_shaped();
    // Scrolling by one row.
    let mut y = 10_000 * row_h;
    let mut one: Vec<Duration> = (0..300)
        .map(|_| {
            y += row_h;
            time(&mut v, &mut off, &mut |v| v.grid.scroll_to(0, y))
        })
        .collect();
    println!("scroll one row: {}", stats(&mut one));
    // Scrolling by a page.
    let page = (H as i64 - 60) / row_h * row_h;
    let mut y = 20_000 * row_h;
    let mut pages: Vec<Duration> = (0..200)
        .map(|_| {
            y += page;
            time(&mut v, &mut off, &mut |v| v.grid.scroll_to(0, y))
        })
        .collect();
    println!("scroll one page: {}", stats(&mut pages));
    // Sideways by a column's width or so.
    let mut x = 0;
    let mut side: Vec<Duration> = (0..60)
        .map(|_| {
            x = (x + 120) % 3000;
            time(&mut v, &mut off, &mut |v| v.grid.scroll_to(x, y))
        })
        .collect();
    println!("scroll sideways 120 px: {}", stats(&mut side));
    println!("runs shaped while scrolling: {}", v.grid.runs_shaped() - shown_before);

    // Through the whole result, page by page.
    let t = Instant::now();
    let mut y = 0;
    let mut frames = 0;
    while y < ROWS as i64 * row_h {
        v.grid.scroll_to(0, y);
        off.frame(&mut v, Instant::now());
        y += page;
        frames += 1;
    }
    println!("whole result paged through: {frames} frames in {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
    println!("RSS after scrolling through: {}", mb(kvero_platform::memory::rss()));
    println!("runs kept: {}, glyphs cached: {}, font faces loaded: {}", v.grid.runs_kept(), v.text.glyphs_cached(), v.text.faces_loaded());
    kvero_platform::memory::trim();
    println!("RSS after malloc_trim: {}", mb(kvero_platform::memory::rss()));
}
