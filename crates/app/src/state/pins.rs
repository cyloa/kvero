//! Pinning results into Local, refreshing pins, and the pins in the sidebar.

use std::time::Instant;

use kvero_core::driver::DbError;
use kvero_core::query::is_plain_read;
use kvero_engine::{Command, JobEnd, LOCAL_CONNECTION_ID, PinInfo, PinStage, RefreshId, RunId, TabId};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::pins::{PinForm, Pinning, suggest_name};
use crate::results::stale_note;
use crate::tab::{NoRerun, RunText};

use super::modal::confirmation;
use super::{AppState, Confirm, Modal};

/// What follows a refresh of pins sent to the engine, until its RefreshDone: for "Refresh all"
/// from a Local tab, the tab and the run of its query, which runs if every pin refreshed.
pub(super) type RefreshThen = Option<(TabId, RunId, RunText)>;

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
        let Some(r) = t.shown_or_last_result() else {
            if t.stale().is_some() {
                return self.note(stale_note("pin"), false, now);
            }
            return self.note("Run a query first: pinning runs its query again into Local", false, now);
        };
        let sql = match t.rerun_of(r) {
            Ok(sql) => sql.to_string(),
            Err(why) => return self.note(why.pin_note(), true, now),
        };
        let taken: Vec<String> = self.pins.iter().map(|p| p.name.clone()).collect();
        let name = suggest_name(t.engine(), &r.sql, &taken);
        let read = is_plain_read(t.engine(), &sql);
        let mut form = PinForm::new(t.id(), t.connection().id.clone(), &t.connection().name, sql, &name, read, t.is_protected());
        form.range = r.range;
        self.push_modal(host, Modal::Pin(Box::new(form)));
        if let Some(Modal::Pin(p)) = self.modals.last_mut() {
            p.focus_name(host);
        }
    }

    /// Re-runs pins from their sources; refreshing all from a Local tab runs its query after.
    /// A pin whose SQL does more than read does that again: it is asked about first.
    pub(super) fn refresh_pins(&mut self, host: &mut dyn Host, names: Vec<String>, now: Instant) {
        if self.pins.is_empty() {
            return self.note("Nothing is pinned yet", false, now);
        }
        let mut then = None;
        let t = self.tabs.active();
        if names.is_empty()
            && t.connection().id == LOCAL_CONNECTION_ID
            && !t.busy()
            && let Some(run) = t.run_text(true)
        {
            then = Some((t.id(), run));
        }
        let writes: Vec<String> = self
            .pins
            .iter()
            .filter(|p| names.is_empty() || names.contains(&p.name))
            .filter(|p| self.conns.get(&p.connection).is_some_and(|c| !is_plain_read(c.engine, &p.sql)))
            .map(|p| format!("{} (from {}): {}", p.name, p.connection_name, crate::prompts::sql_excerpt(&p.sql).lines().next().unwrap_or("")))
            .collect();
        if !writes.is_empty() {
            let dialog = confirmation(
                "Refresh by running these again?",
                &format!("Refreshing runs each pin's SQL again on its connection, and these do more than read:\n\n{}", writes.join("\n")),
                "Run them again",
                ButtonKind::Destructive,
            );
            return self.ask(host, dialog, Confirm::RefreshPins { names, then });
        }
        self.send_refresh(names, then);
    }

    pub(super) fn send_refresh(&mut self, names: Vec<String>, then: Option<(TabId, RunText)>) {
        let refresh = self.new_id();
        let then = then.map(|(tab, text)| (tab, self.new_id(), text));
        self.send(Command::RefreshPins { refresh, names, then: then.as_ref().map(|(tab, run, text)| (*tab, *run, text.sql.clone())) });
        // The engine runs the Local query only when every pin refreshed: RefreshDone says so.
        self.refreshes.insert(refresh, then);
    }

    /// The pinned tables, as they are after a change.
    pub(super) fn pins_changed(&mut self, pins: &[PinInfo]) {
        self.pins = pins.to_vec();
        self.rebuild_sidebar();
        // Local's tables are the pins: its schema tree and completion follow.
        self.schema_changed(LOCAL_CONNECTION_ID);
    }

    /// A pin or refresh started or got further; the sidebar shows it until it ends.
    pub(super) fn pin_progress(&mut self, name: &str, connection_name: &str, stage: PinStage) {
        match self.pinning.iter_mut().find(|j| j.name == name) {
            Some(j) => j.stage = stage,
            None => {
                self.pinning.push(Pinning { name: name.to_string(), connection_name: connection_name.to_string(), stage, cancelling: false });
                self.rebuild_sidebar();
            }
        }
    }

    /// A pin or refresh ended, with its rows or why not.
    pub(super) fn pin_done(&mut self, name: &str, end: &JobEnd<u64>, now: Instant) {
        if let Some(i) = self.pinning.iter().position(|j| j.name == name) {
            self.pinning.remove(i);
        }
        self.rebuild_sidebar();
        match end {
            JobEnd::Done(rows) => {
                // The Pins event before this one has the table as it now is, and the range it
                // was sent with.
                let pin = self.pins.iter().find(|p| p.name == name);
                let (range, exact) = (pin.and_then(|p| p.range), pin.map(|p| p.exact_columns.clone()).unwrap_or_default());
                self.note(crate::pins::pinned_note(name, *rows, range.as_ref(), &exact), false, now)
            }
            JobEnd::Cancelled => self.note(format!("Pinning {name} was cancelled"), false, now),
            JobEnd::Failed(e) => self.note(format!("Pinning {name} failed: {e}"), true, now),
        }
    }

    /// Refresh `refresh` ended. The Local query that waited for it runs now only if every pin
    /// refreshed.
    pub(super) fn refresh_done(&mut self, refresh: RefreshId, end: &JobEnd<()>, now: Instant) {
        let then = self.refreshes.remove(&refresh).flatten();
        match end {
            JobEnd::Done(()) => {
                if let Some((tab, run, text)) = then
                    && let Some(t) = self.tabs.get_mut(tab)
                {
                    t.sent(run, text);
                }
                self.note("Pins refreshed", false, now)
            }
            JobEnd::Cancelled => self.note("Refresh cancelled", false, now),
            JobEnd::Failed(e) => self.note(format!("Refresh failed: {e}"), true, now),
        }
    }

    /// The engine refused a pin before it started (`Event::PinRefused`: its name is still being
    /// pinned, or its source is Local). It ends no pin: one under way of that name goes on, so
    /// its row in Local and its cancel stay as they are; only the reason is said. Whether a new
    /// frame is wanted.
    pub(super) fn pin_refused(&mut self, name: &str, error: &DbError, now: Instant) -> bool {
        self.note(format!("Not pinned as {name}: {error}"), true, now);
        true
    }

    pub(super) fn is_pinning(&self, name: &str) -> bool {
        self.pinning.iter().any(|j| j.name == name)
    }

    /// Stops a pin or refresh under way. Its row says so until the engine reports the end.
    pub(super) fn cancel_pin(&mut self, name: &str) {
        if let Some(j) = self.pinning.iter_mut().find(|j| j.name == name) {
            j.cancelling = true;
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
        let dialog = confirmation(
            &format!("Drop the pinned table \"{name}\"?"),
            "Its rows go from Local. Pinning the query again brings them back.",
            "Drop",
            ButtonKind::Destructive,
        );
        self.ask(host, dialog, Confirm::DropPin(name.to_string()));
    }
}
