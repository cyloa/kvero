//! Exporting a result to a file: the dialog, the plan, and the export under way, which the
//! engine carries out and tells of.

use std::time::Instant;

use kvero_core::query::{first_table, is_plain_read};
use kvero_core::result::ResultState;
use kvero_engine::{Command, ExportId, ExportSource, JobEnd, TxState};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::export::{ExportForm, Exported, FullResult, Job, Plan};
use crate::fmt::{duration, thousands};
use crate::pins::suggest_name;
use crate::results::stale_note;
use crate::tab::NoRerun;

use super::modal::{Choice, confirmation, confirmation_of};
use super::{AppState, Confirm, Modal};

impl AppState {
    /// Ctrl+E: the export dialog for the result that shows (or the last one); while an export
    /// runs, whether to cancel it.
    pub(super) fn open_export(&mut self, host: &mut dyn Host, now: Instant) {
        if let Some(job) = &self.export {
            let dialog = confirmation_of(
                "An export is running",
                &format!("{} rows are written to {} so far. Cancelling removes the file.", thousands(job.rows()), crate::files::display(&job.path)),
                &[("Keep exporting", ButtonKind::Normal, Choice::Cancel), ("Cancel the export", ButtonKind::Destructive, Choice::Go)],
                0,
            );
            return self.ask(host, dialog, Confirm::CancelExport);
        }
        let t = self.tabs.active();
        let Some(r) = t.shown_or_last_result() else {
            if t.stale().is_some() {
                return self.note(stale_note("export"), false, now);
            }
            return self.note("Run a query first: export writes its result to a file", false, now);
        };
        let name = suggest_name(t.engine(), &r.sql, &[]);
        // The format of the last export, and its extension.
        let ext = self.export_choices.format.extension();
        let path = format!("{}/{name}.{ext}", crate::files::display(&self.base_dir).trim_end_matches('/'));
        let complete = r.set.state() == ResultState::Complete;
        // The full result runs the SQL again on a fresh session: only SQL that reads, and only
        // where a fresh session sees what this one does.
        let full = match t.rerun_of(r) {
            Err(why) => FullResult::NotOffered(why.export_note().into()),
            Ok(sql) if !is_plain_read(t.engine(), sql) => {
                FullResult::NotOffered("its SQL does more than read, and running it again would do that again.".into())
            }
            Ok(_) if t.tx() != TxState::Idle => {
                FullResult::NotOffered("a transaction is open in this tab, and a session of its own would not see what it changed.".into())
            }
            Ok(_) if t.session_changed() => FullResult::Warned(
                "This tab's session has settings or temporary tables of its own (SET, CREATE TEMP): the full result runs on a fresh session without them."
                    .into(),
            ),
            Ok(_) => FullResult::Offered,
        };
        // After `USE`, the fresh session goes where the tab's session is.
        let database = super::schema::used_database(t);
        let of = Exported {
            tab: t.id(),
            // The sub-tab's name where it names a table ("orders"); "Result 3", which only
            // counts, leaves the title as it is.
            name: if first_table(t.engine(), &r.sql).is_some() { r.name.clone() } else { String::new() },
            connection: t.connection().id.clone(),
            dialect: t.engine(),
            sql: r.rerun.clone().unwrap_or_else(|| r.sql.clone()),
            // What the loaded rows are as the grid shows them: filtered, fewer.
            rows: r.shown_rows(),
            columns: r.set.columns().len(),
            complete,
            viewed: r.is_viewed(),
            full,
            database,
            origin: r.origin,
        };
        let mut form = ExportForm::new(of, &path, &self.export_choices);
        form.range = r.range;
        self.push_modal(host, Modal::Export(Box::new(form)));
        if let Some(Modal::Export(f)) = self.modals.last_mut() {
            f.focus_path(host);
        }
    }

