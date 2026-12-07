//! What the chart's pane shows around the chart (charts plan 1.3 and 1.4): the selection strip
//! under the plot, which names the point picked (its series, x and value, and its row) with
//! Open row, Show alone and Filter beside it, or says how to pick one; and, where there is no
//! chart, why, with buttons that lead on (Load all rows, the kinds that would draw, Chart setup,
//! the grid) in place of a sentence that only names keys.

use kvero_core::result::chart::Kind;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{GAP, MARK_GAP, PANE_PAD, PANEL_RADIUS};
use kvero_ui::text::{Face, wrap};
use kvero_ui::widgets::{Ui, dot};

use crate::results::chart::FilterTarget;
use crate::results::strip::{Look, Pill, draw_pill, kind_label, pill_height, pill_width};

/// What a button of the pane does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneHit {
    /// Open row: what Enter does, the grid's cursor on the point's cell.
    OpenRow,
    /// Show alone (Alt+S), or every series again.
    Alone,
    /// Load all rows of a paused result.
    LoadRest,
    /// Show the grid (F4).
    Grid,
    /// Chart setup: the columns, combining and running total.
    Setup,
    /// Clear the filter that lets no row through.
    ClearFilter,
    /// Draw the result as this kind, which fits it.
    Kind(Kind),
    /// Filter the result by the point picked: its series, or its category.
    Filter,
}

/// Why the pane shows no chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Empty {
    /// The result is paused at `rows` rows; a chart draws every row.
    Paused(String),
    /// The rest of the result is loading, `rows` so far.
    Loading(String),
    /// A large result is being grouped into series.
    Grouping(String),
    /// Grouping a large result ended without a chart: its work panicked (in debug builds and
    /// tests; a release build aborts).
    NotGrouped(String),
    /// The filter lets no row through.
    NoRow,
    /// The result gives no chart of the kind asked for, why, and the kinds that would draw it
    /// (the first few that fit).
    NoChart { why: String, kinds: Vec<Kind> },
}

impl Empty {
    /// The sentence the chart widget holds as its message: what the keys and the tests read.
    pub fn message(&self) -> String {
        match self {
            Empty::Paused(rows) => format!("Paused at {rows} rows: a chart draws every row. Enter loads the rest; F4 shows the grid."),
            Empty::Loading(rows) => format!("Loading: the chart draws once every row is here ({rows} so far)."),
            Empty::Grouping(rows) => format!("Grouping {rows} rows into series…"),
            Empty::NotGrouped(rows) => format!("Could not group {rows} rows into series. F4 shows the grid."),
            Empty::NoRow => "Nothing to chart: the filter matches no row.".to_string(),
            Empty::NoChart { why, .. } => format!("{why} F4 shows the grid."),
        }
    }

    /// What the pane says, the buttons saying the rest.
    fn sentence(&self) -> String {
        match self {
            Empty::Paused(rows) => format!("Paused at {rows} rows: a chart draws every row."),
            Empty::NotGrouped(rows) => format!("Could not group {rows} rows into series."),
            Empty::NoChart { why, .. } => why.clone(),
            other => other.message(),
        }
    }

    /// The buttons under the sentence: a label, its key, and whether it is the one that leads.
    fn buttons(&self) -> Vec<(PaneHit, String, Option<&'static str>, bool)> {
        let grid = (PaneHit::Grid, "Show the grid".to_string(), Some("F4"), false);
        match self {
            Empty::Paused(_) => vec![(PaneHit::LoadRest, "Load all rows".into(), Some("Enter"), true), grid],
            Empty::Loading(_) | Empty::Grouping(_) => Vec::new(),
            Empty::NotGrouped(_) => vec![grid],
            Empty::NoRow => vec![(PaneHit::ClearFilter, "Clear the filter".into(), None, true), grid],
            Empty::NoChart { kinds, .. } => {
                let mut out: Vec<_> =
                    kinds.iter().enumerate().map(|(i, k)| (PaneHit::Kind(*k), format!("Use {}", kind_label(*k).to_lowercase()), None, i == 0)).collect();
                out.push((PaneHit::Setup, "Chart setup…".into(), None, false));
                out.push(grid);
                out
            }
        }
    }
}

