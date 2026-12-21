//! Drawing the chosen query: its number, marks and the start of its text, and the tab that shows
//! of it: its history, its plans, what it waited for, who runs it, or all of its text.

use std::time::{Duration, SystemTime};

use kvero_core::driver::{Column, ColumnKind};
use kvero_core::query_store::page::{self, LIST_MOST, Measure, PageAsk};
use kvero_core::query_store::{OneQuery, Status, explain_nobody, replica_group};
use kvero_core::value::Cell as Value;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Face;
use kvero_ui::widgets::Ui;
use kvero_ui::widgets::chart::duration;
use kvero_ui::widgets::scrollbar::{GUTTER, Scrollbar};

use super::draw::{LINE, OUTDATED, amount, boxed, clock, collapse, draw_error, draw_more, draw_quiet, first_line, hours_label, more_button, short_time, wrap};
use super::layout::{PageLayout, WhoAsk};
use super::table::{self, Cell, Col, Row, Rows, Tone};
use super::{CLEARLY, ForceOffer, Pane, Part, PartKind, PlanRun, StorePage, column, compared, number, text};
use crate::fmt::{ago, thousands};
use crate::results::ResultView;
use crate::viewer::{ViewerKey, shown_as};

/// The logical height of the tabs.
const TABS: f32 = 30.0;
/// The longest the viewer shows of a plan's XML, and of a query's text.
const PLAN_BYTES: usize = 4 << 20;
/// The columns of Who's answers that come first: who it was, what holds it up and how much it
/// ran. The server's statement gives them among others that take more room than there is.
const WHO_FIRST: [&str; 11] =
    ["login_name", "request_ms", "wait_type", "blocking_session", "blocked_by", "runs", "total_ms", "max_ms", "ended_server_time", "program_name", "host_name"];
/// The rows of an answer of Who's that show at most.
const WHO_MOST: u64 = 500;
/// The category in which the threads of a parallel plan wait for each other.
const PARALLELISM: &str = "Parallelism";
/// The key of Plans' column its rows are sorted by.
const LAST_RUN: &str = "last run";

/// Where the history's plan changed, as the line over it says it.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanChange {
    pub said: String,
    /// A run takes clearly more with the new plan.
    pub worse: bool,
}

impl StorePage {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_query(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, l: &mut PageLayout, focused: bool, tab: u64, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        l.query = r;
        let Some(q) = self.chosen else {
            let said = if self.list_queries().is_empty() { "" } else { "Choose a query in the list" };
            return draw_quiet(c, ui, r, said);
        };
        self.remember_chosen();
        let not_listed = self.not_listed();
        let (sql, module) = match &self.known {
            Some((k, sql, module)) if *k == q => (sql.clone(), module.clone()),
            _ => (String::new(), None),
        };
        // Its number, procedure and marks, and at the right "Open its text".
        let head = Rect::new(r.x, r.y, r.w, ui.px(LINE + 2.0));
        let sy = ui.text_y(head, Face::Small);
        let mut right = head.right() - pad;
        if !sql.is_empty() {
            let label = "Open its text";
            let w = ui.text.measure(label, Face::Small).ceil() as i32;
            let b = Rect::new(right - w, head.y, w, head.h);
            ui.text.draw(c, (b.x, sy), label, Face::Small, t.accent_text, w + 1);
            l.open_text = b;
            right = b.x - ui.px(10.0);
        }
        let mut x = head.x + pad;
        let y = ui.text_y(head, Face::Bold);
        x += ui.text.draw(c, (x, y), &format!("Query {q}"), Face::Bold, if focused { t.fg } else { t.fg_muted }, r.w / 3) + ui.px(10.0);
        let marks = module.map(|m| (m, false)).into_iter().chain(self.chosen_marks()).chain(not_listed.map(|s| (s.to_string(), false)));
        for (mark, warns) in marks {
            let room = right - x;
            if room <= 0 {
                break;
            }
            x += ui.text.draw(c, (x, sy), &mark, Face::Small, if warns { t.warn } else { t.fg_muted }, room) + ui.px(10.0);
        }
        // The start of its text, in two lines; a click shows all of it.
        let face = Face::MonoSmall;
        let lh = ui.line_h(face) + ui.px(2.0);
        let width = r.w - 2 * pad;
        let mut lines = wrap(ui, &collapse(&sql), face, width);
        if lines.len() > 2 {
            lines.truncate(2);
            lines[1].push_str(" …");
        }
        let text_r = Rect::new(r.x, head.bottom(), r.w, lines.len().max(1) as i32 * lh + ui.px(4.0));
        for (i, line) in lines.iter().enumerate() {
            ui.text.draw(c, (r.x + pad, text_r.y + i as i32 * lh), line, face, t.fg, width);
        }
        if sql.is_empty() && not_listed.is_some() {
            // A query chosen on the chart that no list had yet: the text comes with the list.
            ui.text.draw(c, (r.x + pad, text_r.y), &no_text(), Face::Small, t.fg_muted, width);
        }
        l.query_text = text_r;
        let tabs = Rect::new(r.x, text_r.bottom() + ui.px(2.0), r.w, ui.px(TABS));
        self.draw_tabs(c, ui, tabs, l);
        let body = Rect::new(r.x, tabs.bottom(), r.w, (r.bottom() - tabs.bottom()).max(0));
        l.body = body;
        if let Some(k) = self.pane.part() {
            if self.asking(k) {
                self.sweep(c, ui, Rect::new(body.x, body.y, body.w, ui.px(2.0)));
            }
            // Who's message goes under its buttons, which ask again or something else.
            let part = self.part(k);
            if part.error.is_some() && self.pane != Pane::Who {
                return draw_error(c, ui, body.inset(pad, ui.px(8.0)), part);
            }
        }
        match self.pane {
            Pane::History => self.draw_history(c, ui, body, l, focused, now),
            Pane::Plans => self.draw_plans(c, ui, body, l, focused, tab, now),
            Pane::Waits => self.draw_waits(c, ui, body, l, now),
            Pane::Who => self.draw_who(c, ui, body, l, focused, now),
            Pane::Text => self.draw_text(c, ui, body, l, focused, q, &sql),
        }
    }

