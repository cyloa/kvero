//! Pinning results into Local, refreshing pins, and the pins in the sidebar.

use std::collections::HashMap;
use std::time::Instant;

use kvero_core::driver::DbError;
use kvero_core::query::is_plain_read;
use kvero_core::query_store::watch::texts_table;
use kvero_engine::{Command, JobEnd, LOCAL_CONNECTION_ID, PinInfo, PinStage, RefreshId, RunId, SessionId, TabId};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::pins::{PinForm, Pinning, suggest_name};
use crate::safety::no_where_in;
use crate::tab::{NoRerun, RunText};

use super::modal::confirmation;
use super::{AppState, Confirm, Modal};

/// What follows a refresh of pins once every pin refreshed: "Refresh all" from a Local tab runs
/// the tab's query again, as it was when the refresh was asked for, so that it reads the
/// refreshed pins.
#[derive(Clone, Debug)]
pub struct AfterRefresh {
    /// The Local tab the refresh was asked from.
    tab: TabId,
    /// Its session then. The query was written for Local: a tab switched to another connection
    /// since has another session, and the query does not run there.
    session: SessionId,
    /// The run whose results the tab showed then. A tab that ran another query since has moved
    /// on: the query would be refused next to the one running, or give up or replace its
    /// results for the text the tab had before.
    shown: Option<RunId>,
    /// The tab's whole text, as Run all takes it.
    text: RunText,
}

/// The pins in Local as the engine last reported them, those being made or refreshed, and the
/// refreshes that run a Local query after them. They stand apart from the window: what a pin's
/// progress, its end and its cancel do to what is under way, and which query a refresh runs
/// after it, is the same whoever shows them (PLAN-TUI section 3); the sidebar and the pin form
/// only read them.
#[derive(Default)]
pub(super) struct Pins {
    list: Vec<PinInfo>,
    /// Pins and refreshes under way, as the engine last reported them.
    under_way: Vec<Pinning>,
    /// The refreshes sent and not ended that run a Local query after them, by their number. The
    /// query is sent only once RefreshDone says every pin refreshed.
    after: HashMap<RefreshId, AfterRefresh>,
}

impl Pins {
    /// The pinned tables, as the engine last reported them.
    pub(super) fn list(&self) -> &[PinInfo] {
        &self.list
    }

    /// The pins and refreshes under way, each with how far it is.
    pub(super) fn under_way(&self) -> &[Pinning] {
        &self.under_way
    }

    /// Pin `name`, as the engine last reported it.
    pub(super) fn get(&self, name: &str) -> Option<&PinInfo> {
        self.list.iter().find(|p| p.name == name)
    }

    /// The pinned tables, as they are after a change. The engine counts what a watch saw when it
    /// is over; until then the window does ([`Pins::watch_saw`]).
    fn changed(&mut self, pins: &[PinInfo]) {
        let old = std::mem::replace(&mut self.list, pins.to_vec());
        for p in self.list.iter_mut().filter(|p| p.watch.is_some()) {
            p.rows = old.iter().find(|o| o.name == p.name).map_or(p.rows, |o| o.rows.max(p.rows));
        }
    }

    /// The watch that writes into `table` saw `rows` requests by now.
    pub(super) fn watch_saw(&mut self, table: &str, rows: u64) {
        if let Some(p) = self.list.iter_mut().find(|p| p.name == table) {
            p.rows = rows;
        }
    }

    /// Whether `name` is one of a watch's two tables, which no pin takes.
    pub(super) fn is_watch(&self, name: &str) -> bool {
        let is = |n: &str| n.eq_ignore_ascii_case(name.trim());
        self.list.iter().any(|p| p.watch.is_some() && (is(&p.name) || is(&texts_table(&p.name))))
    }

    /// A pin or refresh started or got further. Whether it is new: its row shows from now on.
    fn progress(&mut self, name: &str, connection_name: &str, stage: PinStage) -> bool {
        match self.under_way.iter_mut().find(|j| j.name == name) {
            Some(j) => {
                j.stage = stage;
                false
            }
            None => {
                self.under_way.push(Pinning { name: name.to_string(), connection_name: connection_name.to_string(), stage, cancelling: false });
                true
            }
        }
    }

