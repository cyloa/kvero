//! Drawing the page: its header, the band about a store that does not record, the load and the
//! list, each laid out from the room the page has as it is drawn; the query is in `query.rs`. What a part showed stays under a thin moving line while it is
//! asked again, and a part whose statement failed shows the server's message in its place.

use std::time::SystemTime;

use kvero_core::query_store::page::{self, LIST_MOST, Measure, Window};
use kvero_core::query_store::{Mode, Replica, Span, Status};
use kvero_platform::time::civil_from_days;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::{self, Icon};
use kvero_ui::text::Face;
use kvero_ui::widgets::Ui;
use kvero_ui::widgets::chart::{Values, duration};

use super::layout::PageLayout;
use super::table::{self, Cell, Col, Row, Rows, Tone};
use super::{PagePart, Part, PartKind, StorePage, column, number, text};
use crate::fmt::{ago, thousands};
use crate::results::ResultView;
use crate::results::chart::TabChart;

/// Logical heights of the page's lines.
const HEADER: f32 = 40.0;
pub(super) const LINE: f32 = 28.0;
/// The load's chart: a third of the room, within these; on a page with the query under the list
/// at most the one between, as three parts share the height there.
const CHART_MIN: f32 = 130.0;
const CHART_STACKED: f32 = 165.0;
const CHART_MAX: f32 = 260.0;
/// The share of a wide page the list takes: its text column is cut, and the query's header
/// shows the text whole.
const LIST_SHARE: f32 = 0.55;
/// On a narrow page the query goes under the list, and keeps this much of the height where
/// the list would take more: its header, tabs and a chart that can be read.
const QUERY_MIN: f32 = 300.0;
/// How long the moving line takes to cross a part, in milliseconds.
const SWEEP_MS: u128 = 1200;
/// What the title of a part says that still shows the answer to an earlier question, as Esc
/// dropped the one for what the header says now.
pub(super) const OUTDATED: &str = " · Ctrl+Enter asks again";
/// What a part says under the message of a statement that failed.
const RETRY: &str = "Ctrl+Enter, or the refresh button at the top, asks again.";
const PICK_HINT: &str = "Drag across it to pick hours";
/// The key of the list's column with the measure, whose head changes with it.
const MEASURE: &str = "measure";
/// The load's series of every query that is not in the top 8.
const OTHERS: &str = "all others";
impl StorePage {
    /// Draws the page in `r`; `focused` while it has the keyboard, the part with it marked.
    /// `now` is the wall clock, for when the last answer came. Where it drew what is kept for
    /// the pointer ([`StorePage::layout`]).
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, focused: bool, now: SystemTime, tab: u64) {
        let t = ui.theme;
        c.fill(r, t.bg);
        let narrow = r.w < ui.px(super::NARROW);
        let mut l = PageLayout { page: r, narrow, tight: r.w < ui.px(super::TIGHT), ..PageLayout::default() };
        self.sync_charts();
        let header = Rect::new(r.x, r.y, r.w, ui.px(HEADER));
        self.draw_header(c, ui, header, &mut l, now);
        let top = self.draw_trouble(c, ui, header, &mut l, unix(now));
        let line_h = ui.px(LINE);
        let load_line = Rect::new(r.x, top, r.w, line_h);
        let room = (r.bottom() - load_line.bottom()).max(0);
        let most = if narrow { CHART_STACKED } else { CHART_MAX };
        let chart_h = if self.folded { 0 } else { ((room as f32 * 0.32) as i32).clamp(ui.px(CHART_MIN), ui.px(most)).min(room / 2) };
        let chart = Rect::new(r.x, load_line.bottom(), r.w, chart_h);
        self.draw_load(c, ui, load_line, chart, &mut l, focused && self.part_focus == PagePart::Chart, unix(now));
        let rest = Rect::new(r.x, chart.bottom(), r.w, r.bottom() - chart.bottom());
        let one = ui.px(1.0).max(1);
        c.fill(Rect::new(rest.x, rest.y, rest.w, one), t.line);
        let (list, query) = if narrow {
            // The list as tall as its rows, as far as the query keeps its room, and a quarter
            // of the height at least.
            let rows = self.list_queries().len().max(3) as i32;
            let wanted = line_h + table::row_h(ui) * (rows + 1) + one;
            let h = wanted.min(rest.h - ui.px(QUERY_MIN)).max(rest.h / 4).min(rest.h);
            (Rect::new(rest.x, rest.y + one, rest.w, h - one), Rect::new(rest.x, rest.y + h, rest.w, rest.h - h))
        } else {
            let w = (rest.w as f32 * LIST_SHARE) as i32;
            (Rect::new(rest.x, rest.y + one, w, rest.h - one), Rect::new(rest.x + w + one, rest.y + one, rest.w - w - one, rest.h - one))
        };
        if narrow {
            c.fill(Rect::new(query.x, query.y, query.w, one), t.line);
        } else {
            c.fill(Rect::new(list.right(), list.y, one, list.h), t.line);
        }
        self.draw_list(c, ui, list, &mut l, focused && self.part_focus == PagePart::List, unix(now));
        let query = if narrow { Rect::new(query.x, query.y + one, query.w, query.h - one) } else { query };
        self.draw_query(c, ui, query, &mut l, focused && self.part_focus == PagePart::Query, tab, unix(now));
        self.layout = l;
    }

    /// Brings each chart up to date with its answer: the load picks hours as they are dragged,
    /// shades the hours picked, and singles out the query the user chose; History shades them
    /// too. The page has the menus and the filters of its charts itself, so theirs are off.
    pub(super) fn sync_charts(&mut self) {
        let window = self.ask.window;
        let singled = self.singled().map(|q| format!("query {q}"));
        for k in [PartKind::Load, PartKind::History] {
            let Some(a) = &mut self.parts[k.i()].answer else { continue };
            a.view.sync_chart(TabChart::default(), false);
            let shaded = window.and_then(|w| Some((x_on(&a.view, w.from)?, x_on(&a.view, w.to)?)));
            let w = a.view.chart.widget_mut();
            w.set_menus(false);
            w.set_shaded(shaded);
            w.set_values(match (a.ask.measure, k) {
                (Measure::Reads, _) => Values::Number,
                (_, PartKind::Load) => Values::Seconds,
                _ => Values::Millis,
            });
            if k == PartKind::Load {
                let of = |name: &str| w.data().series.iter().position(|s| s.label == name);
                let (others, singled) = (of(OTHERS), singled.as_ref().and_then(|name| of(name)));
                w.set_picks(true);
                w.set_chooses(true);
                w.set_neutral(others);
                w.set_chosen(singled);
            }
        }
    }

    // The header ------------------------------------------------------------------------------

    fn draw_header(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, l: &mut PageLayout, now: SystemTime) {
        let t = ui.theme;
        c.fill(r, t.chrome);
        let pad = ui.px(12.0);
        let gap = ui.px(10.0);
        let mut x = r.x + pad;
        let title = format!("Query Store of {}", self.of.name);
        let y = ui.text_y(r, Face::Bold);
        x += ui.text.draw(c, (x, y), &title, Face::Bold, t.fg, r.w / 4) + gap;
        // What the band under it says in full is not said here too.
        if !l.tight
            && self.trouble().is_none()
            && let Some(line) = self.state_line()
        {
            let y = ui.text_y(r, Face::Small);
            x += ui.text.draw(c, (x, y), &line, Face::Small, t.fg_muted, r.w / 5) + gap;
        }
        l.title = Rect::new(r.x + pad, r.y, x - gap - r.x - pad, r.h);
        // The range box, as the bar of a tab with a time range has it.
        let h = ui.px(26.0);
        let by = r.y + (r.h - h) / 2;
        let label = format!("{} ▾", self.ask.span.label());
        let w = ui.text.measure(&label, Face::Small).ceil() as i32 + ui.px(20.0);
        let range = Rect::new(x, by, w, h);
        boxed(c, ui, range, t.field, t.line);
        ui.text.draw(c, (range.x + ui.px(10.0), ui.text_y(range, Face::Small)), &label, Face::Small, t.fg, range.w);
        l.range_box = range;
        x = range.right() + gap;
        // The measure, a switch of four.
        let server = self.server();
        for m in Measure::ALL {
            let w = ui.text.measure(m.label(), Face::Small).ceil() as i32 + ui.px(18.0);
            let b = Rect::new(x, by, w, h);
            let refused = server.is_some_and(|s| m.refused(s).is_some());
            let on = m == self.ask.measure;
            if on {
                c.round_rect(b, 4.0 * ui.scale, t.accent);
            } else {
                boxed(c, ui, b, t.chrome, t.line);
            }
            let color = if on {
                t.on_accent
            } else if refused {
                t.fg_faint
            } else {
                t.fg
            };
            ui.text.draw(c, (b.x + ui.px(9.0), ui.text_y(b, Face::Small)), m.label(), Face::Small, color, b.w);
            l.measures.push((b, m));
            x = b.right() + ui.px(2.0);
        }
        x += gap;
        // The hours picked, as a chip with its ✕.
        if let Some(w) = self.ask.window {
            let label = window_label(w, unix(now));
            let tw = ui.text.measure(&label, Face::Small).ceil() as i32;
            let close = ui.px(20.0);
            let chip = Rect::new(x, by, tw + ui.px(14.0) + close, h);
            c.round_rect(chip, 13.0 * ui.scale, t.sel_blur);
            ui.text.draw(c, (chip.x + ui.px(10.0), ui.text_y(chip, Face::Small)), &label, Face::Small, t.fg, tw + 1);
            let cx = Rect::new(chip.right() - close - ui.px(2.0), chip.y, close, chip.h);
            ui.text.draw(c, (cx.x + ui.px(4.0), ui.text_y(cx, Face::Small)), "✕", Face::Small, t.fg_muted, cx.w);
            l.chip = chip;
            l.chip_close = cx;
            x = chip.right() + gap;
        }
        // At the right the button that asks again, and when the last answer came.
        let button = Rect::new(r.right() - pad - h, by, h, h);
        if button.x >= x {
            boxed(c, ui, button, t.chrome, t.line);
            icons::draw(c, ui, Icon::Refresh, button, t.fg_muted);
            l.refresh = button;
        }
        if !l.tight {
            let said = match self.answered {
                _ if self.busy() => "Asking…".to_string(),
                Some(at) => format!("Updated {}", ago(at, now)),
                None => String::new(),
            };
            let w = ui.text.measure(&said, Face::Small).ceil() as i32;
            let at = button.x - gap - w;
            if at > x {
                ui.text.draw(c, (at, ui.text_y(r, Face::Small)), &said, Face::Small, t.fg_muted, w + 1);
            }
        }
        l.header = r;
    }

    /// The band under the header `above` where the store does not record, or this login may not
    /// read it: what is so and since when, what that means, and the script that helps. Returns
    /// where the page goes on.
    fn draw_trouble(&mut self, c: &mut Canvas, ui: &mut Ui, above: Rect, l: &mut PageLayout, now: i64) -> i32 {
        let Some(status) = self.trouble().cloned() else { return above.bottom() };
        let t = ui.theme;
        let pad = ui.px(12.0);
        let face = Face::Small;
        let lh = ui.line_h(face) + ui.px(3.0);
        let inside = above.w - 2 * pad;
        let mark = ui.px(22.0);
        let more: Vec<String> = status.more().iter().flat_map(|m| m.lines()).flat_map(|m| wrap(ui, m, face, inside - mark)).collect();
        let r = Rect::new(above.x, above.bottom(), above.w, ui.px(LINE) + more.len() as i32 * lh + if more.is_empty() { 0 } else { ui.px(6.0) });
        c.fill(r, t.raised);
        c.fill(Rect::new(r.x, r.bottom() - ui.px(1.0).max(1), r.w, ui.px(1.0).max(1)), t.line);
        let line = Rect::new(r.x + pad, r.y, inside, ui.px(LINE));
        icons::draw_in(c, ui, Icon::Warning, line, line.x, t.warn);
        // The script at the right of the first line.
        let fix = status.fix();
        let mut room = line.right();
        if let Some(fix) = fix {
            let w = ui.text.measure(fix.label, face).ceil() as i32;
            let b = Rect::new(line.right() - w - ui.px(4.0), line.y, w + ui.px(4.0), line.h);
            ui.text.draw(c, (b.x, ui.text_y(b, face)), fix.label, face, t.accent_text, w + 1);
            l.fix = b;
            room = b.x - ui.px(10.0);
        }
        let x = line.x + mark;
        ui.text.draw(c, (x, ui.text_y(line, Face::SmallBold)), &trouble_line(&status, now), Face::SmallBold, t.fg, room - x);
        for (i, said) in more.iter().enumerate() {
            ui.text.draw(c, (x, line.bottom() + i as i32 * lh), said, face, t.fg_muted, inside - mark);
        }
        l.trouble = r;
        r.bottom()
    }

    // The load ---------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn draw_load(&mut self, c: &mut Canvas, ui: &mut Ui, line: Rect, chart: Rect, l: &mut PageLayout, focused: bool, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let fold = if self.folded { "▸" } else { "▾" };
        let mut title = format!("{fold} {}", self.load_title());
        if self.folded
            && let Some(total) = self.load_total()
        {
            title.push_str(&format!(" · {total} in all"));
        }
        let drawn = self.part(PartKind::Load).answer.as_ref().filter(|a| a.view.set.rows() > 0);
        if let Some(q) = self.chosen
            && let Some(a) = drawn
            && !a.view.chart.widget().data().series.iter().any(|s| s.label == format!("query {q}"))
        {
            title.push_str(&format!(" · query {q} is not in the top 8"));
        }
        // What nothing on the chart shows: that hours can be picked on it.
        let hint = !self.folded && drawn.is_some() && self.ask.window.is_none() && self.part(PartKind::Load).error.is_none();
        let more = more_button(ui, line, pad);
        let color = if focused { t.fg } else { t.fg_muted };
        let mut x = line.x + pad;
        x += ui.text.draw(c, (x, ui.text_y(line, Face::SmallBold)), &title, Face::SmallBold, color, more.x - line.x - pad);
        if hint {
            let w = ui.text.measure(PICK_HINT, Face::Small).ceil() as i32;
            let at = more.x - ui.px(10.0) - w;
            if at > x + ui.px(16.0) {
                ui.text.draw(c, (at, ui.text_y(line, Face::Small)), PICK_HINT, Face::Small, t.fg_faint, w + 1);
            }
        }
        draw_more(c, ui, more);
        l.load_line = line;
        l.load_more = more;
        if self.asking(PartKind::Load) {
            self.sweep(c, ui, Rect::new(line.x, line.bottom() - ui.px(2.0), line.w, ui.px(2.0)));
        }
        if chart.is_empty() {
            return;
        }
        let inner = chart.inset(ui.px(4.0), 0);
        let nothing = self.nothing_ran(PartKind::Load, now);
        let part = &mut self.parts[PartKind::Load.i()];
        if part.error.is_some() {
            return draw_error(c, ui, chart.inset(pad, 0), part);
        }
        match &mut part.answer {
            Some(a) if a.view.set.rows() == 0 => draw_quiet(c, ui, inner, &nothing),
            Some(a) => {
                a.view.chart.draw_bare(c, ui, inner, focused);
                l.chart = inner;
            }
            None => {
                let said = if self.unasked && !self.wants_state { "" } else { self.waiting_text(PartKind::Load) };
                draw_quiet(c, ui, inner, said);
            }
        }
    }

    /// The load's line: "Duration per hour, top 8 queries", of the answer that shows.
    pub fn load_title(&self) -> String {
        let ask = self.shown_ask(PartKind::Load);
        // A column is an interval of the store's, or as many hours where the range is longer.
        let interval = self.status().and_then(|s| s.interval_minutes);
        let minutes = match (page::column_hours(ask.span), interval) {
            (Some(hours), interval) => Some(interval.unwrap_or(0).max(hours * 60)),
            (None, interval) => interval,
        };
        let per = match minutes {
            Some(1440) => "per day".to_string(),
            Some(60) => "per hour".to_string(),
            Some(1) => "per minute".to_string(),
            Some(m) if m % 60 == 0 => format!("per {} hours", m / 60),
            Some(m) => format!("per {m} minutes"),
            None => "over time".to_string(),
        };
        let old = if self.outdated(PartKind::Load) { OUTDATED } else { "" };
        format!("{} {per}, top 8 queries{old}", ask.measure.label())
    }

    /// The load's total over the range, as its unit reads.
    fn load_total(&self) -> Option<String> {
        let a = self.part(PartKind::Load).answer.as_ref()?;
        let set = &a.view.set;
        let col = set.columns().len().checked_sub(1)?;
        let sum: f64 = (0..set.rows()).filter_map(|row| number(set, row, col)).sum();
        Some(match a.ask.measure {
            Measure::Reads => format!("{} pages", thousands(sum.max(0.0) as u64)),
            _ => duration(sum * 1000.0),
        })
    }

    /// What part `k` says whose answer has nothing in it: that no query ran, or that nothing was
    /// recorded, which is not the same, and up to when it was (`now`: seconds since 1970).
    fn nothing_ran(&self, k: PartKind, now: i64) -> String {
        let ask = self.shown_ask(k);
        let hours = hours_label(ask.span, ask.window.filter(|_| k != PartKind::Load), now);
        match (self.trouble(), self.status()) {
            (Some(Status { newest: Some(newest), .. }), _) => {
                format!("Nothing was recorded {hours}. The last was recorded up to {} UTC.", clock(newest, now))
            }
            (Some(_), _) => format!("Nothing was recorded {hours}"),
            (None, Some(Status { oldest_hours: None, .. })) => "Nothing is recorded yet".to_string(),
            // The load and the list by what was waited for leave out what waited for nothing.
            _ if ask.measure == Measure::Waits => format!("No query waited for anything {hours}"),
            _ => format!("No query ran {hours}"),
        }
    }

    // The list ----------------------------------------------------------------------------------

    /// The list's line: "Top 50 queries by duration in the last 24 hours, sorted by average", of
    /// the answer that shows, the hours as the chip says them (`now`: seconds since 1970). The
    /// server chose the queries by the measure, whatever column they are sorted by here.
    pub fn list_title(&self, now: i64) -> String {
        let ask = self.shown_ask(PartKind::List);
        let hours = hours_label(ask.span, ask.window, now);
        let word = ask.measure.word();
        let rows = self.list_rows(false);
        let queries = match rows.rows.len() {
            0 => "Queries".to_string(),
            1 => "1 query".to_string(),
            n if n >= LIST_MOST => format!("Top {n} queries"),
            n => format!("{n} queries"),
        };
        let sorted = match self.list.sorted(&rows) {
            Some((i, _)) if self.list.resorted(&rows) => format!(", sorted by {}", rows.cols[i].title.to_lowercase()),
            _ => String::new(),
        };
        let old = if self.outdated(PartKind::List) { OUTDATED } else { "" };
        format!("{queries} by {word} {hours}{sorted}{old}")
    }

    /// The list under its line (`now`: seconds since 1970).
    fn draw_list(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, l: &mut PageLayout, focused: bool, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let line = Rect::new(r.x, r.y, r.w, ui.px(LINE));
        let title = self.list_title(now);
        let more = more_button(ui, line, pad);
        let color = if focused { t.fg } else { t.fg_muted };
        ui.text.draw(c, (line.x + pad, ui.text_y(line, Face::SmallBold)), &title, Face::SmallBold, color, more.x - line.x - pad);
        draw_more(c, ui, more);
        l.list_line = line;
        l.list_more = more;
        let body = Rect::new(r.x, line.bottom(), r.w, r.bottom() - line.bottom());
        if self.asking(PartKind::List) {
            self.sweep(c, ui, Rect::new(body.x, body.y, body.w, ui.px(2.0)));
        }
        l.list.rect = body;
        let part = self.part(PartKind::List);
        if part.error.is_some() {
            return draw_error(c, ui, body.inset(pad, ui.px(6.0)), part);
        }
        let rows = self.list_rows(l.tight);
        match &part.answer {
            None => return draw_quiet(c, ui, body, if self.unasked { "" } else { self.waiting_text(PartKind::List) }),
            Some(_) if rows.rows.is_empty() => return draw_quiet(c, ui, body, &self.nothing_ran(PartKind::List, now)),
            Some(_) => {}
        }
        // Once, for what chose the row: the wheel scrolls away from it otherwise.
        let follow = std::mem::take(&mut self.list_follow);
        l.list = table::draw(c, ui, body, &rows, &mut self.list, self.chosen, focused, follow);
    }

    /// The list's rows: the number, the measure with a bar for its share, the runs, its average,
    /// the longest run, how many plans and timeouts where a query has any to tell, and the text's
    /// first line with the procedure in front. `tight`, without the runs and the longest.
    pub fn list_rows(&self, tight: bool) -> Rows {
        let Some(a) = &self.part(PartKind::List).answer else { return Rows::default() };
        let set = &a.view.set;
        let m = a.ask.measure;
        let at = |name: &str| column(set, name);
        let (Some(q), Some(total)) = (at("query_id"), at(m.list_column())) else { return Rows::default() };
        let avg = at(m.history_column());
        let (share, runs, longest, module, sql) = (at("percent_of_all"), at("runs"), at("max_ms"), at("module"), at("query_sql_text"));
        let n = |row: u64, c: Option<usize>| c.and_then(|c| number(set, row, c));
        // A column of its own only where a row has something in it.
        let some = |name: &str, over: f64| at(name).filter(|&c| (0..set.rows()).any(|row| n(row, Some(c)).is_some_and(|v| v > over)));
        let (plans, timeouts, apart) = (some("plans", 1.0), some("timeouts", 0.0), some("percent_on_secondaries", 0.0));
        let mut cols = vec![
            Col::right("Query").tip("The query's number in the store"),
            Col::right(measure_head(m)).key(MEASURE).tip("All its runs together. The bar is its share of what all queries took."),
        ];
        if !tight {
            cols.push(Col::right("Runs"));
        }
        cols.push(Col::right("Average").tip("What one run took of it on average"));
        if !tight {
            cols.push(Col::right("Longest").tip("How long its longest run took"));
        }
        if plans.is_some() {
            cols.push(Col::right("Plans").tip("How many plans it ran with in these hours. More than one: look at History for the one that is slower."));
        }
        if timeouts.is_some() {
            cols.push(Col::right("Timeouts").tip("Runs the client gave up on"));
        }
        if apart.is_some() {
            cols.push(Col::right("On secondaries").tip("The share of its time that was spent on the secondary replicas"));
        }
        cols.push(Col::fill("Text"));
        let rows = (0..set.rows())
            .filter_map(|row| {
                let id = number(set, row, q)? as i64;
                let n = |c: Option<usize>| n(row, c);
                let total_v = n(Some(total)).unwrap_or(0.0);
                let mut cells = vec![Cell::num(id.to_string(), id as f64), Cell::num(amount(m, total_v), total_v).bar(n(share).map(|s| s / 100.0))];
                if !tight {
                    let v = n(runs).unwrap_or(0.0);
                    cells.push(Cell::num(thousands(v.max(0.0) as u64), v));
                }
                let v = n(avg).unwrap_or(0.0);
                cells.push(Cell::num(amount(m, v), v));
                if !tight {
                    let v = n(longest).unwrap_or(0.0);
                    cells.push(Cell::num(duration(v), v));
                }
                if plans.is_some() {
                    let v = n(plans).unwrap_or(1.0);
                    cells.push(Cell::num(if v > 1.0 { thousands(v as u64) } else { String::new() }, v));
                }
                if timeouts.is_some() {
                    let v = n(timeouts).unwrap_or(0.0);
                    cells.push(Cell::num(if v > 0.0 { thousands(v as u64) } else { String::new() }, v).tone(Tone::Warn));
                }
                if apart.is_some() {
                    let v = n(apart).unwrap_or(0.0);
                    cells.push(Cell::num(if v > 0.0 { format!("{v} %") } else { String::new() }, v));
                }
                let first = sql.map(|c| first_line(&text(set, row, c))).unwrap_or_default();
                let line = match module.map(|c| text(set, row, c)).filter(|m| !m.is_empty()) {
                    Some(module) => format!("{module}  {first}"),
                    None => first,
                };
                cells.push(Cell::text(line));
                Some(Row { key: id, cells })
            })
            .collect();
        Rows { cols, rows, order: Some((MEASURE, true)) }
    }

    /// The list's queries in the order it shows them, for the arrows.
    pub fn list_order(&self) -> Vec<i64> {
        self.list_rows(self.layout.tight).keys(&self.list)
    }

    /// A thin line moving across the top of a part that is asked again.
    pub(super) fn sweep(&self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let since = self.running_since().unwrap_or(ui.now);
        let ms = ui.now.saturating_duration_since(since).as_millis() % SWEEP_MS;
        let seg = (r.w / 4).max(1);
        let x = r.x - seg + ((r.w + seg) as u128 * ms / SWEEP_MS) as i32;
        let line = Rect::new(x, r.y, seg, r.h.max(1)).intersect(&r);
        c.fill(line, ui.theme.accent);
    }
}