    fn draw_tabs(&mut self, c: &mut Canvas, ui: &mut Ui, tabs: Rect, l: &mut PageLayout) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        c.fill(Rect::new(tabs.x, tabs.bottom() - ui.px(1.0).max(1), tabs.w, ui.px(1.0).max(1)), t.line);
        let mut x = tabs.x + pad;
        let plans = self.plan_count();
        for p in Pane::ALL {
            let label = match p {
                Pane::Plans if plans > 0 => format!("Plans {plans}"),
                p => p.label().to_string(),
            };
            let w = ui.text.measure(&label, Face::Small).ceil() as i32 + ui.px(16.0);
            let b = Rect::new(x, tabs.y, w, tabs.h);
            let on = p == self.pane;
            let color = if on {
                t.fg
            } else if self.pane_refused(p).is_some() {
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
    }

    /// What a part with nothing to show says: that it is asked for, or that nothing asks for it
    /// (Esc dropped its statement), and how to ask.
    pub(super) fn waiting_text(&self, k: PartKind) -> &'static str {
        if self.not_asked(k) { "Not asked: Ctrl+Enter asks" } else { "Asking…" }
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

    // History ----------------------------------------------------------------------------------

    fn draw_history(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, focused: bool, now: i64) {
        let t = ui.theme;
        let chosen = self.chosen;
        let change = self.plan_change(now);
        let a = self.parts[PartKind::History.i()].answer.as_mut().filter(|a| a.query == chosen);
        let Some(a) = a else { return draw_quiet(c, ui, body, self.waiting_text(PartKind::History)) };
        if a.view.set.rows() == 0 {
            let said = format!("It did not run {}", hours_label(a.ask.span, None, now));
            return draw_quiet(c, ui, body, &said);
        }
        // The change comes first: it is what most look at the history for.
        let mut top = body.y + ui.px(4.0);
        if let Some(change) = change {
            let r = Rect::new(body.x, body.y + ui.px(2.0), body.w, ui.px(26.0));
            let x = r.x + ui.px(12.0);
            let link = "See its plans";
            let link_w = ui.text.measure(link, Face::Small).ceil() as i32;
            let room = r.w - ui.px(24.0) - link_w - ui.px(10.0);
            let color = if change.worse { t.warn } else { t.fg };
            let w = ui.text.draw(c, (x, ui.text_y(r, Face::SmallBold)), &change.said, Face::SmallBold, color, room);
            ui.text.draw(c, (x + w + ui.px(10.0), ui.text_y(r, Face::Small)), link, Face::Small, t.accent_text, link_w + 1);
            l.plan_change = Rect::new(x, r.y, w + ui.px(10.0) + link_w, r.h);
            top = r.bottom();
        }
        let chart = Rect::new(body.x + ui.px(4.0), top, body.w - ui.px(8.0), (body.bottom() - top).max(0));
        a.view.chart.draw_bare(c, ui, chart, focused);
        l.pane_chart = chart;
    }

    /// Where the history's plan changed: "Plan 9 since 13:40 UTC: a run takes 59 times as long as
    /// with plan 7", of its newest plan against the one before (`now`: seconds since 1970). Each
    /// replica has plans of its own, so they are compared within one: the primary first, another
    /// where nothing changed there, by its name. Nothing where plans ran side by side, as neither
    /// took the other's place.
    pub fn plan_change(&self, now: i64) -> Option<PlanChange> {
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
        let since = format!("Plan {}{of} since {} UTC", new.plan, clock(&new.first, now));
        // Plans knows how often each ran in an interval, which the history does not: where it is of
        // the same hours its averages are the better ones, and the two tabs say the same.
        let plans = self.plan_runs();
        let run = |plan: &str| {
            let same = |p: &&PlanRun| {
                p.plan.to_string() == plan && (p.replica == *replica || (replica.is_empty() && replica_group(&p.replica).is_none_or(|g| g == 1)))
            };
            plans.iter().find(same)
        };
        let mut ratio = (old.average() > 0.0).then(|| new.average() / old.average());
        if let (Some(new), Some(old)) = (run(&new.plan), run(&old.plan)) {
            // Plans of two variants run side by side, for other values: neither took the other's
            // place.
            if new.query != old.query {
                return None;
            }
            if self.shown_ask(PartKind::Plans) == (PageAsk { window: None, ..a.ask })
                && let Some((r, false)) = compared(new.amount, old.amount)
            {
                ratio = Some(r);
            }
        }
        let Some(ratio) = ratio.filter(|r| r.is_finite()) else { return Some(PlanChange { said: since, worse: false }) };
        Some(PlanChange { said: format!("{since}: {}", run_compared(a.ask.measure, ratio, &old.plan)), worse: ratio >= CLEARLY })
    }

    // Plans ------------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn draw_plans(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, focused: bool, tab: u64, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let rows = self.plans_table();
        if rows.rows.is_empty() {
            let said = if self.part(PartKind::Plans).answer.as_ref().is_some_and(|a| a.query == self.chosen) {
                "No plan of it is kept"
            } else {
                self.waiting_text(PartKind::Plans)
            };
            return draw_quiet(c, ui, body, said);
        }
        // What the numbers are of: they follow the measure and the hours, as the list's do.
        let line = Rect::new(body.x, body.y + ui.px(2.0), body.w, ui.px(24.0));
        ui.text.draw(c, (line.x + pad, ui.text_y(line, Face::Small)), &self.plans_title(now), Face::Small, t.fg_muted, line.w - 2 * pad);
        let rh = table::row_h(ui);
        // The bar under a table wider than the page takes a row's room, nearly.
        let under = if self.plans.sideways { ui.px(GUTTER) } else { 0 };
        let h = (rows.rows.len().min(5) as i32 + 1) * rh + under;
        let top = Rect::new(body.x, line.bottom(), body.w, h.min((body.bottom() - line.bottom()).max(0)));
        let shown = self.shown_plan();
        l.plans = table::draw(c, ui, top, &rows, &mut self.plans, shown.map(|(_, row)| row as i64), focused, focused);
        // What forcing would do, and the plan's steps.
        let line = Rect::new(body.x, top.bottom(), body.w, ui.px(28.0));
        if let Some(offer) = self.force_offer() {
            let label = offer.label();
            let w = ui.text.measure(&label, Face::Small).ceil() as i32;
            let b = Rect::new(body.x + pad, line.y, w + ui.px(4.0), line.h);
            ui.text.draw(c, (b.x, ui.text_y(b, Face::Small)), &label, Face::Small, t.accent_text, w + 1);
            l.force = b;
            if let Some((said, worse)) = self.offer_compared(&offer) {
                let x = b.right() + ui.px(10.0);
                ui.text.draw(c, (x, ui.text_y(line, Face::Small)), &said, Face::Small, if worse { t.warn } else { t.fg_muted }, line.right() - pad - x);
            }
        }
        let viewer = Rect::new(body.x, line.bottom(), body.w, (body.bottom() - line.bottom()).max(0));
        if let Some((plan, row)) = shown
            && let Some(a) = &self.parts[PartKind::Plans.i()].answer
            && let Some(col) = column(&a.view.set, "query_plan")
        {
            let key = ViewerKey { tab, run: Some(a.view.key().run), set: 0, row, col, rows: a.view.set.rows() };
            if self.viewer.cell_key() != Some(key) {
                self.viewer.set_caption(format!("Plan {plan}"));
                self.viewer.show_cell(key, &a.view.set, row, col, PLAN_BYTES);
            }
        }
        self.viewer.focused = focused;
        self.viewer.draw(c, ui, viewer);
        l.viewer = viewer;
    }

