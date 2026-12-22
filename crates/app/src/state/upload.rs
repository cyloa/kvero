//! Uploads (PLAN-UPLOAD): the pickers and the dialog opened, the dialog's buttons, the engine's
//! events of an upload, and the temporary tables a tab's session holds: listed in the schema
//! tree and offered by completion, checked again after a run that drops or discards, dropped
//! and uploaded again from the tree.

use std::time::Instant;

use kvero_core::driver::Engine;
use kvero_core::query::may_drop_tables;
use kvero_core::upload::statement::{Block, has_distinct_from, statement_block};
use kvero_core::upload::{source_statement, target_problem};
use kvero_engine::{Command, JobEnd, LOCAL_CONNECTION_ID, TabId, UploadEvent, UploadId, UploadSource, Uploaded};
use kvero_ui::widgets::palette::{Palette, PaletteItem};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::fmt::thousands;
use crate::tab::{Activity, QueryTab};
use crate::upload::{Again, Decided, Phase, PickOption, Target, Temporary, UploadButton, UploadForm, UploadPick, pin_label, pin_sql, uploaded_note};

use super::modal::confirmation;
use super::{AppState, Confirm, Modal};

/// An upload cancelled while it ran. One that had finished before the cancel came still made
/// its table, which is dropped when its end arrives.
pub(super) struct CancelledUpload {
    upload: UploadId,
    /// The tab whose session the table was made in.
    tab: TabId,
    /// The temporary table's name in that session.
    table: String,
}

/// Whether tab `t` can take an upload, or why not: a tab of the user's on a server connection
/// that can make tables.
fn target_refusal(t: &QueryTab) -> Option<String> {
    if t.is_mcp() {
        return Some("An MCP tab takes no upload: its session is read-only".into());
    }
    if t.connection().id == LOCAL_CONNECTION_ID {
        return Some("The rows are in Local already".into());
    }
    target_problem(t.engine(), t.connection().read_only)
}

impl AppState {
    /// Ctrl+Shift+L: from a Local tab its result goes to a target picked; into a server tab come
    /// the rows of a pin or a Local tab's result picked.
    pub(super) fn open_upload(&mut self, host: &mut dyn Host, now: Instant) {
        if self.tabs.active().connection().id == LOCAL_CONNECTION_ID {
            self.upload_to(host, now);
        } else {
            self.upload_from(host, now);
        }
    }

    /// "Upload to…" in a Local tab: the result that shows (or the last one) goes to a target
    /// picked.
    pub(super) fn upload_to(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        let r = match t.subject() {
            Ok(r) => r,
            Err(n) => return self.note(n.note("upload", "Run a Local query first: its rows are what is uploaded"), false, now),
        };
        let sql = r.rerun_sql().to_string();
        if let Err(why) = source_statement(&sql) {
            return self.note(why, true, now);
        }
        let source = UploadSource { tab: Some(t.id()), sql };
        let label = format!("the result of {}", self.tab_label(t.id()).unwrap_or_default());
        self.pick_target(host, source, &label, now);
    }

    /// The target picker for the rows of `source`: the open tabs of server connections, then
    /// the connections, each of which opens in a new tab.
    fn pick_target(&mut self, host: &mut dyn Host, source: UploadSource, label: &str, now: Instant) {
        let mut items = Vec::new();
        let mut options = Vec::new();
        let option = |target| PickOption { source: source.clone(), source_label: label.to_string(), target };
        let labels = self.tabs.labels();
        for (t, (name, connection)) in self.tabs.iter().zip(labels).filter(|(t, _)| target_refusal(t).is_none()) {
            items.push(PaletteItem::new(&name, &format!("{connection} · open tab")));
            options.push(option(Target::Tab(t.id())));
        }
        let live = self.tabs.live();
        for c in self.conns.profiles().iter().filter(|c| c.engine != Engine::AzureLogs) {
            let look = crate::colors::look(&self.theme, c);
            let secondary = if c.read_only { "read-only: copy as a VALUES table instead" } else { "in a new tab" };
            items.push(PaletteItem {
                color: Some(look.dot(self.theme.fg_faint)),
                hollow: !live.contains(&c.id.as_str()),
                ..PaletteItem::new(&c.name, secondary)
            });
            options.push(option(Target::Connection(c.id.clone())));
        }
        if options.is_empty() {
            return self.note("There is no server connection to upload to: add one first", false, now);
        }
        let palette = Palette::new(items, &format!("Upload {label} to…"));
        self.push_modal(host, Modal::UploadPick(Box::new(UploadPick { palette: Box::new(palette), options })));
    }

