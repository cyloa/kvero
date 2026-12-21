use super::axis::*;
use super::data::crossing;
use super::layout::Ring;
use super::pick::nearest;
use super::*;
use crate::text::Text;
use crate::widgets::MemoryHost;
use crate::widgets::chart::layout;
use crate::widgets::{Input, Reply};
use crate::window::{ModifiersState, MouseButton, NamedKey};
use std::time::Instant;

mod choose;
mod legend;
mod load;
mod pick;
mod picture;
mod snapshots;
mod time;
mod values;
mod zoom;

/// Numbers that look random and are the same every run.
pub(super) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// In 0..1.
    pub fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A random walk of `n` points from x = `x0` in steps of `dx`, starting at `y0`.
pub(super) fn walk(label: &str, n: usize, x0: f64, dx: f64, y0: f64, seed: u64) -> SeriesData {
    let mut rng = Rng::new(seed);
    let mut y = y0;
    let mut s = SeriesData { label: label.into(), xs: Vec::with_capacity(n), ys: Vec::with_capacity(n) };
    for k in 0..n {
        y += (rng.next() - 0.5) * y0.abs().max(1.0) * 0.08;
        s.xs.push(x0 + k as f64 * dx);
        s.ys.push(y);
    }
    s
}

/// A chart with its text, theme and canvas, drawn offscreen.
pub(super) struct Rig {
    pub chart: Chart,
    pub text: Text,
    pub theme: Theme,
    pub buf: Vec<u32>,
    pub w: i32,
    pub h: i32,
    pub host: MemoryHost,
}

impl Rig {
    pub fn new(data: ChartData, w: i32, h: i32) -> Option<Rig> {
        let text = Text::for_test(14.0)?;
        let mut chart = Chart::new();
        chart.set_data(data);
        let mut rig = Rig { chart, text, theme: Theme::default(), buf: vec![0; (w * h) as usize], w, h, host: MemoryHost::default() };
        rig.draw();
        Some(rig)
    }

    pub fn draw(&mut self) {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        let mut c = Canvas::new(&mut self.buf, self.w, self.h);
        self.chart.draw(&mut c, &mut ui, Rect::new(0, 0, self.w, self.h));
    }

    pub fn send(&mut self, input: Input) -> Reply<ChartAction> {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: 1.0, now: Instant::now(), glide: false };
        self.chart.handle(&mut ui, &mut self.host, &input)
    }

    pub fn key(&mut self, k: NamedKey) -> Reply<ChartAction> {
        self.send(Input::named(k, ModifiersState::empty()))
    }

    /// Where point `p` (sorted) is drawn, in window pixels.
    pub fn at(&self, p: Pt) -> (f64, f64) {
        let (x, y) = self.chart.point_px(p).expect("drawn");
        (x + self.chart.rect.x as f64, y + self.chart.rect.y as f64)
    }

    /// How many pixels are `color`.
    pub fn count(&self, color: u32) -> usize {
        self.buf.iter().filter(|&&p| p == color).count()
    }
}

/// The plot's pixel columns, its ends left out, that hold a pixel of `color`.
fn columns_with(rig: &Rig, color: u32) -> usize {
    let p = rig.chart.layout.plot;
    (p.x + 2..p.right() - 2).filter(|&x| (p.y..p.bottom()).any(|y| rig.buf[(y * rig.w + x) as usize] == color)).count()
}

/// A press at (x, y) with `clicks` and `mods`, then its release there.
fn click(rig: &mut Rig, (x, y): (f64, f64), clicks: u8, mods: ModifiersState) -> Reply<ChartAction> {
    let r = rig.send(Input::Press { x, y, button: MouseButton::Left, clicks, mods });
    rig.send(Input::Release { x, y, button: MouseButton::Left });
    r
}
