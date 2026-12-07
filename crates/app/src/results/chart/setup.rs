//! The chart setup (charts plan 2.1): a small panel under the strip's Setup pill (or where an
//! axis title or the empty chart's Chart setup… was pressed) that picks the chart's columns:
//! x (one), the values (several), the columns that name series (none or several), how the
//! points at one x combine where x repeats (a raw `SELECT *`), and running totals. A column
//! that cannot take a role is greyed, a dim line under its row saying why (and its tooltip).
//! Every pick draws the chart again at once; Done or Esc closes the panel, and "Write into the
//! query" puts the chart into the statement as a hint comment.
//!
//! The keyboard works it too: Tab and the arrows move a focus ring between the chips and the
//! buttons, Space or Enter presses the one with the ring (Enter with none closes).
//!
//! The panel only draws what [`SetupModel`] says and tells what was pressed ([`SetupHit`]): the
//! app's state works the model out from the result and its chart, and applies the picks.

use kvero_core::result::chart::Combine;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{CONTROL_RADIUS, GAP, MENU_RADIUS, POPUP_PAD};
use kvero_ui::text::{Face, wrap};
use kvero_ui::widgets::buttons::focus_ring;
use kvero_ui::widgets::{Ui, panel};

use crate::results::strip::{Look, Pill, draw_pill, pill_height, pill_width};

/// What the setup shows: the result's columns and which of them take which role.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SetupModel {
    pub columns: Vec<String>,
    /// Per column, None where it can be x, else why not; and the same for a value and a series.
    pub x_ok: Vec<Option<String>>,
    pub y_ok: Vec<Option<String>>,
    pub series_ok: Vec<Option<String>>,
    /// The column x comes from.
    pub x: Option<usize>,
    /// The columns of the values.
    pub ys: Vec<usize>,
    /// The chart draws one value column (a pie chart): a value chip picks that column in the
    /// place of the one before, as x does, rather than adding it to the values.
    pub one_value: bool,
    /// The columns that name series; empty for none.
    pub series: Vec<usize>,
    /// The Combine row shows: x repeats within a series, or the points were combined.
    pub combine_shown: bool,
    pub combine: Option<Combine>,
    pub accumulate: bool,
    /// A line under the rows, quieter: what the combining does.
    pub note: String,
    /// "Write into the query" shows: the result's statement is SQL in the editor, the user's
    /// (not an MCP tab's).
    pub can_write: bool,
}

/// What a press in the setup does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupHit {
    X(usize),
    /// A column of values on or off.
    Y(usize),
    /// A column that names series on or off.
    Series(usize),
    /// No column names series.
    NoSeries,
    /// How points at one x combine; None keeps them apart.
    Combine(Option<Combine>),
    Accumulate,
    /// Write the chart into the query.
    Write,
    Done,
}

/// The setup panel as last drawn: where it opens, its rect, what each chip is and says.
#[derive(Clone, Debug)]
pub struct Setup {
    /// The point it opens under (its top left), physical pixels.
    pub at: (i32, i32),
    rect: Rect,
    hits: Vec<(Rect, SetupHit, Option<String>)>,
    hover: Option<SetupHit>,
    /// The chip or button with the keyboard's focus ring, once a key moved it.
    focus: Option<SetupHit>,
}

/// Where a key moves the setup's focus ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next chip or button in reading order (Tab, Right), or the one before (Shift+Tab,
    /// Left).
    Next,
    Back,
    /// The nearest in the line under (Down) or over (Up).
    Down,
    Up,
}

/// Logical sizes: the panel's widest, the labels' column, the room between rows.
const WIDTH: f32 = 440.0;
const LABEL_W: f32 = 92.0;
const ROW_GAP: f32 = 6.0;

impl Setup {
    pub fn new(at: (i32, i32)) -> Setup {
        Setup { at, rect: Rect::default(), hits: Vec::new(), hover: None, focus: None }
    }