    /// "Upload from Local…" in a server tab: a pin or a Local tab's result picked comes into it.
    pub(super) fn upload_from(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        if let Some(why) = target_refusal(t) {
            return self.note(why, false, now);
        }
        let target = Target::Tab(t.id());
        let into = self.tab_label(t.id()).unwrap_or_default();
        let labels = self.tabs.labels();
        let mut items = Vec::new();
        let mut options = Vec::new();
        for p in self.pins.list() {
            items.push(PaletteItem::new(&p.name, &format!("pin · {} rows from {}", thousands(p.rows), p.connection_name)));
            options.push(PickOption { source: UploadSource { tab: None, sql: pin_sql(&p.name) }, source_label: pin_label(&p.name), target: target.clone() });
        }
        for (l, (name, connection)) in self.tabs.iter().zip(labels).filter(|(l, _)| l.connection().id == LOCAL_CONNECTION_ID && !l.is_mcp()) {
            let Some(r) = l.shown_or_last_result() else { continue };
            let sql = r.rerun_sql().to_string();
            if source_statement(&sql).is_err() {
                continue;
            }
            let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            items.push(PaletteItem::new(&name, &format!("Local tab · {line}")));
            options.push(PickOption {
                source: UploadSource { tab: Some(l.id()), sql },
                source_label: format!("the result of {name} ({connection})"),
                target: target.clone(),
            });
        }
        if options.is_empty() {
            return self.note("Nothing in Local to upload: pin a result, or run a query in a Local tab", false, now);
        }
        let palette = Palette::new(items, &format!("Upload into {into} from…"));
        self.push_modal(host, Modal::UploadPick(Box::new(UploadPick { palette: Box::new(palette), options })));
    }

    /// "Upload…" on a pin: into the active tab when `here` ("Upload into this tab…") and it
    /// still takes uploads, else to a target picked ("Upload to…", whatever tab shows by now).
    pub(super) fn upload_pin(&mut self, host: &mut dyn Host, name: &str, here: bool, now: Instant) {
        let source = UploadSource { tab: None, sql: pin_sql(name) };
        let t = self.tabs.active();
        if here && target_refusal(t).is_none() {
            let tab = t.id();
            return self.start_upload(host, source, &pin_label(name), tab, None, now);
        }
        self.pick_target(host, source, &pin_label(name), now);
    }

    /// A line of a picker was chosen: the dialog opens over the target tab, a new one for a
    /// connection.
    pub(super) fn upload_picked(&mut self, host: &mut dyn Host, o: PickOption, now: Instant) {
        let tab = match o.target {
            Target::Tab(tab) if self.tabs.get(tab).is_some() => tab,
            Target::Tab(_) => return self.note("That tab was closed", false, now),
            Target::Connection(id) => {
                let Some(conn) = self.conns.get(&id) else { return };
                if let Some(why) = target_problem(conn.engine, conn.read_only) {
                    return self.note(why, false, now);
                }
                self.conns.touch(&id);
                self.show_new_tab(host, conn)
            }
        };
        self.start_upload(host, o.source, &o.source_label, tab, None, now);
    }

    /// Asks the engine to copy and measure the rows of `source` for tab `tab`, and opens the
    /// dialog over that tab, which shows.
    fn start_upload(&mut self, host: &mut dyn Host, source: UploadSource, label: &str, tab: TabId, again: Option<Again>, now: Instant) {
        let Some(t) = self.tabs.get(tab) else { return };
        if let Some(why) = target_refusal(t) {
            return self.note(why, false, now);
        }
        if self.tabs.active().id() != tab {
            self.activate(host, tab);
        }
        let upload = self.new_id();
        let Some(t) = self.tabs.get(tab) else { return };
        let mut f = UploadForm::new(upload, tab, t.connection().clone(), source.clone(), label, again);
        f.version = t.info().and_then(|i| i.server_version.clone());
        f.set_paused(t.activity() == Activity::Paused);
        // A pin goes back to a server of its source's engine with its source's types.
        if source.tab.is_none()
            && let Some(p) = self.pins.list().iter().find(|p| pin_sql(&p.name) == source.sql)
            && self.conns.get(&p.connection).is_some_and(|c| c.engine == f.target.engine)
        {
            f.source_types = p.columns.iter().map(|c| (c.name.clone(), c.type_name.clone())).collect();
        }
        self.send(Command::PrepareUpload { upload, source, target: tab });
        self.push_modal(host, Modal::Upload(Box::new(f)));
    }

    /// The upload dialog of upload `upload`, wherever it is among the modals, and its place.
    fn upload_form(&mut self, upload: UploadId) -> Option<(usize, &mut UploadForm)> {
        self.modals.iter_mut().enumerate().find_map(|(i, m)| match m {
            Modal::Upload(f) if f.upload == upload => Some((i, f.as_mut())),
            _ => None,
        })
    }

