//! Drawing the page: its header, the load, the list and the query, each laid out from the room
//! the page has as it is drawn. What a part showed stays under a thin moving line while it is
//! asked again, and a part whose statement failed shows the server's message in its place.

use std::time::SystemTime;

use kvero_core::query_store::page::{self, LIST_MOST, Measure, Window};
use kvero_core::query_store::{OneQuery, explain_nobody};
use kvero_platform::time::civil_from_days;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Face;
use kvero_ui::widgets::Ui;

use super::layout::{PageLayout, WhoAsk};
use super::table::{self, Cell, Col, Row, Rows, Tone};
use super::{PagePart, Pane, Part, PartKind, StorePage, column, number, text};
use crate::fmt::{ago, thousands};
use crate::results::ResultView;
use crate::results::chart::TabChart;
use crate::viewer::ViewerKey;

/// Logical heights of the page's lines.
const HEADER: f32 = 40.0;
const LINE: f32 = 28.0;
const TABS: f32 = 30.0;
/// The load's chart: a third of the room, within these.
const CHART_MIN: f32 = 140.0;
const CHART_MAX: f32 = 260.0;
/// The share of a wide page the list takes: its text column is cut, and the query's header
/// shows the text whole.
const LIST_SHARE: f32 = 0.55;
/// On a narrow page the query goes under the list, and keeps this much of the height where
/// the list would take more: its header, tabs and a chart that can be read.
const QUERY_MIN: f32 = 300.0;
/// How long the moving line takes to cross a part, in milliseconds.
const SWEEP_MS: u128 = 1200;
/// The longest the cell viewer shows of a plan's XML.
const PLAN_BYTES: usize = 4 << 20;
/// What the title of a part says that still shows the answer to an earlier question, as Esc
/// dropped the one for what the header says now.
const OUTDATED: &str = " · Ctrl+Enter asks again";
/// The columns of Who's answers that say who it was and what holds it up, which come first: the
/// server's statement gives them among others that take more room than there is.
const WHO_FIRST: [&str; 7] = ["login_name", "request_ms", "wait_type", "blocking_session", "blocked_by", "program_name", "host_name"];

