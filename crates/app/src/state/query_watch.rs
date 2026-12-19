//! The watch in the window (PLAN-QUERY-STORE.md section 5): the question before it starts, which
//! says whose names it records; the watch that runs, in the status bar whatever tab shows; what
//! it has seen so far, opened in a tab on Local; and why it ended, when nobody stopped it. The
//! engine does the looking and keeps what it saw among the pins ([`kvero_engine::PinInfo::watch`]).

use std::time::Instant;

use kvero_core::driver::{Engine, ErrorCode};
use kvero_core::query_store::{Server, explain_refusal, watch as watched};
use kvero_engine::{Command, LOCAL_CONNECTION_ID, TabId, WatchEnd, WatchEvent, WatchId, WatchRequest, Watched};
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::dialog::Body;
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::fmt::{running_duration, thousands};

use super::menu::{MenuCmd, Scope, item, scoped};
use super::modal::confirmation_paragraphs;
use super::pointer::StatusCmd;
use super::query_store::{CATCH, StoreOf};
use super::{AppState, Confirm, Modal};

/// The watch that runs, and what the last one that ended by itself left to say.
#[derive(Default)]
pub(super) struct Watch {
    running: Option<Running>,
    over: Option<Over>,
}

/// A watch the engine was asked for and has not ended.
struct Running {
    watch: WatchId,
    what: WatchRequest,
    /// The connection's name, as the sidebar has it.
    connection_name: String,
    since: Instant,
    /// The table of its samples in Local, once it looks.
    table: Option<String>,
    /// How many requests it saw.
    rows: u64,
    /// The tab it was started from and the version of its text then: what it saw first opens
    /// over that tab only while the user still reads there.
    from: (TabId, u64),
}

/// Why a watch is over that nobody stopped: it stays in the status bar until it is seen, as an
/// hour may pass before anyone looks.
struct Over {
    why: String,
    table: Option<String>,
}

/// "query 42 of shop", or "shop" for all that runs there.
fn watched_name(database: &str, query: Option<i64>) -> String {
    match query {
        Some(q) => format!("query {q} of {database}"),
        None => database.to_string(),
    }
}

/// The name of the tab that shows what a watch saw.
fn who_ran_name(database: &str, query: Option<i64>) -> String {
    match query {
        Some(q) => format!("Query {q}: who ran it"),
        None => format!("Who ran what in {database}"),
    }
}

impl Watch {
    /// What the watch that runs looks at.
    pub(super) fn running_name(&self) -> Option<String> {
        self.running.as_ref().map(|r| watched_name(&r.what.database, r.what.query))
    }

    /// The table in Local of the watch that runs, once it looks.
    pub(super) fn table(&self) -> Option<String> {
        self.running.as_ref().and_then(|r| r.table.clone())
    }

    /// Whether the watch that runs writes into Local's table `table`.
    pub(super) fn writes(&self, table: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.table.as_deref() == Some(table))
    }

    /// What the status bar says of it at `now`: the text, and whether it is bad news. Its clock
    /// goes on with the engine's looks, one a second.
    pub(super) fn line(&self, now: Instant) -> Option<(String, bool)> {
        match (&self.running, &self.over) {
            (Some(r), _) => {
                let name = watched_name(&r.what.database, r.what.query);
                let state = match r.table {
                    Some(_) => format!("{} · {} seen", running_duration(now.saturating_duration_since(r.since)), thousands(r.rows)),
                    None => "connecting…".to_string(),
                };
                Some((format!("watching {name} · {state}"), false))
            }
            (None, Some(o)) => Some((o.why.clone(), true)),
            (None, None) => None,
        }
    }
}