    /// Takes the upload dialog at place `at` among the modals away.
    fn close_upload(&mut self, host: &mut dyn Host, at: usize) -> Option<Box<UploadForm>> {
        match self.remove_modal(host, at) {
            Some(Modal::Upload(f)) => Some(f),
            _ => None,
        }
    }

    /// An event of upload `upload`. One whose dialog was closed (cancelled) is over already.
    pub(super) fn upload_event(&mut self, host: &mut dyn Host, upload: UploadId, ev: &UploadEvent, now: Instant) -> bool {
        let on_top = matches!(self.modals.last(), Some(Modal::Upload(f)) if f.upload == upload);
        let Some((at, f)) = self.upload_form(upload) else { return self.upload_after_cancel(upload, ev) };
        match ev {
            UploadEvent::Prepared(Ok(p)) => {
                f.prepared(p);
                if on_top {
                    f.focus_name(host);
                }
                // The table an upload done again was for is read at once.
                if let Some(table) = f.table_to_read() {
                    self.send(Command::UploadTargetTable { upload, table });
                }
            }
            UploadEvent::Prepared(Err(e)) => {
                self.close_upload(host, at);
                self.note(format!("Upload: {}", e.message), true, now);
            }
            UploadEvent::TargetTable { table, result } => {
                match result {
                    Ok(columns) => f.target_read(table, columns.clone()),
                    Err(e) => f.target_failed(table, &e.message),
                }
                if on_top {
                    f.focus_table(host);
                }
            }
            UploadEvent::Refused(e) => {
                f.refused(&e.message);
                if on_top {
                    f.refocus(host);
                }
            }
            UploadEvent::Progress(stage) => f.progress(*stage),
            UploadEvent::Done(end) => self.upload_done(host, at, end, now),
        }
        true
    }

    /// The end of an upload whose dialog was cancelled while it ran. One that had finished before
    /// the cancel reached the engine made its table all the same: it is dropped, as the cancel
    /// said it would be.
    fn upload_after_cancel(&mut self, upload: UploadId, ev: &UploadEvent) -> bool {
        let UploadEvent::Done(end) = ev else { return false };
        let Some(i) = self.cancelled_uploads.iter().position(|c| c.upload == upload) else { return false };
        let CancelledUpload { tab, table, .. } = self.cancelled_uploads.remove(i);
        if end.is_done() && self.tabs.get(tab).is_some() {
            self.send(Command::DropTemporary { tab, name: table });
        }
        false
    }

    /// A button of the upload dialog on top, Esc as its Cancel.
    pub(super) fn upload_button(&mut self, host: &mut dyn Host, b: UploadButton, now: Instant) {
        let Some(Modal::Upload(f)) = self.modals.last_mut() else { return };
        let upload = f.upload;
        match b {
            UploadButton::Cancel => {
                let running = matches!(f.phase(), Phase::Uploading(_));
                // The engine drops what it made, the copy in Local and a partial table; its end
                // comes to no dialog.
                if running && let Some(d) = &f.sent {
                    let (tab, table) = (f.tab, d.spec.name.clone());
                    self.cancelled_uploads.push(CancelledUpload { upload, tab, table });
                }
                self.send(Command::CancelUpload { upload });
                self.pop_modal(host);
                if running {
                    self.note("The upload was cancelled: what it made is dropped", false, now);
                }
            }
            UploadButton::Match => {
                if let Some(table) = f.table_to_read() {
                    self.send(Command::UploadTargetTable { upload, table });
                }
            }
            UploadButton::Upload => {
                if f.phase() != Phase::Ready {
                    return;
                }
                // A target table typed and not read yet is read first, so its matches show
                // before anything is sent.
                if let Some(table) = f.table_to_read() {
                    return self.send(Command::UploadTargetTable { upload, table });
                }
                if f.is_reading() {
                    return;
                }
                let Some(d) = f.decide() else { return f.focus_problem(host) };
                if d.large {
                    let text = crate::upload::large_question(f.rows(), f.bytes(), &f.target.name);
                    let dialog = confirmation("Upload this many rows?", &text, "Upload", ButtonKind::Primary);
                    return self.ask(host, dialog, Confirm::LargeUpload { upload, decided: Box::new(d) });
                }
                self.send_upload(upload, d);
            }
        }
    }

    /// Sends upload `upload` as `d` decided; its dialog shows how far it is from now on.
    pub(super) fn send_upload(&mut self, upload: UploadId, d: Decided) {
        let Some((_, f)) = self.upload_form(upload) else { return };
        f.uploading();
        let spec = d.spec.clone();
        f.sent = Some(d);
        self.send(Command::Upload { upload, spec });
    }