/// The measure's column head in the list.
fn measure_head(m: Measure) -> &'static str {
    match m {
        Measure::Duration => "Total",
        Measure::Cpu => "CPU",
        Measure::Reads => "Pages",
        Measure::Waits => "Waited",
    }
}

/// `v` of measure `m` as a cell says it: pages as a number, else a time in the unit that reads.
pub(super) fn amount(m: Measure, v: f64) -> String {
    match m {
        // An average of a few pages is not a whole number of them.
        Measure::Reads if v > 0.0 && v < 10.0 && v.fract() != 0.0 => format!("{v:.1}"),
        Measure::Reads => thousands(v.max(0.0).round() as u64),
        _ => duration(v),
    }
}

/// When an answer is of, inside a line: "in the last 24 hours", or the hours picked: "in
/// 14:00–15:00 UTC", "since 14:00 UTC".
pub(super) fn hours_label(span: Span, window: Option<Window>, now: i64) -> String {
    match window {
        Some(w) => {
            let hours = window_label(w, now);
            if hours.starts_with("since") { hours } else { format!("in {hours}") }
        }
        None => format!("in the {}", span.label().to_lowercase()),
    }
}

/// The first line of the band about the store: what is so, and up to when it recorded.
pub(super) fn trouble_line(status: &Status, now: i64) -> String {
    let said = match &status.mode {
        Mode::Off if status.server.replica != Replica::Secondary => "Query Store is off".to_string(),
        Mode::ReadOnly => "Query Store is set to read only: it records nothing".to_string(),
        Mode::Recording | Mode::SecondaryOnly => "This login has no right to read Query Store".to_string(),
        _ => status.line(),
    };
    match &status.newest {
        // Where it stopped by itself the state says since when.
        Some(newest) if !matches!(status.mode, Mode::Stopped(_)) => format!("{said}. The last was recorded up to {} UTC.", clock(newest, now)),
        _ => said,
    }
}