    /// A pin or refresh ended, however it did.
    fn ended(&mut self, name: &str) {
        self.under_way.retain(|j| j.name != name);
    }

    /// Whether pin `name` is being made or refreshed.
    pub(super) fn is_pinning(&self, name: &str) -> bool {
        self.under_way.iter().any(|j| j.name == name)
    }

    /// Whether a pin under way would take the table `name` names: names are the same table
    /// whatever their case and the spaces around them, as in SQLite.
    pub(super) fn name_under_way(&self, name: &str) -> bool {
        self.under_way.iter().any(|j| j.name.trim().eq_ignore_ascii_case(name.trim()))
    }

    /// The user stops pin `name`: its row says so until the engine reports the end. Whether it
    /// was under way, so there is something to stop.
    fn cancel(&mut self, name: &str) -> bool {
        let Some(j) = self.under_way.iter_mut().find(|j| j.name == name) else { return false };
        j.cancelling = true;
        true
    }

    /// Refresh `refresh` was sent; `then` runs once it ended with every pin refreshed.
    fn refresh_sent(&mut self, refresh: RefreshId, then: Option<AfterRefresh>) {
        if let Some(then) = then {
            self.after.insert(refresh, then);
        }
    }

    /// Refresh `refresh` ended: what was to follow it, if anything.
    fn refresh_ended(&mut self, refresh: RefreshId) -> Option<AfterRefresh> {
        self.after.remove(&refresh)
    }
}

impl AppState {
    pub(super) fn open_pin(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        if t.connection().id == LOCAL_CONNECTION_ID {
            return self.note("This result is in Local already: CREATE TABLE … AS SELECT keeps it", false, now);
        }
        // Pinning runs the SQL again, on a session that is not read-only: not an MCP client's,
        // whether a result is there or not.
        if t.is_mcp() {
            return self.note(NoRerun::Mcp.pin_note(), true, now);
        }
        let r = match t.subject() {
            Ok(r) => r,
            Err(n) => return self.note(n.note("pin", "Run a query first: pinning runs its query again into Local"), false, now),
        };
        let sql = match t.rerun_of(r) {
            Ok(sql) => sql.to_string(),
            Err(why) => return self.note(why.pin_note(), true, now),
        };
        let taken: Vec<String> = self.pins.list().iter().map(|p| p.name.clone()).collect();
        let name = suggest_name(t.engine(), &r.sql, &taken);
        let writes = (!is_plain_read(t.engine(), &sql)).then(|| no_where_in(t.engine(), &sql));
        let mut form = PinForm::new(t.id(), t.connection().id.clone(), &t.connection().name, sql, &name, writes, t.is_protected());
        form.range = r.range;
        self.push_modal(host, Modal::Pin(Box::new(form)));
        if let Some(Modal::Pin(p)) = self.modals.last_mut() {
            p.focus_name(host);
        }
    }

    /// Re-runs pins from their sources; refreshing all from a Local tab runs its query after.
    /// A pin whose SQL does more than read does that again: it is asked about first. So is the
    /// tab's query when it would ask on its own ([`AppState::safety_question`]), here where the
    /// user is and not when the refresh is over: one question for both, and none after it.
    pub(super) fn refresh_pins(&mut self, host: &mut dyn Host, names: Vec<String>, now: Instant) {
        // A watch is no query to run again.
        if self.pins.list().iter().all(|p| p.watch.is_some()) {
            return self.note("Nothing is pinned yet", false, now);
        }
        let mut then = None;
        let t = self.tabs.active();
        if names.is_empty()
            && t.connection().id == LOCAL_CONNECTION_ID
            && !t.busy()
            && let Some(text) = t.run_text(true)
        {
            then = Some(AfterRefresh { tab: t.id(), session: t.session(), shown: t.run_id(), text });
        }
        let writes: Vec<String> = self
            .pins
            .list()
            .iter()
            .filter(|p| p.watch.is_none() && (names.is_empty() || names.contains(&p.name)))
            .filter(|p| self.conns.get(&p.connection).is_some_and(|c| !is_plain_read(c.engine, &p.sql)))
            .map(|p| {
                let mut line = format!("{} (from {}): {}", p.name, p.connection_name, crate::safety::sql_excerpt(&p.sql).lines().next().unwrap_or(""));
                let engine = self.conns.get(&p.connection).map(|c| c.engine);
                for l in engine.map(|e| no_where_in(e, &p.sql)).unwrap_or_default() {
                    line.push_str(&format!("\n{l}."));
                }
                line
            })
            .collect();
        let after = then.as_ref().and_then(|then| self.safety_question(t, &then.text.sql, Some(("Refresh the pins", "Refresh")), now));
        if !writes.is_empty() {
            let mut message = format!("Refreshing runs each pin's SQL again on its connection, and these do more than read:\n\n{}", writes.join("\n"));
            if let Some(card) = after {
                message.push_str(&format!("\n\nThen this tab's query runs. {}.", card.warnings.join(". ")));
            }
            let dialog = confirmation("Refresh by running these again?", &message, "Run them again", ButtonKind::Destructive);
            return self.ask(host, dialog, Confirm::RefreshPins { names, then });
        }
        if let Some(card) = after {
            return self.push_modal(host, Modal::Safety { card: Box::new(card), what: Confirm::RefreshPins { names, then } });
        }
        self.send_refresh(names, then);
    }

