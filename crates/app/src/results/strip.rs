//! The strip over a tab's results ([`ResultTabs`]): a sub-tab per result set, then Messages, and
//! at its right the controls of the result that shows (charts plan 1.1): the switch between the
//! grid, the chart and both, the chart's kind and stacking, its log scale for y, its zoom with
//! Reset (and on a tab with a time range, running the query again for it), copying its picture,
//! maximizing the results pane and the chart's menu. Every control does what a key or the
//! chart's menu does too; the strip only makes them visible, so the chart can be found and its
//! state read.
//!
//! The controls are pills of one look, which the selection strip under the chart and the empty
//! chart's buttons use too ([`draw_pill`]): a box with an icon, a label, a key and a chevron
//! where it opens a menu, plain, quiet, lit while on, or filled for what runs.

use kvero_core::result::chart::{Kind, Stacking};
use kvero_ui::canvas::{Canvas, Rect, blend};
use kvero_ui::icons::{self, Dir, Icon};
use kvero_ui::metrics::{ACCENT_LINE, CONTROL_RADIUS, PANE_PAD};
use kvero_ui::text::Face;
use kvero_ui::theme::Swatch;
use kvero_ui::widgets::buttons::control_box;
use kvero_ui::widgets::{Ui, chip, chip_width};

use super::{Messages, ResultView, StaleResult, View};
use crate::layout::ChartPane;

/// The sub-tab strip over the results: one per result set, then "Messages"; at its right the
/// controls of the result that shows ([`Controls`]).
#[derive(Default)]
pub struct ResultTabs {
    /// Each label's rect and view, as of the last draw.
    hits: Vec<(Rect, View)>,
    /// The controls at the right, as of the last draw.
    pub controls: Controls,
}