    /// The dialog's Export button: the plan, asked about when the file is there.
    pub(super) fn export_chosen(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(Modal::Export(f)) = self.modals.iter_mut().last() else { return };
        let Some(path) = f.path(&self.base_dir) else {
            return f.problem("A file name is needed");
        };
        if path.is_dir() {
            return f.problem("That is a folder: Tab lists what is in it");
        }
        let format = f.export_format();
        // The next export starts from these choices, whether this one is replacing a file or not.
        let choices = f.choices();
        if choices != self.export_choices {
            self.export_choices = choices;
            self.touched();
        }
        let Some(Modal::Export(f)) = self.modals.iter_mut().last() else { return };
        // A run started since the dialog opened: the result it was opened on is stale now, and
        // neither its rows nor its SQL are what the tab shows.
        if self.tabs.get(f.tab).is_some_and(|t| t.stale().is_some()) {
            return f.problem(&stale_note("export"));
        }
        // The result the dialog was opened on, and none other: a run since may have replaced
        // it, and its rows would go out under this dialog's name and SQL.
        let origin = f.origin;
        let result_of = |t| opened_on(t, origin);
        if self.tabs.get(f.tab).is_some_and(|t| result_of(t).is_none()) {
            return f.problem("The result this dialog was opened on is gone: a run since replaced it. Open the export again for the result that shows");
        }
        let source = if f.full() {
            // Never run again what does more than read, whatever came into the dialog.
            if !is_plain_read(f.dialect, &f.sql) {
                return f.problem("Its SQL does more than read: only the loaded rows can be exported");
            }
            // The profile may have changed where it connects since the dialog opened: the SQL
            // would run there, not where the rows came from.
            let tab = f.tab;
            let moved = self.tabs.get(tab).is_some_and(|t| match result_of(t) {
                Some(r) => t.rerun_of(r) == Err(NoRerun::ProfileChanged),
                // No result to ask about: whether a change of the profile waits.
                None => t.pending_profile().is_some(),
            });
            if moved {
                return f.problem("The connection's profile changed where it connects: only the loaded rows can be exported");
            }
            ExportSource::Full { connection: f.connection.clone(), sql: f.rerun_sql(), range: f.range }
        } else {
            let tab = f.tab;
            let Some(t) = self.tabs.get(tab) else { return };
            let Some(r) = result_of(t) else { return };
            ExportSource::Loaded { set: r.set.clone(), order: r.order().map(<[u32]>::to_vec) }
        };
        let plan = Plan { path: path.clone(), format, source };
        if path.exists() {
            let name = crate::files::display(&path);
            let dialog =
                confirmation(&format!("Replace {name}?"), "The file is there already; the export takes its place.", "Replace", ButtonKind::Destructive);
            return self.ask(host, dialog, Confirm::ExportOverwrite(Box::new(plan)));
        }
        self.start_export(host, plan, now);
    }

    /// Starts the export: its file is made and handed to the engine. The dialog closes when the
    /// file could be made, and says why not otherwise.
    pub(super) fn start_export(&mut self, host: &mut dyn Host, plan: Plan, now: Instant) {
        let export = self.new_id();
        match Job::start(plan, export, now) {
            Ok((job, command)) => {
                self.send(command);
                self.export = Some(job);
                if matches!(self.modals.last(), Some(Modal::Export(_))) {
                    self.pop_modal(host);
                }
                // The status bar shows it from now on.
                self.notice = None;
            }
            Err(e) => match self.modals.last_mut() {
                Some(Modal::Export(f)) => f.problem(&e),
                _ => self.note(e, true, now),
            },
        }
    }

    pub(super) fn cancel_export(&mut self, now: Instant) {
        let Some(job) = &mut self.export else { return };
        job.cancelling = true;
        let export = job.export;
        self.send(Command::CancelExport { export });
        self.note("Cancelling the export…", false, now);
    }

    /// Whether an export is under way, for tests.
    pub fn export_running(&self) -> bool {
        self.export.is_some()
    }

    /// The engine told the rows export `export` has written. Whether the status bar changed.
    pub(super) fn export_progress(&mut self, export: ExportId, rows: u64) -> bool {
        match &mut self.export {
            Some(job) if job.export == export => {
                job.progress(rows);
                true
            }
            _ => false,
        }
    }

    /// Export `export` ended: the status bar says how. Whether it changed.
    pub(super) fn export_done(&mut self, export: ExportId, end: &JobEnd<u64>, now: Instant) -> bool {
        let Some(job) = self.export.take_if(|j| j.export == export) else { return false };
        // A full export ran its SQL again, which the history has now.
        self.side_history_stale |= job.full;
        let where_ = crate::files::display(&job.path);
        match end {
            JobEnd::Done(rows) => {
                let took = duration(now.saturating_duration_since(job.started));
                self.note(format!("Exported {} row{} to {where_} in {took}", thousands(*rows), if *rows == 1 { "" } else { "s" }), false, now);
            }
            // The engine removed the unfinished file; the target was never touched.
            JobEnd::Cancelled => self.note(format!("Export cancelled; nothing was written to {where_}"), false, now),
            JobEnd::Failed(why) => self.note(format!("Export failed: {why}"), true, now),
        }
        true
    }
}

/// The result of tab `t` an export dialog was opened on, by its `origin`; one without an origin
/// is the one that shows (or the last one), as when the dialog opened.
fn opened_on(t: &crate::tab::QueryTab, origin: Option<(kvero_engine::RunId, u32)>) -> Option<&crate::results::ResultView> {
    match origin {
        Some(o) => t.output.results.iter().find(|r| r.origin == Some(o)),
        None => t.shown_or_last_result(),
    }
}