impl AppState {
    /// Asks before a watch of `query`, or of all that runs in `database`, starts: it records who
    /// worked when. There is nothing to choose: a look stands for a second whatever the query,
    /// and it runs until it is stopped.
    pub(super) fn ask_to_watch(&mut self, host: &mut dyn Host, of: &StoreOf, database: &str, server: Server, query: Option<i64>) {
        let Some(c) = self.store_connection(&of.connection) else { return };
        let (title, what) = match query {
            Some(q) => (format!("Watch who runs query {q}?"), format!("query {q} of {database}")),
            None => (format!("Watch who runs queries in {database}?"), format!("queries in {database}")),
        };
        let mut says = vec![
            format!(
                "Once a second Kvero looks up who runs {what} on {}, on a connection of its own, and keeps what it sees in Local. \
                 It runs until you stop it, for an hour at most.",
                c.name
            ),
            "This records people: their logins, the names of their computers and when they worked. It stays on this computer and goes when \
             Kvero closes, or when you drop it in the list of pins. Recording colleagues may need an agreement where you work."
                .to_string(),
        ];
        if let Some(old) = self.watch.running_name() {
            says.push(format!("The watch of {old} that runs now ends. What it saw stays."));
        }
        let dialog = confirmation_paragraphs(&title, says, "Start", ButtonKind::Primary);
        let what = WatchRequest { connection: of.connection.clone(), database: database.to_string(), query, server };
        self.ask(host, dialog, Confirm::Watch(Box::new(what)));
    }

    pub(super) fn start_watch(&mut self, what: WatchRequest, now: Instant) {
        let connection_name = self.store_connection(&what.connection).map(|c| c.name).unwrap_or_default();
        let watch = self.new_id();
        let t = self.tabs.active();
        let from = (t.id(), t.editor.field().version());
        self.watch = Watch { running: Some(Running { watch, what: what.clone(), connection_name, since: now, table: None, rows: 0, from }), over: None };
        self.send(Command::Watch { watch, what });
    }

    pub(super) fn stop_watch(&mut self) {
        if let Some(r) = &self.watch.running {
            self.send(Command::StopWatch { watch: r.watch });
        }
    }

    /// Something of watch `watch`. One that another took the place of has nothing more to say.
    pub(super) fn watch_event(&mut self, host: &mut dyn Host, watch: WatchId, event: &WatchEvent, now: Instant) -> bool {
        let Some(r) = self.watch.running.as_mut().filter(|r| r.watch == watch) else { return false };
        match event {
            WatchEvent::Started { table } => {
                (r.table, r.since) = (Some(table.clone()), now);
                true
            }
            WatchEvent::Sampled { rows, .. } => {
                let first = r.rows == 0 && *rows > 0;
                r.rows = *rows;
                let (table, from) = (r.table.clone().unwrap_or_default(), r.from);
                self.pins.watch_saw(&table, *rows);
                if first {
                    self.first_seen(host, &table, from, now);
                }
                true
            }
            WatchEvent::Ended(end) => {
                let Some(r) = self.watch.running.take() else { return false };
                self.watch_over(r, end, now);
                true
            }
        }
    }

    /// The watch saw its first request: what it saw opens beside the tab it was started from, if
    /// the user is still there and did nothing since. Elsewhere it would take the keyboard from
    /// what they do, and the status bar says it instead.
    fn first_seen(&mut self, host: &mut dyn Host, table: &str, from: (TabId, u64), now: Instant) {
        let t = self.tabs.active();
        let waits = (t.id(), t.editor.field().version()) == from && self.modals.is_empty() && self.menu.is_none() && !t.busy();
        if waits {
            return self.open_who_ran(host, table, now);
        }
        self.note("The watch saw the first run: click it here at the left for who ran it", false, now);
    }

    /// A watch ended. The user's own stop is said in passing; any other end stays to be read.
    fn watch_over(&mut self, r: Running, end: &WatchEnd, now: Instant) {
        let name = watched_name(&r.what.database, r.what.query);
        let why = match end {
            WatchEnd::Stopped => {
                let what = match r.rows {
                    0 => format!("The watch of {name} is over: it saw nobody"),
                    n => format!("The watch of {name} is over: {} seen, in Local as {}", thousands(n), r.table.as_deref().unwrap_or_default()),
                };
                return self.note(what, false, now);
            }
            WatchEnd::TimeUp => "its hour is up".to_string(),
            WatchEnd::ProfileChanged => format!("{} was changed", r.connection_name),
            WatchEnd::Failed(e) => {
                let number = if let Some(ErrorCode::Number(n)) = e.code { Some(n) } else { None };
                number.and_then(|n| explain_refusal(n, &e.message, r.what.server.azure)).unwrap_or_else(|| e.describe(Engine::Mssql))
            }
        };
        self.watch.over = Some(Over { why: format!("the watch of {name} ended: {why}"), table: r.table.filter(|_| r.rows > 0) });
    }