impl StorePage {
    /// Draws the page in `r`; `focused` while it has the keyboard, the part with it marked.
    /// `now` is the wall clock, for when the last answer came. Where it drew what is kept for
    /// the pointer ([`StorePage::layout`]).
    pub fn draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, focused: bool, now: SystemTime, tab: u64) {
        let t = ui.theme;
        c.fill(r, t.bg);
        let narrow = r.w < ui.px(super::NARROW);
        let mut l = PageLayout { page: r, narrow, ..PageLayout::default() };
        self.sync_charts();
        let header = Rect::new(r.x, r.y, r.w, ui.px(HEADER));
        self.draw_header(c, ui, header, &mut l, now);
        let line_h = ui.px(LINE);
        let load_line = Rect::new(r.x, header.bottom(), r.w, line_h);
        let room = r.bottom() - load_line.bottom();
        let most = if narrow { CHART_MIN } else { CHART_MAX };
        let chart_h = if self.folded { 0 } else { ((room as f32 * 0.32) as i32).clamp(ui.px(CHART_MIN), ui.px(most)).min(room / 2) };
        let chart = Rect::new(r.x, load_line.bottom(), r.w, chart_h);
        self.draw_load(c, ui, load_line, chart, &mut l, focused && self.part_focus == PagePart::Chart);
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
    /// shades the hours picked and singles out the chosen query; History shades them too.
    fn sync_charts(&mut self) {
        let window = self.ask.window;
        let chosen = self.chosen.map(|q| format!("query {q}"));
        for k in [PartKind::Load, PartKind::History, PartKind::Waits] {
            let Some(a) = &mut self.parts[k.i()].answer else { continue };
            a.view.sync_chart(TabChart::default(), false);
            let shaded = window.and_then(|w| Some((x_on(&a.view, w.from)?, x_on(&a.view, w.to)?)));
            let w = a.view.chart.widget_mut();
            match k {
                PartKind::Load => {
                    w.set_picks(true);
                    w.set_shaded(shaded);
                    let series = chosen.as_ref().and_then(|name| w.data().series.iter().position(|s| s.label == *name));
                    w.set_chosen(series);
                }
                PartKind::History => w.set_shaded(shaded),
                _ => {}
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
        x += ui.text.draw(c, (x, y), &title, Face::Bold, t.fg, r.w / 3) + gap;
        if !l.narrow
            && let Some(line) = self.state_line()
        {
            let y = ui.text_y(r, Face::Small);
            let color = if self.status().is_some_and(|s| s.warns()) { t.warn } else { t.fg_muted };
            x += ui.text.draw(c, (x, y), &line, Face::Small, color, r.w / 4) + gap;
        }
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
        }
        // When the last answer came.
        if !l.narrow {
            let said = match self.answered {
                Some(at) => format!("answered {}", ago(at, now)),
                None if self.busy() => "asking…".to_string(),
                None => String::new(),
            };
            let w = ui.text.measure(&said, Face::Small).ceil() as i32;
            let at = r.right() - pad - w;
            if at > x {
                ui.text.draw(c, (at, ui.text_y(r, Face::Small)), &said, Face::Small, t.fg_muted, w + 1);
            }
        }
        l.header = r;
    }

    // The load ---------------------------------------------------------------------------------

    fn draw_load(&mut self, c: &mut Canvas, ui: &mut Ui, line: Rect, chart: Rect, l: &mut PageLayout, focused: bool) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let fold = if self.folded { "▸" } else { "▾" };
        let mut title = format!("{fold} {}", self.load_title());
        if self.folded
            && let Some(total) = self.load_total()
        {
            title.push_str(&format!(" · {total} in all"));
        }
        if let Some(q) = self.chosen
            && self.part(PartKind::Load).answer.is_some()
            && self.part(PartKind::Load).answer.as_ref().is_some_and(|a| !a.view.chart.widget().data().series.iter().any(|s| s.label == format!("query {q}")))
        {
            title.push_str(&format!(" · query {q} is not among the eight"));
        }
        let more = more_button(ui, line, pad);
        let color = if focused { t.fg } else { t.fg_muted };
        ui.text.draw(c, (line.x + pad, ui.text_y(line, Face::SmallBold)), &title, Face::SmallBold, color, more.x - line.x - pad);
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
        l.chart = inner;
        let part = &mut self.parts[PartKind::Load.i()];
        match (&mut part.answer, &part.error) {
            (_, Some(e)) => draw_error(c, ui, chart.inset(pad, 0), e),
            (Some(a), None) => a.view.chart.draw_bare(c, ui, inner, focused),
            (None, None) => {
                let said = if self.unasked && !self.wants_state { "" } else { self.waiting_text(PartKind::Load) };
                draw_quiet(c, ui, inner, said);
            }
        }
    }

    /// The load's line: "Duration by interval, the eight queries with the most", of the answer
    /// that shows.
    pub fn load_title(&self) -> String {
        let ask = self.shown_ask(PartKind::Load);
        let by = match page::column_hours(ask.span) {
            None => "by interval".to_string(),
            Some(24) => "by day".to_string(),
            Some(h) => format!("by {h} hours"),
        };
        let old = if self.outdated(PartKind::Load) { OUTDATED } else { "" };
        format!("{} {by}, the eight queries with the most{old}", ask.measure.label())
    }

    /// The load's total over the range, as its unit reads.
    fn load_total(&self) -> Option<String> {
        let a = self.part(PartKind::Load).answer.as_ref()?;
        let set = &a.view.set;
        let col = set.columns().len().checked_sub(1)?;
        let sum: f64 = (0..set.rows()).filter_map(|row| number(set, row, col)).sum();
        Some(match a.ask.measure {
            Measure::Reads => format!("{} pages", thousands(sum.max(0.0) as u64)),
            _ => ms_text(sum * 1000.0),
        })
    }

    // The list ----------------------------------------------------------------------------------

    /// The list's line: "Queries in 14:00–15:00, by duration", of the answer that shows, the hours
    /// as the chip says them (`now`: seconds since 1970).
    pub fn list_title(&self, now: i64) -> String {
        let ask = self.shown_ask(PartKind::List);
        let hours = match ask.window {
            Some(w) => window_label(w, now),
            None => ask.span.label().to_lowercase(),
        };
        let old = if self.outdated(PartKind::List) { OUTDATED } else { "" };
        format!("Queries in {hours}, by {}{old}", ask.measure.word())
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
        if let Some(e) = &self.part(PartKind::List).error {
            return draw_error(c, ui, body.inset(pad, ui.px(6.0)), e);
        }
        let rows = self.list_rows(l.narrow);
        match &self.part(PartKind::List).answer {
            None => return draw_quiet(c, ui, body, if self.unasked { "" } else { self.waiting_text(PartKind::List) }),
            Some(_) if rows.rows.is_empty() => return draw_quiet(c, ui, body, "No query ran in these hours"),
            Some(_) => {}
        }
        // Once, for what chose the row: the wheel scrolls away from it otherwise.
        let follow = std::mem::take(&mut self.list_follow);
        l.list = table::draw(c, ui, body, &rows, &mut self.list, self.chosen, focused, follow);
    }

    /// The list's rows: the number, the measure with a bar for its share, the runs, its average,
    /// the longest run, the marks, and the text's first line with the procedure in front. Narrow,
    /// without the runs and the longest.
    pub fn list_rows(&self, narrow: bool) -> Rows {
        let Some(a) = &self.part(PartKind::List).answer else { return Rows::default() };
        let set = &a.view.set;
        let m = a.ask.measure;
        let at = |name: &str| column(set, name);
        let (Some(q), Some(total)) = (at("query_id"), at(m.list_column())) else { return Rows::default() };
        let avg = at(match m {
            Measure::Duration => "avg_ms",
            Measure::Cpu => "avg_cpu_ms",
            Measure::Reads => "avg_pages",
            Measure::Waits => "avg_wait_ms",
        });
        let (share, runs, longest, plans, timeouts, apart, module, sql) =
            (at("percent_of_all"), at("runs"), at("max_ms"), at("plans"), at("timeouts"), at("percent_on_secondaries"), at("module"), at("query_sql_text"));
        let amount = |v: f64| if m == Measure::Reads { thousands(v.max(0.0) as u64) } else { ms_text(v) };
        let mut cols = vec![Col::right("query"), Col::right(measure_head(m)).key("measure")];
        if !narrow {
            cols.push(Col::right("runs"));
        }
        cols.push(Col::right("avg"));
        if !narrow {
            cols.push(Col::right("longest"));
        }
        cols.extend([Col::left("").key("plans"), Col::left("").key("timeouts"), Col::fill("text")]);
        let rows = (0..set.rows())
            .filter_map(|row| {
                let id = number(set, row, q)? as i64;
                let n = |c: Option<usize>| c.and_then(|c| number(set, row, c));
                let total_v = n(Some(total)).unwrap_or(0.0);
                let mut cells = vec![Cell::num(id.to_string(), id as f64), Cell::num(amount(total_v), total_v).bar(n(share).map(|s| s / 100.0))];
                if !narrow {
                    let v = n(runs).unwrap_or(0.0);
                    cells.push(Cell::num(thousands(v.max(0.0) as u64), v));
                }
                let v = n(avg).unwrap_or(0.0);
                cells.push(Cell::num(amount(v), v));
                if !narrow {
                    let v = n(longest).unwrap_or(0.0);
                    cells.push(Cell::num(ms_text(v), v));
                }
                let p = n(plans).unwrap_or(1.0);
                let mut mark = if p > 1.0 { format!("{} plans", p as i64) } else { String::new() };
                if let Some(pct) = n(apart).filter(|v| *v > 0.0) {
                    if !mark.is_empty() {
                        mark.push_str(" · ");
                    }
                    mark.push_str(&format!("{pct} % on secondaries"));
                }
                cells.push(Cell::num(mark, p).tone(Tone::Muted));
                let to = n(timeouts).unwrap_or(0.0);
                let timeouts = if to > 0.0 { format!("{} timeout{}", thousands(to as u64), if to == 1.0 { "" } else { "s" }) } else { String::new() };
                cells.push(Cell::num(timeouts, to).tone(Tone::Warn));
                let first = sql.map(|c| first_line(&text(set, row, c))).unwrap_or_default();
                let line = match module.map(|c| text(set, row, c)).filter(|m| !m.is_empty()) {
                    Some(module) => format!("{module}  {first}"),
                    None => first,
                };
                cells.push(Cell::text(line));
                Some(Row { key: id, cells })
            })
            .collect();
        Rows { cols, rows }
    }

    /// The list's queries in the order it shows them, for the arrows.
    pub fn list_order(&self) -> Vec<i64> {
        self.list_rows(self.layout.narrow).keys(&self.list)
    }

    // The query ---------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn draw_query(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, l: &mut PageLayout, focused: bool, tab: u64, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        l.query = r;
        let Some(q) = self.chosen else {
            let said = if self.part(PartKind::List).answer.is_some() { "Choose a query in the list" } else { "" };
            return draw_quiet(c, ui, r, said);
        };
        self.remember_chosen();
        let not_listed = self.not_listed();
        // Its number, procedure and marks.
        let head = Rect::new(r.x, r.y, r.w, ui.px(LINE + 2.0));
        let mut x = head.x + pad;
        let y = ui.text_y(head, Face::Bold);
        x += ui.text.draw(c, (x, y), &format!("Query {q}"), Face::Bold, if focused { t.fg } else { t.fg_muted }, r.w / 3) + ui.px(10.0);
        let (sql, module) = match &self.known {
            Some((k, sql, module)) if *k == q => (sql.clone(), module.clone()),
            _ => (String::new(), None),
        };
        let sy = ui.text_y(head, Face::Small);
        if let Some(m) = &module {
            x += ui.text.draw(c, (x, sy), m, Face::Small, t.fg_muted, (r.right() - x).max(0)) + ui.px(10.0);
        }
        for (mark, color) in self.chosen_marks() {
            let room = r.right() - pad - x;
            if room <= 0 {
                break;
            }
            x += ui.text.draw(c, (x, sy), &mark, Face::Small, if color { t.warn } else { t.fg_muted }, room) + ui.px(10.0);
        }
        if let Some(said) = not_listed {
            let room = r.right() - pad - x;
            if room > 0 {
                ui.text.draw(c, (x, sy), said, Face::Small, t.fg_muted, room);
            }
        }
        // Its text, in two lines; all of it on a click.
        let face = Face::MonoSmall;
        let lh = ui.line_h(face) + ui.px(2.0);
        let width = r.w - 2 * pad;
        let mut lines = wrap(ui, &collapse(&sql), face, width);
        let most = if self.text_open { 12 } else { 2 };
        if lines.len() > most {
            lines.truncate(most);
            if let Some(last) = lines.last_mut() {
                last.push_str(" …");
            }
        }
        let text_r = Rect::new(r.x, head.bottom(), r.w, lines.len().max(1) as i32 * lh + ui.px(4.0));
        for (i, line) in lines.iter().enumerate() {
            ui.text.draw(c, (r.x + pad, text_r.y + i as i32 * lh), line, face, t.fg, width);
        }
        if sql.is_empty() && not_listed.is_some() {
            // A query chosen on the chart that no list had yet: the text comes with the list.
            let why = format!("Its text comes with the list, which has the {LIST_MOST} queries with the most, without the server's own");
            ui.text.draw(c, (r.x + pad, text_r.y), &why, Face::Small, t.fg_muted, width);
        }
        l.query_text = text_r;
        // "Open its text".
        let open_line = Rect::new(r.x, text_r.bottom(), r.w, ui.px(24.0));
        if !sql.is_empty() {
            let label = "Open its text";
            let w = ui.text.measure(label, Face::Small).ceil() as i32;
            let b = Rect::new(r.x + pad, open_line.y, w + ui.px(4.0), open_line.h);
            ui.text.draw(c, (b.x, ui.text_y(b, Face::Small)), label, Face::Small, t.accent_text, w + 1);
            l.open_text = b;
        }
        // The tabs.
        let tabs = Rect::new(r.x, open_line.bottom(), r.w, ui.px(TABS));
        c.fill(Rect::new(tabs.x, tabs.bottom() - ui.px(1.0).max(1), tabs.w, ui.px(1.0).max(1)), t.line);
        let mut x = tabs.x + pad;
        let plans = self.plan_rows().len();
        for p in Pane::ALL {
            let label = match p {
                Pane::Plans if plans > 0 => format!("Plans {plans}"),
                p => p.label().to_string(),
            };
            let w = ui.text.measure(&label, Face::Small).ceil() as i32 + ui.px(16.0);
            let b = Rect::new(x, tabs.y, w, tabs.h);
            let on = p == self.pane;
            let refused = p == Pane::Waits && self.server().is_some_and(|s| !s.has_waits());
            let color = if on {
                t.fg
            } else if refused {
                t.fg_faint
            } else {
                t.fg_muted
            };
            ui.text.draw(c, (b.x + ui.px(8.0), ui.text_y(b, Face::Small)), &label, if on { Face::SmallBold } else { Face::Small }, color, b.w);
            if on {
                c.fill(Rect::new(b.x + ui.px(4.0), b.bottom() - ui.px(2.0), b.w - ui.px(8.0), ui.px(2.0)), t.accent);
            }
            l.panes.push((b, p));
            x = b.right();
        }
        let more = more_button(ui, tabs, pad);
        draw_more(c, ui, more);
        l.pane_more = more;
        let body = Rect::new(r.x, tabs.bottom(), r.w, r.bottom() - tabs.bottom());
        l.body = body;
        let part = self.pane.part();
        if self.asking(part) {
            self.sweep(c, ui, Rect::new(body.x, body.y, body.w, ui.px(2.0)));
        }
        // Who's message goes under its buttons, which ask again or something else.
        if let Some(e) = &self.part(part).error
            && self.pane != Pane::Who
        {
            return draw_error(c, ui, body.inset(pad, ui.px(8.0)), e);
        }
        match self.pane {
            Pane::History => self.draw_history(c, ui, body, l, now),
            Pane::Plans => self.draw_plans(c, ui, body, l, tab),
            Pane::Waits => self.draw_waits(c, ui, body, l),
            Pane::Who => self.draw_who(c, ui, body, l),
        }
    }

    /// The chosen query's text and procedure, kept as the list has them.
    pub(super) fn remember_chosen(&mut self) {
        let (Some(q), Some(row)) = (self.chosen, self.chosen_row()) else { return };
        let Some(a) = &self.part(PartKind::List).answer else { return };
        let set = &a.view.set;
        let sql = column(set, "query_sql_text").map(|c| text(set, row, c)).unwrap_or_default();
        let module = column(set, "module").map(|c| text(set, row, c)).filter(|m| !m.is_empty());
        self.known = Some((q, sql, module));
    }

    /// The chosen query's marks as the list's row has them, each with whether it warns.
    fn chosen_marks(&self) -> Vec<(String, bool)> {
        let (Some(row), Some(a)) = (self.chosen_row(), self.part(PartKind::List).answer.as_ref()) else { return Vec::new() };
        let set = &a.view.set;
        let n = |name: &str| column(set, name).and_then(|c| number(set, row, c)).unwrap_or(0.0);
        let mut marks = Vec::new();
        if n("plans") > 1.0 {
            marks.push((format!("{} plans", n("plans") as i64), false));
        }
        let to = n("timeouts");
        if to > 0.0 {
            marks.push((format!("{} timeout{}", thousands(to as u64), if to == 1.0 { "" } else { "s" }), true));
        }
        marks
    }

    fn draw_history(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, now: i64) {
        let chosen = self.chosen;
        let line = self.plan_change(now);
        let a = self.parts[PartKind::History.i()].answer.as_mut().filter(|a| a.query == chosen);
        let Some(a) = a else { return draw_quiet(c, ui, body, self.waiting_text(PartKind::History)) };
        let lh = ui.px(26.0);
        let chart = Rect::new(body.x + ui.px(4.0), body.y + ui.px(4.0), body.w - ui.px(8.0), body.h - ui.px(4.0) - if line.is_some() { lh } else { 0 });
        a.view.chart.draw_bare(c, ui, chart, false);
        l.pane_chart = chart;
        if let Some(line) = line {
            let r = Rect::new(body.x, chart.bottom(), body.w, lh);
            ui.text.draw(c, (r.x + ui.px(12.0), ui.text_y(r, Face::Small)), &line, Face::Small, ui.theme.fg, r.w - ui.px(24.0));
        }
    }

    /// Where the history's plan changed: "Plan 9 since 13:40: a run takes 59 times as long as
    /// with plan 7", of its newest plan against the one before (`now`: seconds since 1970). Each
    /// replica has plans of its own, so they are compared within one: the primary first, another
    /// where nothing changed there, by its name. Nothing where plans ran side by side, as neither
    /// took the other's place.
    pub fn plan_change(&self, now: i64) -> Option<String> {
        let a = self.part(PartKind::History).answer.as_ref().filter(|a| a.query == self.chosen)?;
        let set = &a.view.set;
        let (time, name, y) = (0, 1, set.columns().len().checked_sub(1)?);
        if y < 2 {
            return None;
        }
        // The replicas, each with its plans; the primary's are named without one.
        let mut replicas: Vec<(String, Vec<PlanRuns>)> = vec![(String::new(), Vec::new())];
        for row in 0..set.rows() {
            let (at, series) = (text(set, row, time), text(set, row, name));
            let Some(v) = number(set, row, y) else { continue };
            let (plan, replica) = series.split_once(", ").unwrap_or((&series, ""));
            let plan = plan.strip_prefix("plan ").unwrap_or(plan);
            let r = match replicas.iter().position(|(r, _)| r == replica) {
                Some(r) => r,
                None => {
                    replicas.push((replica.to_string(), Vec::new()));
                    replicas.len() - 1
                }
            };
            let plans = &mut replicas[r].1;
            match plans.iter_mut().find(|p| p.plan == plan) {
                Some(p) => {
                    p.first = std::cmp::min(std::mem::take(&mut p.first), at.clone());
                    p.last = std::cmp::max(std::mem::take(&mut p.last), at);
                    p.sum += v;
                    p.intervals += 1;
                }
                None => plans.push(PlanRuns { plan: plan.to_string(), first: at.clone(), last: at, sum: v, intervals: 1 }),
            }
        }
        let ((new, old), replica) = replicas.iter().find_map(|(replica, plans)| Some((replaced(plans)?, replica)))?;
        let of = if replica.is_empty() { String::new() } else { format!(" ({replica})") };
        let since = format!("Plan {}{of} since {}", new.plan, clock(&new.first, now));
        if old.average() <= 0.0 {
            return Some(since);
        }
        Some(format!("{since}: {}", run_compared(a.ask.measure, new.average() / old.average(), &old.plan)))
    }

    fn draw_plans(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, tab: u64) {
        let t = ui.theme;
        let rows = self.plans_table();
        if rows.rows.is_empty() {
            let said = if self.part(PartKind::Plans).answer.as_ref().is_some_and(|a| a.query == self.chosen) {
                "No plan of it is kept"
            } else {
                self.waiting_text(PartKind::Plans)
            };
            return draw_quiet(c, ui, body, said);
        }
        let rh = table::row_h(ui);
        let h = (rows.rows.len().min(5) as i32 + 1) * rh;
        let top = Rect::new(body.x, body.y + ui.px(2.0), body.w, h);
        let shown = self.shown_plan();
        l.plans = table::draw(c, ui, top, &rows, &mut self.plans, shown.map(|(_, row)| row as i64), false, false);
        // What forcing would do, and the plan's steps.
        let line = Rect::new(body.x, top.bottom(), body.w, ui.px(28.0));
        if let Some((plan, row)) = shown {
            let forced = self.plan_forced(row);
            let label = if forced { format!("Stop forcing plan {plan}…") } else { format!("Force plan {plan}…") };
            let w = ui.text.measure(&label, Face::Small).ceil() as i32;
            let b = Rect::new(body.x + ui.px(12.0), line.y, w + ui.px(4.0), line.h);
            ui.text.draw(c, (b.x, ui.text_y(b, Face::Small)), &label, Face::Small, t.accent_text, w + 1);
            l.force = b;
            let viewer = Rect::new(body.x, line.bottom(), body.w, body.bottom() - line.bottom());
            if let Some(a) = &self.parts[PartKind::Plans.i()].answer
                && let Some(col) = column(&a.view.set, "query_plan")
            {
                let key = ViewerKey { tab, run: Some(a.view.key().run), set: 0, row, col, rows: a.view.set.rows() };
                if self.viewer.cell_key() != Some(key) {
                    self.viewer.show_cell(key, &a.view.set, row, col, PLAN_BYTES);
                }
            }
            self.viewer.draw(c, ui, viewer);
            l.viewer = viewer;
        }
    }

    /// The plans of the chosen query, newest first: the plan, its runs, its average and longest
    /// run, its last run, and whether it is forced.
    pub fn plans_table(&self) -> Rows {
        let Some(a) = self.part(PartKind::Plans).answer.as_ref().filter(|a| a.query == self.chosen) else { return Rows::default() };
        let set = &a.view.set;
        let at = |name: &str| column(set, name);
        let (plan, runs, avg, longest, first, last, replica) =
            (at("plan_id"), at("runs"), at("avg_ms"), at("max_ms"), at("first_run"), at("last_run"), at("replica"));
        let Some(plan) = plan else { return Rows::default() };
        let mut cols = vec![Col::right("plan")];
        if replica.is_some() {
            cols.push(Col::left("replica"));
        }
        cols.extend([Col::right("runs"), Col::right("avg"), Col::right("longest"), Col::left("last run"), Col::fill("").key("forced")]);
        let mut order: Vec<u64> = (0..set.rows()).collect();
        let first_of = |row: u64| first.map(|c| text(set, row, c)).unwrap_or_default();
        order.sort_by_key(|&row| std::cmp::Reverse(first_of(row)));
        let rows = order
            .into_iter()
            .filter_map(|row| {
                let id = number(set, row, plan)? as i64;
                let n = |c: Option<usize>| c.and_then(|c| number(set, row, c)).unwrap_or(0.0);
                let mut cells = vec![Cell::num(id.to_string(), id as f64)];
                if let Some(c) = replica {
                    cells.push(Cell::text(text(set, row, c)));
                }
                let (r, v, m) = (n(runs), n(avg), n(longest));
                let last = last.map(|c| text(set, row, c)).unwrap_or_default();
                cells.extend([
                    Cell::num(thousands(r.max(0.0) as u64), r),
                    Cell::num(ms_text(v), v),
                    Cell::num(ms_text(m), m),
                    Cell::text(short_time(&last)),
                    Cell::text(if self.plan_forced(row) { "forced" } else { "" }).tone(Tone::Warn),
                ]);
                // By its row: a plan has one for each replica group where they are told apart.
                Some(Row { key: row as i64, cells })
            })
            .collect();
        Rows { cols, rows }
    }

    /// Whether the plan of Plans' row `row` is forced.
    pub fn plan_forced(&self, row: u64) -> bool {
        let Some(a) = &self.part(PartKind::Plans).answer else { return false };
        column(&a.view.set, "forced").is_some_and(|c| matches!(text(&a.view.set, row, c).as_str(), "true" | "1"))
    }

    fn draw_waits(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout) {
        let t = ui.theme;
        if self.server().is_some_and(|s| !s.has_waits()) {
            return draw_quiet(c, ui, body, "What a query waited for is kept from SQL Server 2017 on");
        }
        let chosen = self.chosen;
        let waiting = self.waiting_text(PartKind::Waits);
        let Some(a) = self.parts[PartKind::Waits.i()].answer.as_mut().filter(|a| a.query == chosen) else { return draw_quiet(c, ui, body, waiting) };
        let set = a.view.set.clone();
        if set.rows() == 0 {
            return draw_quiet(c, ui, body, "It waited for nothing in these hours");
        }
        let lh = ui.line_h(Face::Small) + ui.px(6.0);
        let lines = (set.rows() as i32).min(6);
        let chart_h = (body.h - lines * lh - ui.px(12.0)).max(body.h / 2);
        let chart = Rect::new(body.x + ui.px(4.0), body.y + ui.px(4.0), body.w - ui.px(8.0), chart_h - ui.px(4.0));
        a.view.chart.draw_bare(c, ui, chart, false);
        l.pane_chart = chart;
        let mut y = chart.bottom() + ui.px(6.0);
        for row in 0..set.rows() {
            if y + lh > body.bottom() {
                break;
            }
            let wait = text(&set, row, 0);
            let Some(guide) = page::wait_guide(&wait) else { continue };
            let x = body.x + ui.px(12.0);
            let w = ui.text.draw(c, (x, y), &format!("{wait}: "), Face::SmallBold, t.fg, body.w / 3);
            ui.text.draw(c, (x + w, y), guide, Face::Small, t.fg_muted, body.right() - x - w - ui.px(12.0));
            y += lh;
        }
    }

    fn draw_who(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let h = ui.px(26.0);
        let mut x = body.x + pad;
        let mut y = body.y + ui.px(8.0);
        let status = self.status().cloned();
        for w in WhoAsk::ALL {
            let label = w.label();
            let bw = ui.text.measure(label, Face::Small).ceil() as i32 + ui.px(20.0);
            if x + bw > body.right() - pad && x > body.x + pad {
                x = body.x + pad;
                y += h + ui.px(6.0);
            }
            let b = Rect::new(x, y, bw, h);
            let refused = status.as_ref().and_then(|s| who_refused(s, w)).is_some();
            let Part { answer, error } = self.part(PartKind::Who);
            let shown = if error.is_some() { self.who_asked } else { answer.as_ref().and_then(|a| a.who) };
            let asked = shown == who_question(w);
            boxed(c, ui, b, if asked && who_question(w).is_some() { t.sel_blur } else { t.chrome }, t.line);
            ui.text.draw(c, (b.x + ui.px(10.0), ui.text_y(b, Face::Small)), label, Face::Small, if refused { t.fg_faint } else { t.fg }, b.w);
            l.who.push((b, w));
            x = b.right() + ui.px(6.0);
        }
        y += h + ui.px(8.0);
        let r = Rect::new(body.x, y, body.w, body.bottom() - y);
        if let Some(e) = &self.part(PartKind::Who).error {
            return draw_error(c, ui, r.inset(pad, 0), e);
        }
        let Some(a) = self.part(PartKind::Who).answer.as_ref().filter(|a| a.query == self.chosen) else {
            let said = if self.asking(PartKind::Who) { "Asking…" } else { "Each asks the server when it is pressed" };
            return draw_quiet(c, ui, r, said);
        };
        let rows = generic_rows(&a.view);
        if rows.rows.is_empty() {
            return draw_quiet(c, ui, r, nobody(a.who, &a.view.sql));
        }
        if a.who == Some(OneQuery::LastSessions) {
            let note = "A hint: the open sessions whose last statement it was, as a session sends others after it";
            ui.text.draw(c, (body.x + pad, y), note, Face::Small, t.fg_muted, body.w - 2 * pad);
            y += ui.line_h(Face::Small) + ui.px(6.0);
        }
        let r = Rect::new(body.x, y, body.w, body.bottom() - y);
        l.who_table = table::draw(c, ui, r, &rows, &mut self.who, None, false, false);
    }

    /// A thin line moving across the top of a part that is asked again.
    fn sweep(&self, c: &mut Canvas, ui: &mut Ui, r: Rect) {
        let since = self.running_since().unwrap_or(ui.now);
        let ms = ui.now.saturating_duration_since(since).as_millis() % SWEEP_MS;
        let seg = (r.w / 4).max(1);
        let x = r.x - seg + ((r.w + seg) as u128 * ms / SWEEP_MS) as i32;
        let line = Rect::new(x, r.y, seg, r.h.max(1)).intersect(&r);
        c.fill(line, ui.theme.accent);
    }
}