    /// The panel as last drawn.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// What is under (x, y), greyed chips included (they do nothing).
    pub fn hit(&self, x: f64, y: f64) -> Option<SetupHit> {
        self.hits.iter().find(|(r, _, why)| r.contains(x, y) && why.is_none()).map(|(_, h, _)| *h)
    }

    /// Where `hit` was drawn, for tests.
    pub fn rect_of(&self, hit: SetupHit) -> Option<Rect> {
        self.hits.iter().find(|(_, h, _)| *h == hit).map(|(r, _, _)| *r)
    }

    /// Why the greyed chip under (x, y) cannot be picked.
    pub fn tip(&self, x: f64, y: f64) -> Option<String> {
        self.hits.iter().find(|(r, _, _)| r.contains(x, y)).and_then(|(_, _, why)| why.clone())
    }

    /// The chip or button with the focus ring.
    pub fn focus(&self) -> Option<SetupHit> {
        self.focus
    }

    /// Moves the focus ring a `step` over what can be pressed, as last drawn: from nowhere,
    /// forward goes to the first and back to the last. Whether it moved.
    pub fn step(&mut self, step: Step) -> bool {
        let usable: Vec<(Rect, SetupHit)> = self.hits.iter().filter(|(_, _, why)| why.is_none()).map(|(r, h, _)| (*r, *h)).collect();
        if usable.is_empty() {
            return false;
        }
        let at = self.focus.and_then(|f| usable.iter().position(|(_, h)| *h == f));
        let next = match (at, step) {
            (None, Step::Back | Step::Up) => usable.len() - 1,
            (None, _) => 0,
            (Some(i), Step::Next) => (i + 1) % usable.len(),
            (Some(i), Step::Back) => (i + usable.len() - 1) % usable.len(),
            (Some(i), Step::Down | Step::Up) => {
                // The nearest line that way, then the chip nearest across in it.
                let r = usable[i].0;
                let mid = |r: &Rect| r.x + r.w / 2;
                let down = step == Step::Down;
                let line =
                    usable.iter().map(|(o, _)| o.y).filter(|y| if down { *y > r.y + r.h / 2 } else { *y + r.h / 2 < r.y }).min_by_key(|y| (y - r.y).abs());
                match line {
                    Some(ly) => {
                        usable.iter().enumerate().filter(|(_, (o, _))| o.y == ly).min_by_key(|(_, (o, _))| (mid(o) - mid(&r)).abs()).map_or(i, |(j, _)| j)
                    }
                    None => i,
                }
            }
        };
        let h = Some(usable[next].1);
        std::mem::replace(&mut self.focus, h) != h
    }