impl ResultTabs {
    /// Draws the strip: a tab per result set and Messages, on the `alt` surface between two
    /// lines. The active tab's name is bold over an underline, in the accent while the results
    /// have the keyboard and quiet otherwise; counts are small monospace, and Messages with
    /// errors counts them on a red chip.
    /// A result kept from the run before (`stale`) comes first, dimmed: its tab is there to go
    /// back to it from the messages while the run is under way. The `controls` take the right
    /// of the strip, as much of it as the tabs leave them.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        c: &mut Canvas,
        ui: &mut Ui,
        r: Rect,
        stale: Option<&StaleResult>,
        results: &[ResultView],
        messages: &Messages,
        view: View,
        focused: bool,
        controls: &StripControls,
    ) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.alt);
        c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
        c.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        self.hits.clear();
        let mut x = r.x + ui.px(STRIP_PAD);
        let pad = ui.px(PANE_PAD);
        let gap = ui.px(COUNT_GAP);
        // Name, the count after it, the view, whether the count is of errors, and whether the
        // tab is of the stale result.
        let shown = stale.map(|s| (s.name(), s.rows_label(), View::Stale, true));
        let live = results.iter().enumerate().map(|(i, rv)| (rv.name.as_str(), rv.rows_label(), View::Result(i), false));
        let mut labels: Vec<(String, String, View, bool, bool)> = Vec::new();
        for (name, count, v, dim) in shown.into_iter().chain(live) {
            labels.push((ui.text.fit_middle(name, Face::Small, ui.px(NAME_MAX)).into_owned(), count, v, false, dim));
        }
        let errors = messages.errors();
        let count = if errors > 0 {
            errors.to_string()
        } else if messages.lines.is_empty() {
            String::new()
        } else {
            messages.lines.len().to_string()
        };
        labels.push(("Messages".to_string(), count, View::Messages, errors > 0, false));
        let inner = Rect::new(r.x, r.y + 1, r.w, r.h - 2);
        // The tabs' widths first: the controls take what they leave.
        let widths: Vec<(i32, i32)> = labels
            .iter()
            .map(|(name, count, v, bad, _)| {
                let face = if *v == view { Face::SmallBold } else { Face::Small };
                let nw = ui.text.measure(name, face).ceil() as i32;
                let cw = match (count.is_empty(), *bad) {
                    (true, _) => 0,
                    (false, false) => gap + ui.text.measure(count, Face::MonoTiny).ceil() as i32,
                    (false, true) => gap + chip_width(ui, count, Face::MonoTiny),
                };
                (nw, cw)
            })
            .collect();
        let tabs_w: i32 = widths.iter().map(|(nw, cw)| nw + cw + 2 * pad).sum();
        let edge = ui.px(STRIP_PAD);
        let controls_r = Rect::new(r.x, inner.y, r.w - edge, inner.h);
        // Many tabs leave the controls two fifths of the strip at least: the tabs scroll out of
        // sight at their end before the switch does.
        let room = (r.w - 2 * edge - tabs_w - ui.px(CONTROLS_GAP)).max(r.w * 2 / 5);
        let used = self.controls.draw(c, ui, controls_r, room, controls, t.alt);
        let tabs_end = if used > 0 { controls_r.right() - used - ui.px(CONTROLS_GAP) } else { r.right() };
        c.narrow_clip(Rect::new(r.x, r.y, tabs_end - r.x, r.h));
        for ((name, count, v, bad, dim), (nw, cw)) in labels.into_iter().zip(widths) {
            let active = v == view;
            let face = if active { Face::SmallBold } else { Face::Small };
            let w = nw + cw + 2 * pad;
            let tr = Rect::new(x, inner.y, w, inner.h);
            if active {
                let line = Rect::new(tr.x, tr.bottom() - ui.px(ACCENT_LINE), tr.w, ui.px(ACCENT_LINE));
                c.fill(
                    line,
                    if dim {
                        t.fg_faint
                    } else if focused {
                        t.accent
                    } else {
                        t.fg_muted
                    },
                );
            }
            let fg = if dim {
                t.fg_faint
            } else if active {
                t.fg
            } else {
                t.fg_muted
            };
            ui.text.draw(c, (x + pad, ui.text_y(tr, face)), &name, face, fg, nw + 1);
            let cx = x + pad + nw + gap;
            if bad {
                chip(c, ui, tr, cx, &count, Face::MonoTiny, Swatch { fill: t.error_chip, fg: t.error });
            } else if !count.is_empty() {
                ui.text.draw(c, (cx, ui.text_y(tr, Face::MonoTiny)), &count, Face::MonoTiny, t.fg_faint, cw);
            }
            self.hits.push((tr, v));
            x += w;
            if x > tabs_end {
                break;
            }
        }
        c.set_clip(was);
    }

    /// The view under (x, y).
    pub fn hit(&self, x: f64, y: f64) -> Option<View> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, v)| *v)
    }
}

/// The longest a result's name gets on its sub-tab, in logical pixels; longer ones are cut in
/// the middle.
const NAME_MAX: f32 = 180.0;

/// Where the strip's first sub-tab starts, and the room between a sub-tab's name and its
/// count, logical.
const STRIP_PAD: f32 = 4.0;
const COUNT_GAP: f32 = 6.0;
/// The least room between the last sub-tab and the controls, logical.
const CONTROLS_GAP: f32 = 12.0;

/// What the strip's controls show for the result that shows: built by the app's state for each
/// frame, as it knows the tab and the window around the result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StripControls {
    /// How the result shows (the switch), None where no result shows (the messages, the result
    /// of the run before).
    pub pane: Option<ChartPane>,
    /// The chart's controls, while the chart shows.
    pub chart: Option<ChartControls>,
    /// The results pane takes the editor's room.
    pub maximized: bool,
}