    /// "Catch every run…" for a watch of query `what.query` on `connection`: what a watch misses
    /// between two looks, the event session has. Nothing for a watch of all that runs.
    fn catch_entry(&self, connection: &str, what: &Watched) -> Option<Entry<MenuCmd>> {
        let query = what.query?;
        let c = self.store_connection(connection)?;
        let of = StoreOf::new(c.id.clone(), self.schemas.get(&c.id)?.database_key(Some(&what.database)), what.database.clone());
        Some(item(CATCH, "", MenuCmd::CatchWatched(of, query)))
    }

    /// A click on the watch in the status bar: its menu, over it.
    pub(super) fn watch_menu(&mut self) {
        let table = match (&self.watch.running, &self.watch.over) {
            (Some(r), _) => r.table.clone(),
            (None, Some(o)) => o.table.clone(),
            (None, None) => return,
        };
        let mut entries = Vec::new();
        if let Some(table) = table {
            entries.push(item("Who ran it", "", MenuCmd::WhoRan(table)));
        }
        if let Some(r) = &self.watch.running {
            entries.extend(self.catch_entry(&r.what.connection, &Watched { database: r.what.database.clone(), query: r.what.query }));
        }
        entries.push(match self.watch.running {
            Some(_) => item("Stop the watch", "", MenuCmd::StopWatch),
            None => item("Clear this message", "", MenuCmd::WatchRead),
        });
        // The status bar has room for its start only.
        if self.watch.running.is_none() {
            entries.insert(0, item("Read the whole message…", "", MenuCmd::WatchReason));
        }
        let segment = self.status.segments.iter().position(|s| s.action == Some(StatusCmd::Watch)).and_then(|i| self.status.rect(i));
        let at = segment.filter(|r| r.w > 0).unwrap_or_else(|| Rect::new(0, self.panes.layout.status.y, 0, 0));
        let gap = (2.0 * self.scale).round() as i32;
        self.menu = Some(Menu::with_flip(scoped(entries, |_| Scope::Window), (at.x, at.bottom()), (at.right(), at.y - gap)));
    }

    /// Shows why a watch ended, whole: an administrator's script may stand in it.
    pub(super) fn show_watch_reason(&mut self, host: &mut dyn Host) {
        let Some(over) = &self.watch.over else { return };
        let mut form = Form::new();
        form.add_button("Close", ButtonKind::Normal, ());
        let mut why = over.why.clone();
        why.replace_range(..1, &why[..1].to_uppercase());
        self.push_modal(host, Modal::Info(Box::new(FormDialog::message("The watch ended", Body::text(&why), form))));
    }

    /// The message that a watch ended was read.
    pub(super) fn watch_read(&mut self) {
        self.watch.over = None;
    }

    /// Who ran it, from the watch in Local's table `table`: the seconds of each login over time
    /// and in all, in a tab on Local. A tab that shows this watch already is run again.
    pub(super) fn open_who_ran(&mut self, host: &mut dyn Host, table: &str, now: Instant) {
        let Some(what) = self.pins.get(table).and_then(|p| p.watch.clone()) else {
            return self.note("What that watch saw is gone from Local", false, now);
        };
        let text = watched::who_ran_text(table);
        let open = self.tabs.iter().find(|t| t.connection().id == LOCAL_CONNECTION_ID && t.editor.text() == text).map(|t| t.id());
        if let Some(tab) = open {
            self.show_editor(host, tab);
            return self.run(host, true, now);
        }
        self.open_text_beside(host, kvero_engine::local_connection(), &who_ran_name(&what.database, what.query), &text, true, now);
    }

    /// The entries of a watch among the pins: it has no query to run again, so no refresh.
    pub(super) fn watch_pin_menu(&self, name: &str, upload: Entry<MenuCmd>) -> Vec<Entry<MenuCmd>> {
        let mut v = vec![item("Who ran it", "Enter", MenuCmd::WhoRan(name.to_string())), item("Query in a Local tab", "", MenuCmd::QueryPin(name.to_string()))];
        v.extend(self.pins.get(name).and_then(|p| self.catch_entry(&p.connection, p.watch.as_ref()?)));
        if self.watch.writes(name) {
            v.push(item("Stop the watch", "", MenuCmd::StopWatch));
        }
        v.extend([upload, Entry::Separator, Entry::Item(MenuItem::new("Drop…", "Delete").danger(), MenuCmd::DropPin(name.to_string()))]);
        v
    }
}