    /// The pointer moved to (x, y): what is under it lights. Whether that changed.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> bool {
        let h = self.hit(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Draws the panel for `m` within `window`.
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, window: Rect, m: &SetupModel) {
        let t = ui.theme;
        self.hits.clear();
        let pad = ui.px(POPUP_PAD) + ui.px(6.0);
        let w = ui.px(WIDTH).min(window.w - 2 * pad).max(1);
        let label_w = ui.px(LABEL_W);
        let ph = pill_height(ui, i32::MAX);
        let (gap, row_gap) = (ui.px(GAP), ui.px(ROW_GAP));
        // The rows: a label and its chips, each chip its hit, whether it is on, and why not;
        // and whether that why is only that the column took another role, which the chip lit
        // in that row says already, so its row's line does not.
        type Chip = (String, SetupHit, bool, Option<String>, bool);
        let col = |i: usize| m.columns.get(i).cloned().unwrap_or_default();
        let mut rows: Vec<(&str, Vec<Chip>)> = Vec::new();
        let x_chips = (0..m.columns.len()).map(|i| (col(i), SetupHit::X(i), m.x == Some(i), m.x_ok.get(i).cloned().flatten(), false)).collect();
        rows.push(("X", x_chips));
        let y_chips = (0..m.columns.len())
            .map(|i| {
                let taken = m.x == Some(i);
                let why = if taken { Some(format!("{} is x.", col(i))) } else { m.y_ok.get(i).cloned().flatten() };
                (col(i), SetupHit::Y(i), m.ys.contains(&i), why, taken)
            })
            .collect();
        rows.push(("Values", y_chips));
        let mut series: Vec<Chip> = (0..m.columns.len())
            .map(|i| {
                let taken = m.x == Some(i) || m.ys.contains(&i);
                let why = if m.x == Some(i) {
                    Some(format!("{} is x.", col(i)))
                } else if m.ys.contains(&i) {
                    Some(format!("{} holds the values.", col(i)))
                } else {
                    m.series_ok.get(i).cloned().flatten()
                };
                (col(i), SetupHit::Series(i), m.series.contains(&i), why, taken)
            })
            .collect();
        series.push(("none".into(), SetupHit::NoSeries, m.series.is_empty(), None, false));
        rows.push(("Series", series));
        if m.combine_shown {
            let mut chips: Vec<Chip> = vec![("apart".into(), SetupHit::Combine(None), m.combine.is_none(), None, false)];
            chips.extend(Combine::ALL.iter().map(|c| (c.key().to_string(), SetupHit::Combine(Some(*c)), m.combine == Some(*c), None, false)));
            rows.push(("Combine", chips));
        }
        rows.push(("Running total", vec![(if m.accumulate { "on" } else { "off" }.into(), SetupHit::Accumulate, m.accumulate, None, false)]));

        // Laid out first, wrapping chips within the panel, then drawn.
        let chips_w = w - 2 * pad - label_w;
        // Where each label, chip and line of reasons goes, from the panel's top left.
        enum Part<'a> {
            Label(&'a str),
            Chip(Chip),
            Why(String),
        }
        let mut placed: Vec<(Rect, Part)> = Vec::new();
        let why_h = ui.line_h(Face::Small);
        let mut y = 0;
        for (label, chips) in &rows {
            placed.push((Rect::new(0, y, label_w, ph), Part::Label(label)));
            let mut x = 0;
            for chip in chips {
                let look = Look::Plain;
                let cw = pill_width(ui, &Pill::new(&chip.0, look)).min(chips_w);
                if x > 0 && x + cw > chips_w {
                    x = 0;
                    y += ph + gap;
                }
                placed.push((Rect::new(label_w + x, y, cw, ph), Part::Chip(chip.clone())));
                x += cw + gap;
            }
            y += ph;
            // Why the greyed chips are, each reason once, so it reads without hovering.
            let mut whys: Vec<&str> = Vec::new();
            for (_, _, _, why, taken) in chips {
                if let Some(w) = why.as_deref().filter(|w| !*taken && !whys.contains(w)) {
                    whys.push(w);
                }
            }
            if !whys.is_empty() {
                let text = merge_whys(&whys);
                for l in wrap(ui.text, &text, Face::Small, chips_w.max(1)) {
                    y += ui.px(2.0);
                    placed.push((Rect::new(label_w, y, chips_w, why_h), Part::Why(text[l].to_string())));
                    y += why_h - ui.px(2.0);
                }
                y += ui.px(2.0);
            }
            y += row_gap;
        }
        let note_h = if m.note.is_empty() { 0 } else { ui.line_h(Face::Small) + row_gap };
        let buttons_h = ph + row_gap;
        let h = 2 * pad + y + note_h + buttons_h;
        let x0 = self.at.0.min(window.right() - w - pad).max(window.x + pad);
        let y0 = if self.at.1 + h > window.bottom() - pad { (self.at.1 - h).max(window.y + pad) } else { self.at.1 };
        self.rect = Rect::new(x0, y0, w, h);
        panel(c, ui, self.rect, MENU_RADIUS * ui.scale);
        let was = c.narrow_clip(self.rect);
        let (ox, oy) = (x0 + pad, y0 + pad);
        for (r, part) in placed {
            let r = Rect::new(ox + r.x, oy + r.y, r.w, r.h);
            match part {
                Part::Label(label) => {
                    ui.text.draw(c, (r.x, ui.text_y(r, Face::Small)), label, Face::Small, t.fg_muted, r.w);
                }
                Part::Why(line) => {
                    ui.text.draw(c, (r.x, r.y), &line, Face::Small, t.fg_faint, r.w);
                }
                Part::Chip((name, hit, on, why, _)) => {
                    let look = if why.is_some() {
                        Look::Off
                    } else if on {
                        Look::On
                    } else {
                        Look::Plain
                    };
                    if self.focus == Some(hit) && why.is_none() {
                        focus_ring(c, ui, r, CONTROL_RADIUS * ui.scale, t.alt);
                    }
                    draw_pill(c, ui, r, &Pill::new(&name, look), self.hover == Some(hit), t.alt);
                    self.hits.push((r, hit, why));
                }
            }
        }
        let mut by = oy + y;
        if !m.note.is_empty() {
            ui.text.draw(c, (ox + label_w, by), &m.note, Face::Small, t.fg_faint, w - 2 * pad - label_w);
            by += note_h;
        }
        let mut bx = x0 + w - pad;
        let write = m.can_write.then_some(("Write into the query", SetupHit::Write, Look::Plain));
        for (label, hit, look) in [Some(("Done", SetupHit::Done, Look::Filled)), write].into_iter().flatten() {
            let p = Pill::new(label, look);
            let bw = pill_width(ui, &p);
            bx -= bw;
            let r = Rect::new(bx, by, bw, ph);
            if self.focus == Some(hit) {
                focus_ring(c, ui, r, CONTROL_RADIUS * ui.scale, t.alt);
            }
            draw_pill(c, ui, r, &p, self.hover == Some(hit), t.alt);
            self.hits.push((r, hit, None));
            bx -= gap;
        }
        // What the keys do, quiet at the left of the buttons, where there is room.
        let keys = "Tab moves · Space picks";
        let kw = ui.text.measure(keys, Face::Small).ceil() as i32;
        if ox + kw < bx {
            ui.text.draw(c, (ox, ui.text_y(Rect::new(ox, by, kw, ph), Face::Small)), keys, Face::Small, t.fg_faint, bx - ox);
        }
        c.set_clip(was);
    }
}