/// The chart's part of the strip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartControls {
    /// The kind drawn (or picked, while none is drawn).
    pub kind: Option<Kind>,
    /// The stacking, for a kind that stacks.
    pub stacking: Option<Stacking>,
    /// Whether y is on a log scale; None where the chart has no y axis to put on one (a pie,
    /// or nothing drawn yet).
    pub log_y: Option<bool>,
    /// One panel per series; None while the chart cannot draw them, which hides the chip.
    pub panels: Option<bool>,
    /// The range zoomed into ("3 Dec · 08:00–16:00"), while zoomed.
    pub zoom: Option<String>,
    /// The zoom can become the tab's time range, the query running again over it (Azure
    /// Monitor Logs, by the rules of Alt+Enter).
    pub run_zoomed: bool,
    /// There is a picture to copy.
    pub picture: bool,
    /// The fields drawn, for the Setup pill ("n by ts · host"); None before a chart is drawn.
    pub fields: Option<String>,
}

/// What a press on a control of the strip does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripHit {
    /// Grid, Chart or Split.
    View(ChartPane),
    /// The kind pill: the menu of kinds.
    Kind,
    /// The stacking pill: the menu of stackings.
    Stacking,
    LogY,
    Panels,
    /// The chart setup: its columns.
    Setup,
    /// The zoom's pill: the whole range again.
    Zoom,
    /// Run query for this range (Alt+Enter).
    RunZoomed,
    /// Copy the picture (Ctrl+Alt+C).
    Picture,
    /// Maximize the results pane, or show the editor again.
    Maximize,
    /// The chart's menu (Shift+F4).
    More,
}

/// How a pill looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A box on the field colour, as a secondary button.
    Plain,
    /// No box until the pointer is over it: icons and chips that are off.
    Quiet,
    /// Lit in the accent: a chip that is on, the zoom.
    On,
    /// Filled with the accent: what runs or leads (Run query for this range, Open row).
    Filled,
    /// Greyed: it does nothing now.
    Off,
}

/// A pill: an icon, a label, a key after it and a chevron when it opens a menu.
#[derive(Clone, Copy, Debug)]
pub struct Pill<'a> {
    pub icon: Option<Icon>,
    pub label: &'a str,
    pub key: Option<&'a str>,
    pub menu: bool,
    pub look: Look,
}

impl<'a> Pill<'a> {
    pub fn new(label: &'a str, look: Look) -> Pill<'a> {
        Pill { icon: None, label, key: None, menu: false, look }
    }

    pub fn icon(self, icon: Icon) -> Pill<'a> {
        Pill { icon: Some(icon), ..self }
    }

    pub fn key(self, key: &'a str) -> Pill<'a> {
        Pill { key: Some(key), ..self }
    }

    pub fn menu(self) -> Pill<'a> {
        Pill { menu: true, ..self }
    }

    fn face(&self) -> Face {
        if self.look == Look::Filled { Face::SmallBold } else { Face::Small }
    }
}

/// Logical sizes of a pill: the room at its ends, between its parts, its chevron, and how much
/// taller than its text it is.
const PILL_PAD: f32 = 8.0;
const PILL_GAP: f32 = 6.0;
const CHEVRON: f32 = 7.0;
const PILL_PAD_Y: f32 = 4.0;

/// The alpha of the accent over a lit pill, and of its edge.
const ON_FILL: u32 = 0x2a;
const ON_EDGE: u32 = 0x80;

/// A pill's height: its text and some room, within `room` (the strip's height).
pub fn pill_height(ui: &Ui, room: i32) -> i32 {
    (ui.line_h(Face::Small) + ui.px(2.0 * PILL_PAD_Y)).min(room)
}