    /// What Plans' numbers are of: "Its plans by duration in the last 24 hours".
    pub fn plans_title(&self, now: i64) -> String {
        let ask = self.shown_ask(PartKind::Plans);
        let old = if self.outdated(PartKind::Plans) { OUTDATED } else { "" };
        format!("Its plans by {} {}{old}", ask.measure.word(), hours_label(ask.span, ask.window, now))
    }

    /// The plan offered against the other, as the line says it, and whether that speaks against
    /// it: "plan 9 takes 55 times as long".
    pub fn offer_compared(&self, offer: &ForceOffer) -> Option<(String, bool)> {
        let (other, ratio) = offer.against?;
        let m = self.shown_ask(PartKind::Plans).measure;
        let ever = if offer.ever { ", over all that is recorded" } else { "" };
        let more = |by: f64| takes(m, by);
        let (mut said, better, worse) = if ratio >= CLEARLY {
            (format!("plan {other} {}", more(ratio)), true, false)
        } else if ratio * CLEARLY <= 1.0 {
            let than = if ratio > 0.0 { "as" } else { "than" };
            (format!("it {} {than} plan {other}", more(1.0 / ratio)), false, true)
        } else {
            (format!("about the same as plan {other}"), false, false)
        };
        // By another measure than the duration, what that costs or saves in time.
        let longer = |by: f64| takes(Measure::Duration, by);
        let slower = offer.took.filter(|t| *t >= CLEARLY);
        if let Some(t) = slower {
            said.push_str(&if better { format!(", but plan {} {}", offer.plan, longer(t)) } else { format!(", and {}", longer(t)) });
        } else if let Some(t) = offer.took.filter(|t| *t * CLEARLY <= 1.0) {
            said.push_str(&if better { format!(", and {}", longer(1.0 / t)) } else { format!(", but plan {other} {}", longer(1.0 / t)) });
        }
        Some((format!("{said}{ever}"), worse || slower.is_some()))
    }