/// One plan in the history: the intervals it first and last ran in, and the sum of its averages.
struct PlanRuns {
    plan: String,
    first: String,
    last: String,
    sum: f64,
    intervals: u32,
}

impl PlanRuns {
    fn average(&self) -> f64 {
        self.sum / f64::from(self.intervals)
    }
}

/// The newest of `plans` and the one whose place it took: the last to run before it. None where
/// an older one ran on beside it, past the interval the change fell in, or began with it.
fn replaced(plans: &[PlanRuns]) -> Option<(&PlanRuns, &PlanRuns)> {
    let new = plans.iter().max_by(|a, b| a.first.cmp(&b.first))?;
    let older = || plans.iter().filter(|p| p.plan != new.plan);
    if older().any(|p| p.first >= new.first || p.last > new.first) {
        return None;
    }
    Some((new, older().max_by(|a, b| a.last.cmp(&b.last))?))
}

/// What a run does of `m` against one with plan `old`, `ratio` times as much.
fn run_compared(m: Measure, ratio: f64, old: &str) -> String {
    let percent = (ratio * 100.0).round();
    let (more, less) = (ratio >= 1.5, ratio <= 1.0 / 1.5);
    let times = rounded(ratio);
    match m {
        Measure::Duration if more => format!("a run takes {times} times as long as with plan {old}"),
        Measure::Duration if less => format!("a run takes {percent} % of the time it took with plan {old}"),
        Measure::Duration => format!("a run takes about as long as with plan {old}"),
        Measure::Cpu if more => format!("a run uses {times} times as much CPU as with plan {old}"),
        Measure::Cpu if less => format!("a run uses {percent} % of the CPU it used with plan {old}"),
        Measure::Cpu => format!("a run uses about as much CPU as with plan {old}"),
        Measure::Reads if more => format!("a run reads {times} times as many pages as with plan {old}"),
        Measure::Reads if less => format!("a run reads {percent} % of the pages it read with plan {old}"),
        Measure::Reads => format!("a run reads about as many pages as with plan {old}"),
        Measure::Waits if more => format!("a run waits {times} times as long as with plan {old}"),
        Measure::Waits if less => format!("a run waits {percent} % of the time it waited with plan {old}"),
        Measure::Waits => format!("a run waits about as long as with plan {old}"),
    }
}

