//! A time chart of 500,000 points drawn offscreen at 2560x1440 and timed: the data set, the
//! first frame (layout, reduction and the kept picture), and the frames that follow the
//! pointer (a copy of the picture, the crosshair, the markers and the tooltip) against the
//! 8 ms frame budget. With ten series the pointer lands near another series nearly every
//! frame, which singles that one out: the washed picture with its marks drawn again, once
//! per series it moves to; the keys stay on one series, which costs a copy. Once as one series of 500,000 points, once as ten of 50,000; and the
//! picture drawn from every point, unreduced, for comparison. No window is opened, so the
//! compositor is not in these numbers.
//!
//! `cargo run --release -p kvero-ui --example chart_bench`

use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::chart::axis::{SECOND, ticks_of};
use kvero_ui::widgets::chart::{Chart, ChartData, SeriesData, XScale};
use kvero_ui::widgets::{Input, MemoryHost, Ui};
use kvero_ui::window::{ModifiersState, NamedKey};
use std::time::{Duration, Instant};

const W: i32 = 2560;
const H: i32 = 1440;

/// A random walk of `n` points a second apart.
fn walk(label: &str, n: usize, seed: u64) -> SeriesData {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut y = 100.0;
    let mut out = SeriesData { label: label.into(), xs: Vec::with_capacity(n), ys: Vec::with_capacity(n) };
    for k in 0..n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        y += ((s >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 8.0;
        out.xs.push((k as i64 * SECOND) as f64);
        out.ys.push(y);
    }
    out
}

struct Stats(Vec<Duration>);

impl Stats {
    fn line(&mut self, what: &str) {
        self.0.sort();
        let n = self.0.len();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!("{what:<44} median {:6.3} ms  p95 {:6.3} ms  max {:6.3} ms  ({n})", ms(self.0[n / 2]), ms(self.0[n * 95 / 100]), ms(self.0[n - 1]));
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn run(name: &str, series: Vec<SeriesData>, text: &mut Text, theme: &Theme, buf: &mut [u32]) {
    let rect = Rect::new(0, 0, W, H);
    let mut host = MemoryHost::default();
    let points: usize = series.iter().map(|s| s.xs.len()).sum();
    println!("{name}: {} series, {points} points, {W}x{H}", series.len());
    let data = ChartData { x: XScale::Time { base: ticks_of(2026, 12, 3, 0, 0, 0) }, series, title: name.into(), ..ChartData::default() };
    let mut chart = Chart::new();
    let t = Instant::now();
    chart.set_data(data.clone());
    println!("  set_data                                   {:8.2} ms", ms(t.elapsed()));
    let mut frame = |chart: &mut Chart, text: &mut Text, input: Option<Input>| -> Duration {
        let mut c = Canvas::new(buf, W, H);
        let mut ui = Ui { text, theme, scale: 1.0, now: Instant::now(), glide: false };
        let t = Instant::now();
        if let Some(i) = input {
            chart.handle(&mut ui, &mut host, &i);
        }
        chart.draw(&mut c, &mut ui, rect);
        t.elapsed()
    };
    println!("  first frame (layout, reduction, picture)   {:8.2} ms", ms(frame(&mut chart, text, None)));
    // The pointer across the plot, a new x every frame.
    let mut hover = Stats(Vec::new());
    for k in 0..400 {
        let x = 200.0 + (k * 53 % 2000) as f64;
        hover.0.push(frame(&mut chart, text, Some(Input::PointerMove { x, y: 600.0 + (k % 7) as f64 * 20.0 })));
    }
    hover.line("  hover frame (copy, crosshair, tooltip)");
    let mut keys = Stats(Vec::new());
    for k in 0..200 {
        let key = if k % 2 == 0 { NamedKey::ArrowRight } else { NamedKey::ArrowDown };
        keys.0.push(frame(&mut chart, text, Some(Input::named(key, ModifiersState::empty()))));
    }
    keys.line("  key frame (Right, Down)");
    let mut idle = Stats(Vec::new());
    for _ in 0..100 {
        idle.0.push(frame(&mut chart, text, None));
    }
    idle.line("  frame, nothing moved");
    let (pictures, reductions) = chart.work_done();
    println!("  pictures drawn {pictures}, reductions made {reductions} over {} frames", 1 + 400 + 200 + 100);
    // The same picture from every point.
    let mut full = Chart::new();
    full.set_data(data);
    full.set_reduction(false);
    println!("  first frame, every point drawn             {:8.2} ms", ms(frame(&mut full, text, None)));
}

fn main() {
    let mut text = Text::new(14.0).expect("fonts");
    let theme = Theme::default();
    let mut buf = vec![0u32; (W * H) as usize];
    run("one series", vec![walk("cpu", 500_000, 1)], &mut text, &theme, &mut buf);
    run("ten series", (0..10).map(|k| walk(&format!("host-{k}"), 50_000, 10 + k)).collect(), &mut text, &theme, &mut buf);
}