    /// The plans of the chosen query, the one that ran last first: the plan, its runs, its
    /// average and largest of the measure in the hours asked for, the average over all that is
    /// recorded where one of them did not run in those hours, its last run, and whether it is
    /// forced.
    pub fn plans_table(&self) -> Rows {
        let Some(a) = self.part(PartKind::Plans).answer.as_ref().filter(|a| a.query == self.chosen) else { return Rows::default() };
        let set = &a.view.set;
        let m = a.ask.measure;
        let at = |name: &str| column(set, name);
        let (Some(plan), runs, avg, most) = (at("plan_id"), at("runs"), at(m.history_column()), m.max_column().and_then(at)) else {
            return Rows::default();
        };
        let (last, replica) = (at("last_run"), at("replica"));
        let n = |row: u64, c: Option<usize>| c.and_then(|c| number(set, row, c));
        let ever = at("avg_ever").filter(|_| (0..set.rows()).any(|row| n(row, avg).is_none()));
        let forced = (0..set.rows()).any(|row| self.plan_forced(row));
        // Each variant of a query has plans of its own, for other values of a parameter.
        let variant = at("query_id").filter(|&c| (0..set.rows()).any(|row| number(set, row, c).map(|q| q as i64) != a.query));
        let took = (m != Measure::Duration).then(|| at(Measure::Duration.history_column())).flatten();
        let mut cols = vec![Col::right("Plan")];
        if variant.is_some() {
            cols.push(Col::right("Query").tip("The query it is a plan of: a variant the server keeps for some values of a parameter"));
        }
        if replica.is_some() {
            cols.push(Col::left("Replica"));
        }
        cols.extend([Col::right("Runs"), Col::right("Average").tip("What one run took of it on average in these hours")]);
        if most.is_some() {
            cols.push(Col::right(if m == Measure::Duration { "Longest" } else { "Most" }).key("most").tip("What the run that took the most of it took"));
        }
        if ever.is_some() {
            cols.push(Col::right("All time").tip("The average over all that is recorded, as a plan did not run in these hours"));
        }
        if took.is_some() {
            cols.push(Col::right("Duration").key("took").tip("How long a run took on average in these hours"));
        }
        if forced {
            cols.push(Col::left("Forced"));
        }
        cols.push(Col::fill("Last run (UTC)").key(LAST_RUN));
        let mut order: Vec<u64> = (0..set.rows()).collect();
        let last_of = |row: u64| last.map(|c| text(set, row, c)).unwrap_or_default();
        order.sort_by_key(|&row| std::cmp::Reverse(last_of(row)));
        // A plan that did not run in the hours has no number, and is sorted below them all.
        let cell = |v: Option<f64>, say: &dyn Fn(f64) -> String| v.map_or(Cell::num("–", f64::NEG_INFINITY), |v| Cell::num(say(v), v));
        let rows = order
            .into_iter()
            .filter_map(|row| {
                let id = number(set, row, plan)? as i64;
                let mut cells = vec![Cell::num(id.to_string(), id as f64)];
                if let Some(q) = variant.and_then(|c| number(set, row, c)) {
                    cells.push(Cell::num((q as i64).to_string(), q));
                }
                if let Some(c) = replica {
                    cells.push(Cell::text(text(set, row, c)));
                }
                let ran = n(row, runs).filter(|r| *r > 0.0);
                cells.push(cell(ran, &|v| thousands(v as u64)));
                cells.push(cell(n(row, avg), &|v| amount(m, v)));
                if most.is_some() {
                    cells.push(cell(n(row, most), &|v| amount(m, v)));
                }
                if ever.is_some() {
                    cells.push(cell(n(row, ever), &|v| amount(m, v)));
                }
                if took.is_some() {
                    cells.push(cell(n(row, took), &duration));
                }
                if forced {
                    cells.push(Cell::text(if self.plan_forced(row) { "forced" } else { "" }).tone(Tone::Warn));
                }
                cells.push(Cell::text(short_time(&last_of(row))));
                // By its row: a plan has one for each replica group where they are told apart.
                Some(Row { key: row as i64, cells })
            })
            .collect();
        Rows { cols, rows, order: Some((LAST_RUN, true)) }
    }