/// Why `status` cannot answer Who's button `w`.
pub(crate) fn who_refused(status: &kvero_core::query_store::Status, w: WhoAsk) -> Option<String> {
    match w {
        WhoAsk::Now => status.refuses_one(OneQuery::WhoNow),
        WhoAsk::Last => status.refuses_one(OneQuery::LastSessions),
        WhoAsk::Caught | WhoAsk::Catch => status.refuses_one(OneQuery::Caught),
        WhoAsk::Watch => status.refuses_watch(true),
    }
}

/// The question Who's button `w` asks on the page; `None` for those that open elsewhere.
pub(crate) fn who_question(w: WhoAsk) -> Option<OneQuery> {
    match w {
        WhoAsk::Now => Some(OneQuery::WhoNow),
        WhoAsk::Last => Some(OneQuery::LastSessions),
        WhoAsk::Caught => Some(OneQuery::Caught),
        WhoAsk::Watch | WhoAsk::Catch => None,
    }
}

/// A result's columns and rows as they are, for Who's answers.
impl StorePage {
    /// What a part with nothing to show says: that it is asked for, or that nothing asks for it
    /// (Esc dropped its statement), and how to ask.
    fn waiting_text(&self, k: PartKind) -> &'static str {
        if self.not_asked(k) { "Not asked: Ctrl+Enter asks" } else { "Asking…" }
    }

    /// Who's answer as its table shows it.
    pub fn who_rows(&self) -> Rows {
        self.part(PartKind::Who).answer.as_ref().filter(|a| a.query == self.chosen).map(|a| generic_rows(&a.view)).unwrap_or_default()
    }
}