/// The text's first line that says something, without its indent.
pub(super) fn first_line(s: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// `s` with each run of white space one space.
pub(super) fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` in lines of at most `w` pixels, broken between words (a word longer than a line is cut
/// where it reaches the edge, when drawn).
pub(super) fn wrap(ui: &mut Ui, s: &str, face: Face, w: i32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in s.split(' ').filter(|w| !w.is_empty()) {
        let next = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && ui.text.measure(&next, face).ceil() as i32 > w {
            lines.push(std::mem::replace(&mut line, word.to_string()));
            if lines.len() > 40 {
                break;
            }
        } else {
            line = next;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// "13:40" of a time as the server's text has it (`2026-12-18 13:40:00.0000000 +00:00`), with
/// the day where that is not `now`'s.
pub(super) fn clock(s: &str, now: i64) -> String {
    let Some(time) = s.get(11..16).filter(|hm| hm.as_bytes().get(2) == Some(&b':')) else { return s.to_string() };
    let (y, m, d) = civil_from_days(i128::from(now.div_euclid(86_400)));
    if s.starts_with(&format!("{y:04}-{m:02}-{d:02}")) {
        return time.to_string();
    }
    let part = |r: std::ops::Range<usize>| s.get(r).and_then(|p| p.parse::<u32>().ok());
    match (part(5..7), part(8..10)) {
        (Some(m), Some(d)) => format!("{} {time}", day(m, d)),
        _ => time.to_string(),
    }
}

/// A time as the server's text has it, to the minute: `2026-12-18 13:40`.
pub(super) fn short_time(s: &str) -> String {
    s.get(..16).unwrap_or(s).to_string()
}

/// Seconds since 1970 of `t`.
fn unix(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The hours picked as their chip says them, in UTC as the chart's axis is: `14:00–15:00 UTC`, or
/// `since 14:00 UTC` where they reach `now`; with the day where that is not today or they are not
/// within one.
pub fn window_label(w: Window, now: i64) -> String {
    let (from, to, today) = (civil(w.from), civil(w.to), civil(now).0);
    let whole = |t: &(String, String)| format!("{} {}", t.0, t.1);
    if w.to >= now - 60 {
        return format!("since {} UTC", if from.0 == today { from.1 } else { whole(&from) });
    }
    let within = from.0 == to.0 || (w.to % 86_400 == 0 && w.to - w.from <= 86_400);
    let start = if from.0 == to.0 && from.0 == today { from.1.clone() } else { whole(&from) };
    let end = if within { to.1 } else { whole(&to) };
    format!("{start}–{end} UTC")
}

/// The day (`Dec 18`) and the time (`14:00`) of `secs`, in UTC.
fn civil(secs: i64) -> (String, String) {
    let (days, of_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (_, m, d) = civil_from_days(i128::from(days));
    (day(m as u32, d as u32), format!("{:02}:{:02}", of_day / 3600, of_day / 60 % 60))
}

/// A day as the page says it: `Dec 18`.
fn day(month: u32, day: u32) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.get((month as usize).saturating_sub(1)).copied().unwrap_or("");
    format!("{month} {day}")
}

/// The x of time `secs` (seconds since 1970, UTC) on `view`'s chart's time axis.
fn x_on(view: &ResultView, secs: i64) -> Option<f64> {
    use kvero_core::result::chart::{TICKS_PER_SECOND, UNIX_EPOCH_TICKS};
    let kvero_ui::widgets::chart::XScale::Time { base } = view.chart.widget().data().x else { return None };
    Some((secs.saturating_mul(TICKS_PER_SECOND) + UNIX_EPOCH_TICKS - base) as f64)
}

/// A box with a border of one pixel.
pub(super) fn boxed(c: &mut Canvas, ui: &Ui, r: Rect, fill: u32, border: u32) {
    let radius = 4.0 * ui.scale;
    c.round_rect(r, radius, border);
    let one = ui.px(1.0).max(1);
    c.round_rect(r.inset(one, one), radius - 1.0, fill);
}

/// Where a line's ⋯ goes, at its right.
pub(super) fn more_button(ui: &Ui, line: Rect, pad: i32) -> Rect {
    let w = ui.px(28.0);
    Rect::new(line.right() - pad - w, line.y + (line.h - ui.px(22.0)) / 2, w, ui.px(22.0))
}

pub(super) fn draw_more(c: &mut Canvas, ui: &mut Ui, r: Rect) {
    let w = ui.text.measure("⋯", Face::Sans).ceil() as i32;
    ui.text.draw(c, (r.x + (r.w - w) / 2, ui.text_y(r, Face::Sans)), "⋯", Face::Sans, ui.theme.fg_muted, r.w);
}

/// A quiet line in the middle of a part with nothing to show, or a few where it is longer than
/// the part is wide.
pub(super) fn draw_quiet(c: &mut Canvas, ui: &mut Ui, r: Rect, s: &str) {
    if s.is_empty() || r.is_empty() {
        return;
    }
    let pad = ui.px(12.0);
    let room = r.w - 2 * pad;
    let lines = wrap(ui, s, Face::Small, room);
    let lh = ui.line_h(Face::Small) + ui.px(3.0);
    let mut y = r.y + ((r.h.min(ui.px(120.0)) - lines.len() as i32 * lh) / 2).max(0);
    for line in &lines {
        let w = ui.text.measure(line, Face::Small).ceil() as i32;
        ui.text.draw(c, (r.x + ((r.w - w) / 2).max(pad), y), line, Face::Small, ui.theme.fg_muted, room);
        y += lh;
    }
}

/// The server's message where `part`'s answer would be, in lines, what helps, and how to ask
/// again.
pub(super) fn draw_error(c: &mut Canvas, ui: &mut Ui, r: Rect, part: &Part) {
    let t = ui.theme;
    let face = Face::Small;
    let lh = ui.line_h(face) + ui.px(3.0);
    let mut y = r.y + ui.px(6.0);
    let said = [(part.error.as_deref(), t.error), (part.help.as_deref(), t.fg), (Some(RETRY), t.fg_muted)];
    for (s, color) in said {
        let lines: Vec<String> = s.unwrap_or_default().lines().flat_map(|l| wrap(ui, l, face, r.w)).collect();
        for line in lines {
            if y + lh > r.bottom() {
                return;
            }
            ui.text.draw(c, (r.x, y), &line, face, color, r.w);
            y += lh;
        }
        y += ui.px(4.0);
    }
}