    /// Whether the plan of Plans' row `row` is forced.
    pub fn plan_forced(&self, row: u64) -> bool {
        let Some(a) = &self.part(PartKind::Plans).answer else { return false };
        column(&a.view.set, "forced").is_some_and(|c| matches!(text(&a.view.set, row, c).as_str(), "true" | "1"))
    }

    // Waits ------------------------------------------------------------------------------------

    /// The categories of Waits' answer, the one with the most first, each with its seconds; the
    /// waiting of a parallel plan's threads for each other last, as it is not counted.
    pub fn waits(&self) -> Vec<(String, f64)> {
        let Some(a) = self.part(PartKind::Waits).answer.as_ref().filter(|a| a.query == self.chosen) else { return Vec::new() };
        let set = &a.view.set;
        let mut waits: Vec<(String, f64)> = (0..set.rows()).map(|row| (text(set, row, 0), number(set, row, 1).unwrap_or(0.0))).collect();
        waits.sort_by_key(|w| w.0 == PARALLELISM);
        waits
    }

    /// What it waited for: each category with its time, its share as a bar, and what it means,
    /// which a chart has no room for.
    fn draw_waits(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, now: i64) {
        let t = ui.theme;
        if self.server().is_some_and(|s| !s.has_waits()) {
            return draw_quiet(c, ui, body, "What a query waited for is kept from SQL Server 2017 on");
        }
        let Some(ask) = self.part(PartKind::Waits).answer.as_ref().filter(|a| a.query == self.chosen).map(|a| a.ask) else {
            return draw_quiet(c, ui, body, self.waiting_text(PartKind::Waits));
        };
        let waits = self.waits();
        let hours = hours_label(ask.span, ask.window, now);
        if waits.is_empty() {
            return draw_quiet(c, ui, body, &format!("It waited for nothing {hours}"));
        }
        let pad = ui.px(12.0);
        let line = Rect::new(body.x, body.y + ui.px(2.0), body.w, ui.px(24.0));
        let old = if self.outdated(PartKind::Waits) { OUTDATED } else { "" };
        // The threads of a parallel plan wait for each other all the time, which holds nobody up:
        // the list and the plans leave that out, and so does the sum.
        let counted = || waits.iter().filter(|w| w.0 != PARALLELISM);
        let total: f64 = counted().map(|w| w.1).sum();
        let title = match (total > 0.0, counted().count() < waits.len()) {
            (true, false) => format!("It waited {} {hours}, all threads together{old}", duration(total * 1000.0)),
            (true, true) => format!("It waited {} {hours}, all threads together, without {PARALLELISM}{old}", duration(total * 1000.0)),
            _ => format!("Its threads waited only for each other {hours}{old}"),
        };
        ui.text.draw(c, (line.x + pad, ui.text_y(line, Face::Small)), &title, Face::Small, t.fg_muted, line.w - 2 * pad);
        let r = Rect::new(body.x, line.bottom(), body.w, (body.bottom() - line.bottom()).max(0));
        let gutter = ui.px(GUTTER);
        let width = r.w - 2 * pad - gutter;
        let (face, name_h, bar_h, gap) = (Face::Small, ui.line_h(Face::SmallBold) + ui.px(3.0), ui.px(6.0), ui.px(12.0));
        let lh = ui.line_h(face) + ui.px(2.0);
        let guides: Vec<Vec<String>> =
            waits.iter().map(|(wait, _)| page::wait_guide(wait).map_or(Vec::new(), |g| wrap(ui, &sentence(g), face, width))).collect();
        let under = ui.px(4.0);
        let height = |lines: usize| name_h + bar_h + under + lines as i32 * lh + gap;
        let content: i32 = ui.px(4.0) + guides.iter().map(|g| height(g.len())).sum::<i32>();
        self.waits_most = (content - r.h).max(0);
        self.waits_at = self.waits_at.clamp(0, self.waits_most);
        let clip = c.narrow_clip(r);
        let most = counted().map(|w| w.1).fold(0.0, f64::max);
        let (x, mut y) = (r.x + pad, r.y + ui.px(4.0) - self.waits_at);
        for ((wait, seconds), guide) in waits.iter().zip(&guides) {
            let h = height(guide.len());
            if y + h > r.y && y < r.bottom() {
                let time = duration(seconds * 1000.0);
                let own = wait == PARALLELISM;
                let said = if own || total <= 0.0 { format!("{time} · not counted") } else { format!("{time} · {}", percent(100.0 * seconds / total)) };
                let w = ui.text.measure(&said, face).ceil() as i32;
                ui.text.draw(c, (x, y), wait, Face::SmallBold, t.fg, width - w - ui.px(10.0));
                ui.text.draw(c, (x + width - w, y), &said, face, t.fg, w + 1);
                let bar = Rect::new(x, y + name_h, width, bar_h);
                c.fill(bar, t.line);
                let part = if most > 0.0 { (seconds / most).min(1.0) } else { 1.0 };
                c.fill(Rect::new(bar.x, bar.y, ((bar.w as f64 * part) as i32).max(ui.px(1.0)), bar.h), if own { t.fg_faint } else { t.accent });
                for (i, line) in guide.iter().enumerate() {
                    ui.text.draw(c, (x, bar.bottom() + under + i as i32 * lh), line, face, t.fg_muted, width);
                }
            }
            y += h;
        }
        c.set_clip(clip);
        let track = Rect::new(r.right() - gutter, r.y, gutter, r.h);
        l.waits_bar = Scrollbar::new(true, track, r.h, i64::from(content), i64::from(self.waits_at), i64::from(self.waits_most), ui.scale);
        if let Some(bar) = &l.waits_bar {
            bar.draw(c, t, ui.scale, self.waits_grab.is_some());
        }
    }