    pub(super) fn send_refresh(&mut self, names: Vec<String>, then: Option<AfterRefresh>) {
        let refresh = self.new_id();
        self.send(Command::RefreshPins { refresh, names });
        // The Local query waits for RefreshDone, which says whether every pin refreshed.
        self.pins.refresh_sent(refresh, then);
    }

    /// The pinned tables, as they are after a change.
    pub(super) fn pins_changed(&mut self, pins: &[PinInfo]) {
        self.pins.changed(pins);
        self.rebuild_sidebar();
        // Local's tables are the pins: its schema tree and completion follow.
        self.schema_changed(LOCAL_CONNECTION_ID);
    }

    /// A pin or refresh started or got further; the sidebar shows it until it ends.
    pub(super) fn pin_progress(&mut self, name: &str, connection_name: &str, stage: PinStage) {
        if self.pins.progress(name, connection_name, stage) {
            self.rebuild_sidebar();
        }
    }

    /// A pin or refresh ended, with its rows or why not.
    pub(super) fn pin_done(&mut self, name: &str, end: &JobEnd<u64>, now: Instant) {
        self.pins.ended(name);
        self.rebuild_sidebar();
        match end {
            JobEnd::Done(rows) => {
                // The Pins event before this one has the table as it now is, and the range it
                // was sent with.
                let pin = self.pins.get(name);
                let (range, exact) = (pin.and_then(|p| p.range), pin.map(|p| p.exact_columns.clone()).unwrap_or_default());
                self.note(crate::pins::pinned_note(name, *rows, range.as_ref(), &exact), false, now)
            }
            JobEnd::Cancelled => self.note(format!("Pinning {name} was cancelled"), false, now),
            JobEnd::Failed(e) => self.note(format!("Pinning {name} failed: {e}"), true, now),
        }
    }

    /// Refresh `refresh` ended. The Local query that waited for it runs now only if every pin
    /// refreshed, and only in the tab and session it was asked from, where nothing ran since.
    pub(super) fn refresh_done(&mut self, refresh: RefreshId, end: &JobEnd<()>, now: Instant) {
        let then = self.pins.refresh_ended(refresh);
        match end {
            JobEnd::Done(()) => match then.and_then(|then| self.run_after_refresh(then)) {
                None => self.note("Pins refreshed", false, now),
                // The user asked for the query with the refresh: its not running is said.
                Some(why) => self.note(format!("Pins refreshed; the Local query did not run: {why}"), false, now),
            },
            JobEnd::Cancelled => self.note("Refresh cancelled", false, now),
            JobEnd::Failed(e) => self.note(format!("Refresh failed: {e}"), true, now),
        }
    }