/// A pill's width.
pub fn pill_width(ui: &mut Ui, p: &Pill) -> i32 {
    let mut parts = Vec::new();
    if p.icon.is_some() {
        parts.push(icons::side(ui));
    }
    if !p.label.is_empty() {
        parts.push(ui.text.measure(p.label, p.face()).ceil() as i32);
    }
    if let Some(k) = p.key {
        parts.push(ui.text.measure(k, Face::MonoTiny).ceil() as i32);
    }
    if p.menu {
        parts.push(ui.px(CHEVRON));
    }
    let gaps = parts.len().saturating_sub(1) as i32 * ui.px(PILL_GAP);
    // An icon alone is a square.
    let pad = if p.label.is_empty() && p.key.is_none() && !p.menu { ui.px(PILL_PAD_Y) + ui.px(1.0) } else { ui.px(PILL_PAD) };
    parts.iter().sum::<i32>() + gaps + 2 * pad
}

/// Draws pill `p` filling `r`, on `surface`, lit when `hovered`.
pub fn draw_pill(c: &mut Canvas, ui: &mut Ui, r: Rect, p: &Pill, hovered: bool, surface: u32) {
    let t = ui.theme;
    let rad = CONTROL_RADIUS * ui.scale;
    let (fg, icon_fg, key_fg) = match p.look {
        Look::Plain => {
            control_box(c, ui, r, t.line_strong, if hovered { t.hover } else { t.field });
            (t.fg, t.fg_muted, t.fg_faint)
        }
        Look::Quiet => {
            if hovered {
                c.round_rect(r, rad, t.hover);
            }
            (if hovered { t.fg } else { t.fg_muted }, if hovered { t.fg } else { t.fg_muted }, t.fg_faint)
        }
        Look::On => {
            c.round_rect(r, rad, blend(surface, t.accent, ON_EDGE));
            let inner = if hovered { t.hover } else { surface };
            c.round_rect(r.inset(1, 1), rad - 1.0, blend(inner, t.accent, ON_FILL));
            (t.accent_text, t.accent_text, t.accent_text)
        }
        Look::Filled => {
            c.round_rect(r, rad, if hovered { t.hover_of(t.accent) } else { t.accent });
            let faded = blend(t.accent, t.on_accent, 0xb0);
            (t.on_accent, t.on_accent, faded)
        }
        Look::Off => (t.fg_faint, t.fg_faint, t.fg_faint),
    };
    let was = c.narrow_clip(r);
    let face = p.face();
    let only_icon = p.label.is_empty() && p.key.is_none() && !p.menu;
    let mut x = r.x + if only_icon { (r.w - icons::side(ui)) / 2 } else { ui.px(PILL_PAD) };
    let gap = ui.px(PILL_GAP);
    if let Some(icon) = p.icon {
        x = icons::draw_in(c, ui, icon, r, x, icon_fg) + gap;
    }
    if !p.label.is_empty() {
        let w = ui.text.measure(p.label, face).ceil() as i32;
        ui.text.draw(c, (x, ui.text_y(r, face)), p.label, face, fg, r.right() - x);
        x += w + gap;
    }
    if let Some(k) = p.key {
        let w = ui.text.measure(k, Face::MonoTiny).ceil() as i32;
        ui.text.draw(c, (x, ui.text_y(r, Face::MonoTiny)), k, Face::MonoTiny, key_fg, r.right() - x);
        x += w + gap;
    }
    if p.menu {
        let s = ui.px(CHEVRON);
        icons::draw_sized(c, ui, Icon::Chevron(Dir::Down), Rect::new(x, r.y, s, r.h), CHEVRON * 0.6, icon_fg);
    }
    c.set_clip(was);
}