    // Who --------------------------------------------------------------------------------------

    /// Who's answer as its table shows it.
    pub fn who_rows(&self) -> Rows {
        self.part(PartKind::Who).answer.as_ref().filter(|a| a.query == self.chosen).map(|a| generic_rows(&a.view)).unwrap_or_default()
    }

    /// Who's buttons, those about this moment and those that look over a time, and the answer to
    /// the one pressed; before one is, what each does.
    fn draw_who(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, focused: bool, now: i64) {
        let t = ui.theme;
        let pad = ui.px(12.0);
        let h = ui.px(26.0);
        let (mut x, mut y) = (body.x + pad, body.y + ui.px(8.0));
        let status = self.status().cloned();
        let Part { answer, error, .. } = self.part(PartKind::Who);
        let shown = if error.is_some() { self.who_asked } else { answer.as_ref().and_then(|a| a.who) };
        for (group, over_time) in [("Now", false), ("Over time", true)] {
            let buttons: Vec<(WhoAsk, i32)> = WhoAsk::ALL
                .into_iter()
                .filter(|w| w.over_time() == over_time)
                .map(|w| (w, ui.text.measure(w.label(), Face::Small).ceil() as i32 + ui.px(20.0)))
                .collect();
            let group_w = ui.text.measure(group, Face::Small).ceil() as i32 + ui.px(8.0);
            // A group stays together where a line has room for it.
            let whole = group_w + buttons.iter().map(|b| b.1 + ui.px(6.0)).sum::<i32>();
            if x > body.x + pad && x + whole > body.right() - pad {
                (x, y) = (body.x + pad, y + h + ui.px(6.0));
            }
            let line = Rect::new(x, y, group_w, h);
            ui.text.draw(c, (x, ui.text_y(line, Face::Small)), group, Face::Small, t.fg_muted, group_w);
            x += group_w;
            for (w, bw) in buttons {
                if x + bw > body.right() - pad && x > body.x + pad + group_w {
                    (x, y) = (body.x + pad + group_w, y + h + ui.px(6.0));
                }
                let b = Rect::new(x, y, bw, h);
                let refused = status.as_ref().and_then(|s| who_refused(s, w)).is_some();
                let asked = shown.is_some() && shown == who_question(w);
                // The one Enter presses has the accent's border.
                let border = if focused && self.who_at == w { t.accent } else { t.line };
                boxed(c, ui, b, if asked { t.sel_blur } else { t.chrome }, border);
                ui.text.draw(c, (b.x + ui.px(10.0), ui.text_y(b, Face::Small)), w.label(), Face::Small, if refused { t.fg_faint } else { t.fg }, b.w);
                l.who.push((b, w));
                x = b.right() + ui.px(6.0);
            }
            x += ui.px(10.0);
        }
        y += h + ui.px(8.0);
        let r = Rect::new(body.x, y, body.w, (body.bottom() - y).max(0));
        let part = self.part(PartKind::Who);
        if part.error.is_some() {
            return draw_error(c, ui, r.inset(pad, 0), part);
        }
        let Some(a) = part.answer.as_ref().filter(|a| a.query == self.chosen) else {
            if self.asking(PartKind::Who) {
                return draw_quiet(c, ui, r, "Asking…");
            }
            return draw_who_guide(c, ui, r, status.as_ref());
        };
        let rows = generic_rows(&a.view);
        for (note, warns) in who_notes(a.who, a.at, now, a.view.set.rows()) {
            ui.text.draw(c, (body.x + pad, y), &note, Face::Small, if warns { t.warn } else { t.fg_muted }, body.w - 2 * pad);
            y += ui.line_h(Face::Small) + ui.px(6.0);
        }
        if rows.rows.is_empty() {
            let r = Rect::new(body.x, y, body.w, (body.bottom() - y).max(0));
            return draw_quiet(c, ui, r, nobody(a.who, &a.view.sql));
        }
        let r = Rect::new(body.x, y, body.w, (body.bottom() - y).max(0));
        l.who_table = table::draw(c, ui, r, &rows, &mut self.who, None, focused, false);
    }