    /// Sends the Local query that waited for a refresh that worked, as any run of the tab's: to
    /// its grid, cut into batches as Run all cuts them, with the tab's time range (Local has
    /// none). Why it was not sent, if it was not.
    fn run_after_refresh(&mut self, then: AfterRefresh) -> Option<&'static str> {
        let Some(t) = self.tabs.get(then.tab) else { return Some("its tab was closed") };
        if t.session() != then.session {
            return Some("its tab changed connection since");
        }
        if t.run_id() != then.shown || t.run_waits() {
            return Some("its tab ran another query since");
        }
        self.send_run(then.tab, then.text);
        None
    }

    /// The engine refused a pin before it started (`Event::PinRefused`: its name is still being
    /// pinned, or its source is Local). It ends no pin: one under way of that name goes on, so
    /// its row in Local and its cancel stay as they are; only the reason is said. Whether a new
    /// frame is wanted.
    pub(super) fn pin_refused(&mut self, name: &str, error: &DbError, now: Instant) -> bool {
        self.note(format!("Not pinned as {name}: {error}"), true, now);
        true
    }

    /// Stops a pin or refresh under way. Its row says so until the engine reports the end.
    pub(super) fn cancel_pin(&mut self, name: &str) {
        if self.pins.cancel(name) {
            self.send(Command::CancelPin { name: name.to_string() });
        }
    }

    pub(super) fn query_pin(&mut self, host: &mut dyn Host, name: &str) {
        let tab = self.local_tab(host);
        let q = format!("SELECT * FROM {};", kvero_core::driver::Engine::Sqlite.quote_ident(name));
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let ed = &mut t.editor;
        let text = ed.text();
        if text.trim().is_empty() {
            ed.set_text(&q);
        } else {
            let end = ed.field().end();
            ed.field_mut().set_cursor(end);
            ed.insert(&format!("\n{q}"));
        }
        let end = ed.field().end();
        ed.field_mut().set_cursor(end);
    }

    pub(super) fn confirm_drop(&mut self, host: &mut dyn Host, name: &str) {
        let says = match self.pins.get(name).is_some_and(|p| p.watch.is_some()) {
            true if self.watch.writes(name) => "The watch that writes into it ends, and what it saw goes from Local.",
            true => "What the watch saw goes from Local. Nothing brings it back.",
            false => "Its rows go from Local. Pinning the query again brings them back.",
        };
        let dialog = confirmation(&format!("Drop the pinned table \"{name}\"?"), says, "Drop", ButtonKind::Destructive);
        self.ask(host, dialog, Confirm::DropPin(name.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin's row shows once, at its first progress, and follows its stage until it ends; its
    /// name is taken while it is under way, whatever its case and the spaces around it.
    #[test]
    fn a_pin_under_way_shows_once_and_goes_as_it_ends() {
        let mut p = Pins::default();
        assert!(p.progress("orders", "erp", PinStage::Connecting), "a new row");
        assert!(!p.progress("orders", "erp", PinStage::Rows(10)), "the same row");
        assert_eq!(p.under_way().len(), 1);
        assert_eq!(p.under_way()[0].stage, PinStage::Rows(10));
        assert!(p.is_pinning("orders") && !p.is_pinning("Orders"));
        assert!(p.name_under_way(" ORDERS "));
        p.ended("orders");
        assert!(p.under_way().is_empty() && !p.name_under_way("orders"));
    }

    /// Only a pin under way can be stopped; its row says so until it ends.
    #[test]
    fn only_a_pin_under_way_is_cancelled() {
        let mut p = Pins::default();
        assert!(!p.cancel("orders"));
        p.progress("orders", "erp", PinStage::Running);
        p.progress("lines", "erp", PinStage::Running);
        assert!(p.cancel("orders"));
        let cancelling: Vec<bool> = p.under_way().iter().map(|j| j.cancelling).collect();
        assert_eq!(cancelling, [true, false]);
    }

    /// What follows a refresh is handed back once, at the end of that refresh only.
    #[test]
    fn a_refresh_hands_back_what_follows_it_once() {
        let mut p = Pins::default();
        let then = AfterRefresh { tab: 3, session: 4, shown: None, text: RunText::internal("SELECT * FROM orders") };
        p.refresh_sent(7, Some(then));
        p.refresh_sent(8, None);
        assert!(p.refresh_ended(8).is_none());
        let after = p.refresh_ended(7).expect("the Local query");
        assert_eq!((after.tab, after.session), (3, 4));
        assert!(p.refresh_ended(7).is_none());
    }
}