/// The switch of Grid, Chart and Split: three segments in one box, the one that shows lit.
fn switch_labels() -> [(ChartPane, &'static str); 3] {
    [(ChartPane::None, "Grid"), (ChartPane::Alone, "Chart"), (ChartPane::Split, "Split")]
}

/// The room at a segment's ends.
const SEGMENT_PAD: f32 = 9.0;

/// The widths of the switch's segments.
fn switch_widths(ui: &mut Ui) -> [i32; 3] {
    switch_labels().map(|(_, l)| ui.text.measure(l, Face::Small).ceil() as i32 + 2 * ui.px(SEGMENT_PAD))
}

/// The room between two controls, and either side of a separator.
const CONTROL_GAP: f32 = 4.0;
const SEPARATOR_GAP: f32 = 5.0;

/// One thing the strip lays out: a control, or a separator between groups.
#[derive(Clone, Debug)]
enum Item {
    Switch(ChartPane),
    Pill { hit: StripHit, label: String, icon: Option<Icon>, key: Option<&'static str>, menu: bool, look: Look, tip: String },
    Separator,
}

/// The controls as they lay out: what each is and its width.
fn items(c: &StripControls) -> Vec<Item> {
    let mut out = Vec::new();
    let pill = |hit, label: &str, look, tip: &str| Item::Pill { hit, label: label.to_string(), icon: None, key: None, menu: false, look, tip: tip.to_string() };
    // The zoom first, at the left: the strip lays out from the right, so the controls that are
    // always there keep their places as the zoom comes and goes.
    if let Some(ch) = &c.chart {
        if let Some(z) = &ch.zoom {
            out.push(Item::Pill {
                hit: StripHit::Zoom,
                label: format!("{z}  Reset ✕"),
                icon: None,
                key: None,
                menu: false,
                look: Look::On,
                tip: "Zoomed in: Reset shows the whole range, Alt+Left steps back".into(),
            });
        }
        if ch.run_zoomed {
            out.push(Item::Pill {
                hit: StripHit::RunZoomed,
                label: "Run query for this range".into(),
                icon: None,
                key: Some("Alt+Enter"),
                menu: false,
                look: Look::Filled,
                tip: "The zoomed range becomes the tab's time range, and the block runs again over it".into(),
            });
        }
        out.push(Item::Separator);
    }
    if let Some(pane) = c.pane {
        out.push(Item::Switch(pane));
        out.push(Item::Separator);
    }
    if let Some(ch) = &c.chart {
        let (label, icon) = match ch.kind {
            Some(k) => (kind_label(k), Some(kind_icon(k))),
            None => ("Chart kind", None),
        };
        out.push(Item::Pill {
            hit: StripHit::Kind,
            label: label.into(),
            icon,
            key: None,
            menu: true,
            look: Look::Plain,
            tip: "The kind of chart: Shift+F4 has them too".into(),
        });
        if let Some(s) = ch.stacking {
            let look = if s == Stacking::Unstacked { Look::Plain } else { Look::On };
            out.push(Item::Pill {
                hit: StripHit::Stacking,
                label: stacking_label(s).into(),
                icon: None,
                key: None,
                menu: true,
                look,
                tip: "How the series stand on each other".into(),
            });
        }
        out.push(Item::Pill {
            hit: StripHit::Setup,
            label: ch.fields.clone().unwrap_or_else(|| "Setup".into()),
            icon: None,
            key: None,
            menu: true,
            look: Look::Plain,
            tip: "Chart setup: x, the values, the series".into(),
        });
        // A chart without a y axis (a pie, nothing drawn) has no log scale to offer.
        if let Some(on) = ch.log_y {
            out.push(pill(StripHit::LogY, "Log y", if on { Look::On } else { Look::Quiet }, "The values on a log scale"));
        }
        if let Some(on) = ch.panels {
            out.push(pill(StripHit::Panels, "Panels", if on { Look::On } else { Look::Quiet }, "One panel per series"));
        }
        out.push(Item::Separator);
        let look = if ch.picture { Look::Quiet } else { Look::Off };
        out.push(Item::Pill {
            hit: StripHit::Picture,
            label: String::new(),
            icon: Some(Icon::Picture),
            key: None,
            menu: false,
            look,
            tip: "Copy the picture · Ctrl+Alt+C".into(),
        });
    }
    let (look, tip) = if c.maximized { (Look::On, "Show the editor again") } else { (Look::Quiet, "Maximize the results pane") };
    out.push(Item::Pill { hit: StripHit::Maximize, label: String::new(), icon: Some(Icon::Maximize), key: None, menu: false, look, tip: tip.into() });
    if c.chart.is_some() {
        out.push(Item::Pill {
            hit: StripHit::More,
            label: String::new(),
            icon: Some(Icon::More),
            key: None,
            menu: false,
            look: Look::Quiet,
            tip: "The chart's menu · a right click on the chart".into(),
        });
    }
    tidy(out)
}

/// `items` without a separator at either end, nor two in a row.
fn tidy(out: Vec<Item>) -> Vec<Item> {
    let mut tidy: Vec<Item> = Vec::new();
    for it in out {
        if matches!(it, Item::Separator) && (tidy.is_empty() || matches!(tidy.last(), Some(Item::Separator))) {
            continue;
        }
        tidy.push(it);
    }
    while matches!(tidy.last(), Some(Item::Separator)) {
        tidy.pop();
    }
    tidy
}

/// Which controls go first when the strip is too narrow for all of them: the least needed
/// first. Their keys and the chart's menu still do what they did.
const DROP_ORDER: [StripHit; 9] = [
    StripHit::Panels,
    StripHit::Setup,
    StripHit::LogY,
    StripHit::Stacking,
    StripHit::Picture,
    StripHit::Zoom,
    StripHit::RunZoomed,
    StripHit::Kind,
    StripHit::Maximize,
];

/// The strip's controls as last drawn: each with its rect and what it says when the pointer
/// rests on it, and the one under the pointer.
#[derive(Clone, Debug, Default)]
pub struct Controls {
    hits: Vec<(Rect, StripHit, String)>,
    hover: Option<StripHit>,
}

impl Controls {
    /// The control under (x, y).
    pub fn hit(&self, x: f64, y: f64) -> Option<StripHit> {
        self.hits.iter().find(|(r, _, _)| r.contains(x, y)).map(|(_, h, _)| *h)
    }

    /// Where control `hit` was drawn, if it was.
    pub fn rect(&self, hit: StripHit) -> Option<Rect> {
        self.hits.iter().find(|(_, h, _)| *h == hit).map(|(r, _, _)| *r)
    }

    /// What the control under (x, y) says when the pointer rests on it.
    pub fn tip(&self, x: f64, y: f64) -> Option<String> {
        self.hits.iter().find(|(r, _, _)| r.contains(x, y)).map(|(_, _, t)| t.clone()).filter(|t| !t.is_empty())
    }

    /// The pointer moved to (x, y): the control under it is lit. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// The width the controls want, the most of `room`; and draws them right-aligned in `r`
    /// on the strip's `surface`, dropping the least needed while they do not fit in `room`.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, room: i32, controls: &StripControls, surface: u32) -> i32 {
        self.hits.clear();
        let mut items = items(controls);
        let widths = |ui: &mut Ui, items: &[Item]| -> Vec<i32> { items.iter().map(|it| item_width(ui, it)).collect() };
        let total = |ui: &mut Ui, items: &[Item]| -> i32 {
            let w = widths(ui, items);
            w.iter().sum::<i32>() + ui.px(CONTROL_GAP) * (w.len() as i32 - 1).max(0)
        };
        let mut drop = DROP_ORDER.iter();
        while total(ui, &items) > room {
            let Some(next) = drop.next() else {
                items.clear();
                break;
            };
            items.retain(|it| !matches!(it, Item::Pill { hit, .. } if hit == next));
            items = tidy(items);
        }
        if items.is_empty() {
            return 0;
        }
        let w = total(ui, &items);
        let h = pill_height(ui, r.h - 2);
        let y = r.y + (r.h - h) / 2;
        let mut x = r.right() - w;
        let start = x;
        let gap = ui.px(CONTROL_GAP);
        for (it, iw) in items.iter().zip(widths(ui, &items)) {
            match it {
                Item::Switch(pane) => self.draw_switch(c, ui, Rect::new(x, y, iw, h), *pane),
                Item::Pill { hit, label, icon, key, menu, look, tip } => {
                    let p = Pill { icon: *icon, label, key: *key, menu: *menu, look: *look };
                    let pr = Rect::new(x, y, iw, h);
                    let hovered = self.hover == Some(*hit) && *look != Look::Off;
                    draw_pill(c, ui, pr, &p, hovered, surface);
                    self.hits.push((pr, *hit, tip.clone()));
                }
                Item::Separator => {
                    let sh = ui.line_h(Face::Small);
                    c.fill(Rect::new(x + iw / 2, r.y + (r.h - sh) / 2, 1, sh), ui.theme.line_strong);
                }
            }
            x += iw + gap;
        }
        r.right() - start
    }

    /// The switch, with `pane` lit.
    fn draw_switch(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, pane: ChartPane) {
        let t = ui.theme;
        control_box(c, ui, r, t.line_strong, t.field);
        let mut x = r.x;
        for ((p, label), w) in switch_labels().into_iter().zip(switch_widths(ui)) {
            let seg = Rect::new(x, r.y, w, r.h);
            let hit = StripHit::View(p);
            let lit = p == pane;
            if lit || self.hover == Some(hit) {
                let inner = Rect::new(seg.x + 1, seg.y + 1, seg.w - 2, seg.h - 2);
                c.round_rect(inner, CONTROL_RADIUS * ui.scale - 1.0, if lit { t.sel_blur } else { t.hover });
            }
            if x > r.x {
                c.fill(Rect::new(x, r.y + 1, 1, r.h - 2), t.line_strong);
            }
            let lw = ui.text.measure(label, Face::Small).ceil() as i32;
            ui.text.draw(c, (seg.x + (seg.w - lw) / 2, ui.text_y(seg, Face::Small)), label, Face::Small, if lit { t.fg } else { t.fg_muted }, seg.w);
            let tip = match p {
                ChartPane::None => "The result as a grid · F4",
                ChartPane::Alone => "The result as a chart · F4",
                ChartPane::Split => "The chart over the grid",
            };
            self.hits.push((seg, hit, tip.to_string()));
            x += w;
        }
    }
}

/// An item's width.
fn item_width(ui: &mut Ui, it: &Item) -> i32 {
    match it {
        Item::Switch(_) => switch_widths(ui).iter().sum(),
        Item::Pill { label, icon, key, menu, look, .. } => pill_width(ui, &Pill { icon: *icon, label, key: *key, menu: *menu, look: *look }),
        Item::Separator => ui.px(2.0 * (SEPARATOR_GAP - CONTROL_GAP)) + 1,
    }
}

/// A kind's name, as the strip, its menu and the chart's menu say it.
pub fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Time => "Time chart",
        Kind::Line => "Line chart",
        Kind::Area => "Area chart",
        Kind::Column => "Column chart",
        Kind::Bar => "Bar chart",
        Kind::Scatter => "Scatter chart",
        Kind::Pie => "Pie chart",
        Kind::Table => "Table",
    }
}

/// A kind's icon.
pub fn kind_icon(kind: Kind) -> Icon {
    match kind {
        Kind::Time => Icon::ChartTime,
        Kind::Line => Icon::ChartLine,
        Kind::Area => Icon::ChartArea,
        Kind::Column => Icon::ChartColumn,
        Kind::Bar => Icon::ChartBar,
        Kind::Scatter => Icon::ChartScatter,
        Kind::Pie => Icon::ChartPie,
        Kind::Table => Icon::Table,
    }
}

/// A stacking's name.
pub fn stacking_label(stacking: Stacking) -> &'static str {
    match stacking {
        Stacking::Unstacked => "Unstacked",
        Stacking::Stacked => "Stacked",
        Stacking::Stacked100 => "Stacked to 100%",
    }
}