/// What an answer of Who's without a row says, by its question (`sql` its text): that nobody runs
/// it is known, that nobody ran it is not.
pub(crate) fn nobody(who: Option<OneQuery>, sql: &str) -> &'static str {
    match who {
        Some(OneQuery::LastSessions) => explain_nobody(sql).unwrap_or("Cannot tell: no open session sent it last"),
        Some(OneQuery::Caught) => {
            "Nothing was caught: the event session that \"Catch every run…\" writes is not there or not started, or it has seen no run yet"
        }
        _ => "Nobody, as far as the server can tell",
    }
}

/// A result as the server gave it, those of its columns first that say who ([`WHO_FIRST`]).
/// Numbers are sorted as numbers, one that is missing below them all.
fn generic_rows(view: &ResultView) -> Rows {
    let set = &view.set;
    let columns = set.columns();
    let mut order: Vec<usize> = (0..columns.len()).collect();
    order.sort_by_key(|&i| WHO_FIRST.iter().position(|n| *n == columns[i].name).unwrap_or(WHO_FIRST.len()));
    let last = order.last().copied();
    let cols = order
        .iter()
        .map(|&i| match &columns[i] {
            c if Some(i) == last => Col::fill(&c.name),
            c if c.kind.is_numeric() => Col::right(&c.name),
            c => Col::left(&c.name),
        })
        .collect();
    let cell = |row: u64, i: usize| {
        let s = first_line(&text(set, row, i));
        if columns[i].kind.is_numeric() { Cell::num(s, number(set, row, i).unwrap_or(f64::NEG_INFINITY)) } else { Cell::text(s) }
    };
    let rows = (0..set.rows().min(500)).map(|row| Row { key: row as i64, cells: order.iter().map(|&i| cell(row, i)).collect() }).collect();
    Rows { cols, rows }
}