/// The reasons of a row's greyed chips as one text: those that say the same before ", and "
/// ("A time chart needs times along x, and host holds text.") say it once, their ends after
/// it ("A time chart needs times along x: host holds text, n holds numbers.").
fn merge_whys(whys: &[&str]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for w in whys {
        let (head, tail) = w.split_once(", and ").unwrap_or((w, ""));
        match groups.iter_mut().find(|(h, _)| *h == head) {
            Some((_, tails)) if !tail.is_empty() => tails.push(tail),
            _ => groups.push((head, if tail.is_empty() { Vec::new() } else { vec![tail] })),
        }
    }
    let parts: Vec<String> = groups
        .into_iter()
        .map(|(head, tails)| match tails.as_slice() {
            [] => head.to_string(),
            [one] => format!("{head}, and {one}"),
            many => format!("{head}: {}.", many.iter().map(|t| t.trim_end_matches('.')).collect::<Vec<_>>().join(", ")),
        })
        .collect();
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::merge_whys;

    /// Reasons that begin alike are said once; others stay as they are.
    #[test]
    fn reasons_alike_are_said_once() {
        let a = "A time chart needs times along x, and host holds text.";
        let b = "A time chart needs times along x, and n holds numbers.";
        assert_eq!(merge_whys(&[a, b]), "A time chart needs times along x: host holds text, n holds numbers.");
        assert_eq!(merge_whys(&[a]), a);
        assert_eq!(merge_whys(&["host holds text, not numbers.", a]), format!("host holds text, not numbers. {a}"));
    }
}