/// The point picked, as the selection strip names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picked {
    /// Its colour.
    pub color: u32,
    /// Its series (or a pie's slice).
    pub series: String,
    /// Its x, as the tooltip says it.
    pub x: String,
    /// Its value, after the name of the column it comes from: `n = 202`.
    pub value: String,
    /// Its result row, counted from 1 as the grid's row numbers are; None for Other's, which
    /// stands for many.
    pub row: Option<u64>,
}

/// The pane's buttons as last drawn, and the one under the pointer.
#[derive(Clone, Debug, Default)]
pub struct Pane {
    /// The pane's rect, as last drawn.
    pub rect: Rect,
    buttons: Vec<(Rect, PaneHit)>,
    hover: Option<PaneHit>,
}

/// The selection strip: its height (logical), and the least the plot keeps over it before
/// the strip gives up its room.
const STRIP_H: f32 = 34.0;
const PLOT_LEAST: f32 = 120.0;

/// The widest a button of the selection strip gets (logical): Filter by a long value is cut.
const FILTER_MAX_W: f32 = 260.0;

/// What the selection strip says while no point is picked, in the words of `kind`'s marks.
pub fn pick_hint(kind: Option<Kind>) -> String {
    let mark = match kind {
        Some(Kind::Column) => "column",
        Some(Kind::Bar) => "bar",
        Some(Kind::Pie) => "slice",
        _ => "point",
    };
    format!("Click a {mark}, or Left and Right on the chart, to pick one: Enter opens its row.")
}

/// The empty state's card: its widest, the room inside it, and between its sentence and its
/// buttons.
const CARD_MAX_W: f32 = 520.0;
const CARD_PAD: f32 = 18.0;
const CARD_GAP: f32 = 12.0;