    /// Upload at place `at` ended: the dialog goes, and the status bar says how. The table is
    /// listed in its tab, and the statement written when it was asked for.
    fn upload_done(&mut self, host: &mut dyn Host, at: usize, end: &JobEnd<Uploaded>, now: Instant) {
        let Some(f) = self.close_upload(host, at) else { return };
        let u = match end {
            JobEnd::Done(u) => u,
            JobEnd::Cancelled => return self.note("The upload was cancelled: what it made is dropped", false, now),
            JobEnd::Failed(e) => return self.note(format!("The upload failed: {}", e.message), true, now),
        };
        let Some(d) = f.sent.clone() else { return };
        let key_asked = d.spec.columns.iter().any(|c| c.key);
        let engine = f.target.engine;
        let temporary = Temporary { name: d.spec.name.clone(), table: u.table.clone(), rows: u.rows, key: u.key, gone: false, again: f.again(&d.spec) };
        let Some(t) = self.tabs.get_mut(f.tab) else { return };
        t.add_temporary(temporary);
        if let Some(plan) = &d.statement {
            let block = statement_block(&Block {
                engine,
                distinct_from: has_distinct_from(engine, f.version.as_deref()),
                temp: &d.spec.name,
                target: &plan.target,
                keys: &plan.keys,
                sets: &plan.sets,
            });
            // At the end of the text, a blank line after what is there.
            let text = t.editor.field().text();
            let gap = match text.trim_end_matches(' ') {
                "" => "",
                s if s.ends_with("\n\n") => "",
                s if s.ends_with('\n') => "\n",
                _ => "\n\n",
            };
            let end = t.editor.field().end();
            t.editor.field_mut().set_cursor(end);
            t.editor.insert(&format!("{gap}{block}"));
            self.touched();
        }
        let mut note = uploaded_note(&u.table, u.rows, key_asked, u.key);
        if d.statement.is_some() {
            note.push_str(". The statement is at the end of the editor: run it in parts");
        }
        self.note(note, false, now);
        if self.tabs.active().id() != f.tab {
            self.activate(host, f.tab);
        }
    }

    /// A temporary table of tab `tab` by its name as statements write it (the tree's).
    fn temporary_of(&self, tab: TabId, table: &str) -> Option<&Temporary> {
        self.tabs.get(tab)?.temporary().iter().find(|t| t.table == table)
    }

    /// "Drop" on a temporary table in the tree: at once, as it holds only the upload's rows.
    pub(super) fn drop_temporary(&mut self, tab: TabId, table: &str, now: Instant) {
        let Some(t) = self.temporary_of(tab, table) else { return };
        let name = t.name.clone();
        if t.gone {
            if let Some(t) = self.tabs.get_mut(tab) {
                t.forget_temporary(&name);
            }
            return;
        }
        if self.tabs.get(tab).is_some_and(|t| t.activity().running()) {
            return self.note("A query is still running in the tab: drop the table once it ended", false, now);
        }
        self.send(Command::DropTemporary { tab, name });
    }

    /// "Upload again" on a temporary table: the dialog as the upload was, over the rows as they
    /// are now. A Local tab closed since leaves its query to a Local session of the upload's.
    pub(super) fn upload_again(&mut self, host: &mut dyn Host, tab: TabId, table: &str, now: Instant) {
        let Some(t) = self.temporary_of(tab, table) else { return };
        let mut again = t.again.clone();
        if again.source.tab.is_some_and(|l| self.tabs.get(l).is_none()) {
            again.source.tab = None;
        }
        let (source, label) = (again.source.clone(), again.source_label.clone());
        self.start_upload(host, source, &label, tab, Some(again), now);
    }

    /// Asks tab `tab`'s session which of its temporary tables are still there.
    pub(super) fn check_temporary(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        let names: Vec<String> = t.temporary().iter().filter(|t| !t.gone).map(|t| t.name.clone()).collect();
        if !names.is_empty() {
            self.send(Command::CheckTemporary { tab, names });
        }
    }

    /// A run of tab `tab` ended: one that may have dropped a temporary table asks which are
    /// still there.
    pub(super) fn temporary_after_run(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        if !t.temporary().iter().any(|t| !t.gone) || !t.run_sql().is_some_and(|sql| may_drop_tables(t.engine(), sql)) {
            return;
        }
        self.check_temporary(tab);
    }

    /// The schema tree and completion show the active tab's temporary tables.
    pub(super) fn sync_temporary(&mut self) {
        let t = self.tabs.active();
        let shown = t.temporary().iter().map(Temporary::shown).collect();
        if let Some(cs) = self.schemas.get_mut(&t.connection().id) {
            cs.set_temporary(shown);
        }
    }
}