/// The measure's column head in the list.
fn measure_head(m: Measure) -> &'static str {
    match m {
        Measure::Duration => "total",
        Measure::Cpu => "CPU",
        Measure::Reads => "pages",
        Measure::Waits => "waited",
    }
}

/// Milliseconds as people read them: `172 ms`, `30.0 s`, `3.4 min`, `2.1 h`.
pub fn ms_text(ms: f64) -> String {
    let ms = ms.max(0.0);
    if ms < 1000.0 {
        format!("{} ms", ms.round())
    } else if ms < 60_000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else if ms < 3_600_000.0 {
        format!("{:.1} min", ms / 60_000.0)
    } else {
        format!("{:.1} h", ms / 3_600_000.0)
    }
}

/// A factor as a line says it: `59`, `2.5`.
fn rounded(v: f64) -> String {
    if v >= 10.0 { format!("{}", v.round()) } else { format!("{v:.1}") }
}

/// The text's first line that says something, without its indent.
fn first_line(s: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// `s` with each run of white space one space.
fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `s` in lines of at most `w` pixels, broken between words (a word longer than a line is cut
/// where it reaches the edge, when drawn).
fn wrap(ui: &mut Ui, s: &str, face: Face, w: i32) -> Vec<String> {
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
fn clock(s: &str, now: i64) -> String {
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
fn short_time(s: &str) -> String {
    s.get(..16).unwrap_or(s).to_string()
}

/// Seconds since 1970 of `t`.
fn unix(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The hours picked as their chip says them, in UTC as the chart's axis is: `14:00–15:00`, or
/// `14:00–now` where they reach `now`; with the day where that is not today or they are not
/// within one.
pub fn window_label(w: Window, now: i64) -> String {
    let (from, to, today) = (civil(w.from), civil(w.to), civil(now).0);
    let end = if w.to >= now - 60 {
        "now".to_string()
    } else if from.0 == to.0 || (w.to % 86_400 == 0 && w.to - w.from <= 86_400) {
        to.1.clone()
    } else {
        format!("{} {}", to.0, to.1)
    };
    let within = from.0 == to.0 || end == "now";
    let start = if within && from.0 == today { from.1 } else { format!("{} {}", from.0, from.1) };
    format!("{start}–{end}")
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
fn boxed(c: &mut Canvas, ui: &Ui, r: Rect, fill: u32, border: u32) {
    let radius = 4.0 * ui.scale;
    c.round_rect(r, radius, border);
    let one = ui.px(1.0).max(1);
    c.round_rect(r.inset(one, one), radius - 1.0, fill);
}

/// Where a line's ⋯ goes, at its right.
fn more_button(ui: &Ui, line: Rect, pad: i32) -> Rect {
    let w = ui.px(28.0);
    Rect::new(line.right() - pad - w, line.y + (line.h - ui.px(22.0)) / 2, w, ui.px(22.0))
}

fn draw_more(c: &mut Canvas, ui: &mut Ui, r: Rect) {
    let w = ui.text.measure("⋯", Face::Sans).ceil() as i32;
    ui.text.draw(c, (r.x + (r.w - w) / 2, ui.text_y(r, Face::Sans)), "⋯", Face::Sans, ui.theme.fg_muted, r.w);
}

/// A quiet line in the middle of a part with nothing to show, or a few where it is longer than
/// the part is wide.
fn draw_quiet(c: &mut Canvas, ui: &mut Ui, r: Rect, s: &str) {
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

/// The server's message where a part's answer would be, in lines.
fn draw_error(c: &mut Canvas, ui: &mut Ui, r: Rect, e: &str) {
    let face = Face::Small;
    let lh = ui.line_h(face) + ui.px(3.0);
    let mut y = r.y + ui.px(6.0);
    let lines: Vec<String> = e.lines().flat_map(|l| wrap(ui, l, face, r.w)).collect();
    for line in lines {
        if y + lh > r.bottom() {
            break;
        }
        ui.text.draw(c, (r.x, y), &line, face, ui.theme.error, r.w);
        y += lh;
    }
}