    // Text -------------------------------------------------------------------------------------

    /// All of query `q`'s text `sql`, which can be selected and copied.
    #[allow(clippy::too_many_arguments)]
    fn draw_text(&mut self, c: &mut Canvas, ui: &mut Ui, body: Rect, l: &mut PageLayout, focused: bool, q: i64, sql: &str) {
        if sql.is_empty() {
            let said = if self.asking(PartKind::List) { "Asking…".to_string() } else { no_text() };
            return draw_quiet(c, ui, body, &said);
        }
        if self.text_of != Some((q, sql.len())) {
            let col = Column::new("query_sql_text", "nvarchar", ColumnKind::Text);
            self.text.show(None, Some(shown_as(&col, Value::Text(sql), PLAN_BYTES, false)));
            self.text_of = Some((q, sql.len()));
        }
        self.text.focused = focused;
        self.text.draw(c, ui, body);
        l.viewer = body;
    }
}

/// Why a query has no text here.
fn no_text() -> String {
    format!("Its text comes with the list, which has the {LIST_MOST} queries with the most, without the server's own")
}

/// What each of Who's buttons does, a line each, or why this login cannot use it.
fn draw_who_guide(c: &mut Canvas, ui: &mut Ui, r: Rect, status: Option<&Status>) {
    let t = ui.theme;
    let pad = ui.px(12.0);
    let face = Face::Small;
    let lh = ui.line_h(face) + ui.px(3.0);
    let name_w = WhoAsk::ALL.iter().map(|w| ui.text.measure(w.label(), Face::SmallBold).ceil() as i32).max().unwrap_or(0) + ui.px(12.0);
    let mut y = r.y + ui.px(4.0);
    for w in WhoAsk::ALL {
        let refused = status.and_then(|s| who_refused(s, w));
        let said = refused.as_ref().map_or_else(|| w.does().to_string(), |why| sentence(why));
        for (i, line) in wrap(ui, &said, face, r.w - 2 * pad - name_w).iter().enumerate() {
            if y + lh > r.bottom() {
                return;
            }
            if i == 0 {
                ui.text.draw(c, (r.x + pad, y), w.label(), Face::SmallBold, if refused.is_some() { t.fg_faint } else { t.fg }, name_w);
            }
            ui.text.draw(c, (r.x + pad + name_w, y), line, face, t.fg_muted, r.w - 2 * pad - name_w);
            y += lh;
        }
        y += ui.px(4.0);
    }
}