impl Pane {
    /// The button under (x, y).
    pub fn hit(&self, x: f64, y: f64) -> Option<PaneHit> {
        self.buttons.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// Where button `hit` was drawn, if it was.
    pub fn button(&self, hit: PaneHit) -> Option<Rect> {
        self.buttons.iter().find(|(_, h)| *h == hit).map(|(r, _)| *r)
    }

    /// The pointer moved to (x, y): the button under it is lit. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Starts a frame of the pane in `r`: the buttons of the last are forgotten.
    pub fn begin(&mut self, r: Rect) {
        self.rect = r;
        self.buttons.clear();
    }

    /// The selection strip's room at the bottom of `r`, when the plot keeps enough over it.
    pub fn strip_height(ui: &Ui, r: Rect) -> i32 {
        let h = ui.px(STRIP_H).max(pill_height(ui, i32::MAX) + ui.px(8.0));
        if r.h - h >= ui.px(PLOT_LEAST) { h } else { 0 }
    }

    /// Draws the selection strip in `r`: the point picked and its buttons (Open row, Show alone
    /// or Show every series while one shows alone, and Filter by what `filter` names), or how
    /// to pick one on a chart of `kind`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_strip(
        &mut self,
        c: &mut Canvas,
        ui: &mut Ui,
        r: Rect,
        kind: Option<Kind>,
        picked: Option<&Picked>,
        alone: bool,
        filter: Option<&FilterTarget>,
    ) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.alt);
        c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
        let pad = ui.px(PANE_PAD);
        let mut x = r.x + pad;
        let right = r.right() - pad;
        let Some(p) = picked else {
            let hint = pick_hint(kind);
            ui.text.draw(c, (x, ui.text_y(r, Face::Small)), &hint, Face::Small, t.fg_faint, right - x);
            c.set_clip(was);
            return;
        };
        // The buttons at the right, so the description gives way to them.
        let open = Pill::new("Open row", Look::Filled).key("Enter");
        let alone_label = if alone { "Show every series" } else { "Show alone" };
        let solo = Pill::new(alone_label, if alone { Look::On } else { Look::Plain }).key("Alt+S");
        let filter_label = filter.map(|f| format!("Filter {} = {}", f.column, f.value));
        let h = pill_height(ui, r.h - 2);
        let y = r.y + (r.h - h) / 2 + 1;
        let mut bx = right;
        let mut pills = Vec::new();
        if let Some(label) = &filter_label {
            pills.push((Pill::new(label, Look::Plain), PaneHit::Filter));
        }
        pills.push((solo, PaneHit::Alone));
        if p.row.is_some() {
            pills.push((open, PaneHit::OpenRow));
        }
        for (pill, hit) in pills {
            // A long filter value is cut to leave the point's name some room.
            let w = pill_width(ui, &pill).min(ui.px(FILTER_MAX_W));
            bx -= w;
            let br = Rect::new(bx, y, w, h);
            draw_pill(c, ui, br, &pill, self.hover == Some(hit), t.alt);
            self.buttons.push((br, hit));
            bx -= ui.px(GAP);
        }
        let end = bx - ui.px(GAP);
        x = dot(c, ui, r, x, 9.0, p.color, true) + ui.px(MARK_GAP);
        let sep = " · ";
        let row = p.row.map_or_else(|| "many rows".to_string(), |n| format!("row {}", crate::fmt::thousands(n)));
        let parts: [(&str, Face, u32); 4] =
            [(&p.series, Face::SmallBold, t.fg), (&p.x, Face::MonoTiny, t.fg), (&p.value, Face::MonoTiny, t.fg), (&row, Face::Small, t.fg_faint)];
        // Whole parts go from the end while they do not fit; only the series, first, is cut.
        let sep_w = ui.text.measure(sep, Face::Small).ceil() as i32;
        let widths: Vec<i32> = parts.iter().map(|(s, f, _)| ui.text.measure(s, *f).ceil() as i32).collect();
        let mut shown = parts.len();
        while shown > 1 && x + widths[..shown].iter().sum::<i32>() + sep_w * (shown as i32 - 1) > end {
            shown -= 1;
        }
        for (i, (text, face, color)) in parts.into_iter().take(shown).enumerate() {
            if x >= end {
                break;
            }
            if i > 0 {
                x += ui.text.draw(c, (x, ui.text_y(r, Face::Small)), sep, Face::Small, t.fg_faint, end - x);
            }
            x += ui.text.draw(c, (x, ui.text_y(r, face)), text, face, color, end - x);
        }
        c.set_clip(was);
    }

    /// Draws the empty state in `r`: a card in the middle with why there is no chart and the
    /// buttons that lead on.
    pub fn draw_empty(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, empty: &Empty) {
        let t = ui.theme;
        let was = c.narrow_clip(r);
        c.fill(r, t.bg);
        let pad = ui.px(CARD_PAD);
        let w = ui.px(CARD_MAX_W).min(r.w - 2 * ui.px(PANE_PAD)).max(1);
        let sentence = empty.sentence();
        let lines = wrap(ui.text, &sentence, Face::Sans, (w - 2 * pad).max(1));
        let line_h = ui.line_h(Face::Sans) + ui.px(3.0);
        let buttons = empty.buttons();
        let bh = pill_height(ui, i32::MAX);
        let pills: Vec<(Pill, PaneHit)> = buttons
            .iter()
            .map(|(hit, label, key, lead)| (Pill { key: *key, ..Pill::new(label, if *lead { Look::Filled } else { Look::Plain }) }, *hit))
            .collect();
        let widths: Vec<i32> = pills.iter().map(|(p, _)| pill_width(ui, p)).collect();
        let bw: i32 = widths.iter().sum::<i32>() + ui.px(GAP) * (widths.len() as i32 - 1).max(0);
        let h = 2 * pad + lines.len() as i32 * line_h + if pills.is_empty() { 0 } else { ui.px(CARD_GAP) + bh };
        let card = Rect::new(r.x + (r.w - w) / 2, r.y + ((r.h - h) / 2).max(0), w, h);
        c.round_rect(card, PANEL_RADIUS * ui.scale, t.line_strong);
        c.round_rect(card.inset(1, 1), PANEL_RADIUS * ui.scale - 1.0, t.alt);
        let mut y = card.y + pad;
        for l in &lines {
            let line = &sentence[l.clone()];
            let lw = ui.text.measure(line, Face::Sans).ceil() as i32;
            ui.text.draw(c, (card.x + (card.w - lw) / 2, y), line, Face::Sans, t.fg_muted, card.w - 2 * pad);
            y += line_h;
        }
        if !pills.is_empty() {
            let mut x = card.x + (card.w - bw) / 2;
            let y = y + ui.px(CARD_GAP) - ui.px(3.0);
            for ((p, hit), pw) in pills.iter().zip(widths) {
                let br = Rect::new(x, y, pw, bh);
                draw_pill(c, ui, br, p, self.hover == Some(*hit), t.alt);
                self.buttons.push((br, *hit));
                x += pw + ui.px(GAP);
            }
        }
        c.set_clip(was);
    }
}