/// Why `status` cannot answer Who's button `w`.
pub(crate) fn who_refused(status: &Status, w: WhoAsk) -> Option<String> {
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

/// The lines over an answer of Who's to `who` that came at `at` with `rows` rows, each with whether
/// it warns: what kind of answer it is, how old where it is of a moment gone (`now`: seconds since
/// 1970), and that it has more rows than show.
pub(crate) fn who_notes(who: Option<OneQuery>, at: i64, now: i64, rows: u64) -> Vec<(String, bool)> {
    let mut notes = Vec::new();
    if who == Some(OneQuery::LastSessions) && rows > 0 {
        notes.push(("A hint: the open sessions whose last statement it was, as a session sends others after it".to_string(), false));
    }
    if now - at >= 60 {
        let time = |secs: i64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
        notes.push((format!("As it was {}: its button asks again", ago(time(at), time(now))), true));
    }
    if rows > WHO_MOST {
        notes.push((format!("The first {WHO_MOST} of {} rows: \"Open as query\" in the ⋯ has them all", thousands(rows)), false));
    }
    notes
}

/// What a column of Who's answers is called over it.
fn who_head(name: &str) -> String {
    let said = match name {
        "login_name" => "Login",
        "original_login_name" => "Logged in as",
        "host_name" => "Computer",
        "program_name" => "Program",
        "session_id" => "Session",
        "request_ms" => "Running for",
        "wait_type" => "Waits for",
        "blocking_session" => "Blocked by session",
        "blocked_by" => "Blocked by login",
        "blocked_by_program" => "Blocked by program",
        "ended_server_time" => "Ended (server's time)",
        "total_ms" => "Total",
        "max_ms" => "Longest",
        "query_id" => "Query",
        _ => return sentence(&name.replace('_', " ")),
    };
    said.to_string()
}

/// A result as the server gave it, those of its columns first that say who ([`WHO_FIRST`]), and
/// milliseconds as people read them. Numbers are sorted as numbers, one that is missing below
/// them all.
fn generic_rows(view: &ResultView) -> Rows {
    let set = &view.set;
    let columns = set.columns();
    let mut order: Vec<usize> = (0..columns.len()).collect();
    order.sort_by_key(|&i| WHO_FIRST.iter().position(|n| *n == columns[i].name).unwrap_or(WHO_FIRST.len()));
    let last = order.last().copied();
    let cols = order
        .iter()
        .map(|&i| {
            let (c, head) = (&columns[i], who_head(&columns[i].name));
            let col = match c {
                _ if Some(i) == last => Col::fill(&head),
                c if c.kind.is_numeric() => Col::right(&head),
                _ => Col::left(&head),
            };
            col.key(&c.name)
        })
        .collect();
    let cell = |row: u64, i: usize| {
        let s = first_line(&text(set, row, i));
        match number(set, row, i).filter(|_| columns[i].kind.is_numeric()) {
            Some(v) if columns[i].name.ends_with("_ms") => Cell::num(duration(v), v),
            Some(v) => Cell::num(s, v),
            None if columns[i].kind.is_numeric() => Cell::num(s, f64::NEG_INFINITY),
            None => Cell::text(s),
        }
    };
    let rows = (0..set.rows().min(WHO_MOST)).map(|row| Row { key: row as i64, cells: order.iter().map(|&i| cell(row, i)).collect() }).collect();
    // As their statements sort them: the longest, or the latest, first.
    let sorted = ["request_ms", "total_ms", "ended_server_time"].into_iter().find(|n| columns.iter().any(|c| c.name == *n));
    Rows { cols, rows, order: sorted.map(|n| (n, true)) }
}

/// `s` as a sentence begins.
fn sentence(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A share as a line says it: `59 %`, `<1 %`.
fn percent(v: f64) -> String {
    if v > 0.0 && v < 1.0 { "<1 %".to_string() } else { format!("{} %", v.round()) }
}

/// A factor as a line says it: `59`, `2.5`.
fn rounded(v: f64) -> String {
    if v >= 10.0 { v.round().to_string() } else { ((v * 10.0).round() / 10.0).to_string() }
}

impl ForceOffer {
    /// What its link and the menu call it, with whose plan it is where replicas are told apart.
    pub fn label(&self) -> String {
        let what = if self.forced { "Stop forcing plan" } else { "Force plan" };
        let of = if self.replica.is_empty() { String::new() } else { format!(" ({})", self.replica) };
        format!("{what} {}{of}…", self.plan)
    }
}

/// What a run does of `m`, `ratio` times as much.
fn takes(m: Measure, ratio: f64) -> String {
    let times = rounded(ratio);
    match m {
        Measure::Duration if ratio.is_infinite() => "takes far longer".to_string(),
        Measure::Cpu if ratio.is_infinite() => "uses far more CPU".to_string(),
        Measure::Reads if ratio.is_infinite() => "reads far more pages".to_string(),
        Measure::Waits if ratio.is_infinite() => "waits far longer".to_string(),
        Measure::Duration => format!("takes {times} times as long"),
        Measure::Cpu => format!("uses {times} times as much CPU"),
        Measure::Reads => format!("reads {times} times as many pages"),
        Measure::Waits => format!("waits {times} times as long"),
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
