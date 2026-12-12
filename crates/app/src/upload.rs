//! Uploads (PLAN-UPLOAD): the rows of a Local query or a pin go into a temporary table of a
//! server tab's session, where the user's own `UPDATE`, `INSERT` or `DELETE` joins them. The
//! engine copies and measures the rows, reads the target table's columns and sends the rows
//! ([`Command::PrepareUpload`](kvero_engine::Command), `UploadTargetTable`, `Upload`); this
//! module is what the window shows of it:
//!
//! - the pickers ([`UploadPick`]): from a Local tab the target (an open tab of a server
//!   connection, or a connection, which opens in a new tab), from a server tab the source (a pin,
//!   or the result of a Local tab);
//! - the dialog ([`UploadForm`]): the temporary table's name, the table the rows are for, and per
//!   column its name, its type, the target column it is for and whether it is part of the key.
//!   It stays open while the upload runs, with how far it is, and its Cancel stops the upload;
//! - the tables a tab's session holds ([`Temporary`]), which the schema tree lists under a
//!   "Temporary" heading and completion offers, until the session goes.

use kvero_core::config::Connection;
use kvero_core::driver::{Column, Engine};
use kvero_core::query::first_table;
use kvero_core::schema::{ColumnInfo, KeyKind};
use kvero_core::upload::{
    Chosen, ColumnMeasure, Family, LARGE_BYTES, LARGE_ROWS, UploadColumn, choose, family_of, fit_mysql_row, fit_problem, key_fits, name_problem,
};
use kvero_engine::{TabId, TargetColumn, UploadId, UploadPrepared, UploadSource, UploadSpec, UploadStage};
use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::form_dialog::{FormDialog, Note, NoteColor};
use kvero_ui::widgets::palette::Palette;
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::fmt::{size, thousands};
use crate::panel::{ModalReply, form_overlay};
use crate::schema::TemporaryShown;

/// Where the rows go: an open tab, or a connection that opens in a new tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Tab(TabId),
    Connection(String),
}

/// One line of a picker: the rows of `source` (named `source_label` in the dialog) into
/// `target`.
#[derive(Clone, Debug)]
pub struct PickOption {
    pub source: UploadSource,
    pub source_label: String,
    pub target: Target,
}

/// A picker of the other end of an upload, its lines in a palette.
pub struct UploadPick {
    pub palette: Box<Palette>,
    pub options: Vec<PickOption>,
}

/// What made a temporary table, so "Upload again" opens the dialog as it was: the rows of the
/// same Local query or pin, read as they are now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Again {
    pub source: UploadSource,
    pub source_label: String,
    pub spec: UploadSpec,
    /// The table the rows were for, as typed, and the target column of each column (by its
    /// place in the spec).
    pub target_table: String,
    pub matches: Vec<Option<String>>,
    pub statement: bool,
}

/// A temporary table an upload made in a tab's session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Temporary {
    /// As the upload named it (`fixes`), which the engine's drop and check take.
    pub name: String,
    /// As statements write it (`#fixes` on SQL Server).
    pub table: String,
    pub rows: u64,
    /// It has its primary key.
    pub key: bool,
    /// The session that held it was replaced: the table went with it.
    pub gone: bool,
    pub again: Again,
}

impl Temporary {
    /// How the schema tree shows it: its columns with their types, the key's marked.
    pub fn shown(&self) -> TemporaryShown {
        let columns = self
            .again
            .spec
            .columns
            .iter()
            .map(|c| ColumnInfo {
                name: c.name.clone(),
                type_name: c.type_sql.clone(),
                kind: c.kind,
                nullable: !c.key,
                key: if c.key && self.key { KeyKind::Primary } else { KeyKind::None },
                description: None,
            })
            .collect();
        let detail = if self.gone { "gone with the session".to_string() } else { format!("{} rows", thousands(self.rows)) };
        TemporaryShown { table: self.table.clone(), detail, gone: self.gone, columns }
    }

    /// The table as completion offers it, while it is there.
    pub fn for_completion(&self) -> Option<kvero_core::schema::TemporaryTable> {
        (!self.gone).then(|| kvero_core::schema::TemporaryTable { name: self.table.clone(), columns: self.shown().columns })
    }
}

/// What the status bar says once an upload is in.
pub fn uploaded_note(table: &str, rows: u64, key_asked: bool, key: bool) -> String {
    let mut s = format!("Uploaded {} row{} into {table} (temporary, this tab's session)", thousands(rows), if rows == 1 { "" } else { "s" });
    if key_asked && !key {
        s.push_str(". It has no key, as the key is longer than the server indexes: duplicate keys were not looked for");
    }
    s
}

/// What a button of the upload dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadButton {
    /// Cancel, Esc, or "Cancel the upload" while it runs.
    Cancel,
    /// Reads the columns of the table typed as the target, and matches them.
    Match,
    Upload,
}

/// Where the dialog is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The engine copies and measures the rows.
    Preparing,
    /// The columns are shown to be chosen.
    Ready,
    /// The rows are sent: how far, as the engine last said.
    Uploading(Option<UploadStage>),
}

/// One column of the upload as the dialog has it.
#[derive(Clone, Debug)]
struct Col {
    /// The column as Local has it.
    source: Column,
    measure: ColumnMeasure,
    /// The type chosen from the Local column, which it has without a target column.
    chosen: Chosen,
    /// Its name in the temporary table.
    name: String,
    type_sql: String,
    collation: Option<String>,
    /// The target column it is for, by its place among the target's.
    matched: Option<usize>,
    key: bool,
}

/// The fields of the dialog while it is ready, by their places in its form.
#[derive(Clone, Debug, Default)]
struct Fields {
    name: usize,
    table: usize,
    names: Vec<usize>,
    types: Vec<usize>,
    matches: Vec<usize>,
    keys: Vec<usize>,
    statement: usize,
}

/// The upload dialog.
pub struct UploadForm {
    dialog: FormDialog<UploadButton>,
    pub upload: UploadId,
    /// The tab the rows go to, and its connection.
    pub tab: TabId,
    pub target: Connection,
    /// The server's version, for MySQL's `VALUES` and the statement block's comparison.
    pub version: Option<String>,
    pub source: UploadSource,
    pub source_label: String,
    phase: Phase,
    rows: u64,
    bytes: u64,
    cols: Vec<Col>,
    /// The temporary table's name as typed.
    name: String,
    /// The target table as typed, and the one whose columns were read last, with them.
    table_text: String,
    table_read: Option<(String, Vec<TargetColumn>)>,
    /// The table whose columns were asked for and have not come.
    reading: Option<String>,
    statement: bool,
    /// The target tab holds a paused result, which the upload ends.
    paused: bool,
    /// Why the upload was refused or the target could not be read, shown until the next try.
    problem: Option<String>,
    /// What the dialog was opened again with ("Upload again").
    again: Option<Again>,
    /// A pin's columns with their types on its source server, by name, when the rows go to a
    /// server of that engine: each starts as its source declared it.
    pub source_types: Vec<(String, String)>,
    f: Fields,
    /// What was sent to the engine, kept for the end: the table listed and the statement
    /// written from it.
    pub(crate) sent: Option<Decided>,
}

impl UploadForm {
    /// The dialog for upload `upload` of `source` into tab `tab` on `target`, while the engine
    /// copies and measures the rows. `again` fills it in as the upload it repeats was.
    pub fn new(upload: UploadId, tab: TabId, target: Connection, source: UploadSource, source_label: &str, again: Option<Again>) -> UploadForm {
        let mut dialog = FormDialog::new(&format!("Upload to {}", target.name), "", Form::new());
        dialog.subtitle = source_label.to_string();
        dialog.width = 760.0;
        let name = again.as_ref().map_or_else(|| suggest(&source.sql), |a| a.spec.name.clone());
        let table_text = again.as_ref().map(|a| a.target_table.clone()).unwrap_or_default();
        let statement = again.as_ref().is_none_or(|a| a.statement);
        let mut f = UploadForm {
            dialog,
            upload,
            tab,
            target,
            version: None,
            source,
            source_label: source_label.to_string(),
            phase: Phase::Preparing,
            rows: 0,
            bytes: 0,
            cols: Vec::new(),
            name,
            table_text,
            table_read: None,
            reading: None,
            statement,
            paused: false,
            problem: None,
            again,
            source_types: Vec::new(),
            f: Fields::default(),
            sent: None,
        };
        f.rebuild();
        f
    }

    fn engine(&self) -> Engine {
        self.target.engine
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The rows and about how many bytes they take as literals.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The target's columns were asked for and have not come.
    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// The target tab holds a paused result: the dialog says the upload ends it.
    pub fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.sync();
            self.paused = paused;
            self.rebuild();
        }
    }

    /// The rows were copied and measured: each column gets its type, and the dialog its fields.
    /// A dialog opened again takes the names, types and keys it had where the columns are the
    /// same.
    pub fn prepared(&mut self, p: &UploadPrepared) {
        let engine = self.engine();
        self.rows = p.measure.rows;
        self.bytes = p.measure.bytes();
        self.cols = p
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let measure = p.measure.columns.get(i).cloned().unwrap_or_default();
                // A pin's own type on a server of the target's engine, unless Kvero does not know
                // what it holds: an enum or a domain of the source may not be on the target.
                let own = self.source_types.iter().find(|(n, _)| *n == c.name).map(|(_, t)| t);
                let chosen = match own {
                    Some(t) if family_of(engine, t, c.kind) != Family::Other => Chosen { type_sql: t.clone(), note: None },
                    _ => choose(engine, c.kind, &measure),
                };
                let name = if c.name.trim().is_empty() { format!("c{}", i + 1) } else { c.name.clone() };
                Col { source: c.clone(), measure, type_sql: chosen.type_sql.clone(), chosen, name, collation: None, matched: None, key: false }
            })
            .collect();
        if let Some(a) = &self.again
            && a.spec.columns.len() == self.cols.len()
        {
            for (c, k) in self.cols.iter_mut().zip(&a.spec.columns) {
                c.name = k.name.clone();
                c.type_sql = k.type_sql.clone();
                c.collation = k.collation.clone();
                c.key = k.key;
            }
        }
        self.fit_row();
        self.phase = Phase::Ready;
        self.rebuild();
    }

    /// MySQL's row limit: the longest `varchar` columns become `longtext` until the row fits.
    /// The names of those changed.
    fn fit_row(&mut self) -> Vec<String> {
        if self.engine() != Engine::Mysql {
            return Vec::new();
        }
        let mut columns = self.columns();
        let changed = fit_mysql_row(&mut columns);
        for (c, u) in self.cols.iter_mut().zip(columns) {
            c.type_sql = u.type_sql;
        }
        changed
    }

    /// The target's columns were read: each upload column is matched with the one of its name,
    /// and takes its type and collation. A dialog opened again takes its matches back.
    pub fn target_read(&mut self, table: &str, columns: Vec<TargetColumn>) {
        if self.reading.as_deref() != Some(table) {
            return;
        }
        self.sync();
        self.reading = None;
        self.problem = None;
        // An upload done again takes its matches back, and keeps the types it had, once.
        let again = self.again.take().filter(|a| a.target_table == table && a.matches.len() == self.cols.len());
        for (i, c) in self.cols.iter_mut().enumerate() {
            let wanted = again.as_ref().map_or_else(|| Some(c.name.clone()), |a| a.matches[i].clone());
            c.matched = wanted.and_then(|w| columns.iter().position(|t| t.name.eq_ignore_ascii_case(&w)));
            match c.matched {
                _ if again.is_some() => {}
                Some(k) => {
                    c.type_sql = columns[k].type_sql.clone();
                    c.collation = columns[k].collation.clone();
                }
                None => {
                    c.type_sql = c.chosen.type_sql.clone();
                    c.collation = None;
                }
            }
        }
        self.table_read = Some((table.to_string(), columns));
        self.fit_row();
        self.rebuild();
    }

    /// The target's columns could not be read: why, until the next try.
    pub fn target_failed(&mut self, table: &str, why: &str) {
        if self.reading.as_deref() != Some(table) {
            return;
        }
        self.sync();
        self.reading = None;
        self.table_read = None;
        for c in &mut self.cols {
            c.matched = None;
            c.type_sql = c.chosen.type_sql.clone();
            c.collation = None;
        }
        self.problem = Some(why.to_string());
        self.rebuild();
    }

    /// The table typed as the target, when its columns are still to be read: the caller asks
    /// the engine for them. A table cleared forgets the matches.
    pub fn table_to_read(&mut self) -> Option<String> {
        self.sync();
        let typed = self.table_text.clone();
        if typed.is_empty() {
            if self.table_read.take().is_some() {
                for c in &mut self.cols {
                    c.matched = None;
                    c.type_sql = c.chosen.type_sql.clone();
                    c.collation = None;
                }
                self.rebuild();
            }
            return None;
        }
        if self.table_read.as_ref().is_some_and(|(t, _)| *t == typed) || self.reading.as_deref() == Some(typed.as_str()) {
            return None;
        }
        self.reading = Some(typed.clone());
        self.problem = None;
        self.rebuild();
        Some(typed)
    }

    /// The upload went to the engine: the dialog shows how far it is from now on.
    pub fn uploading(&mut self) {
        self.sync();
        self.problem = None;
        self.phase = Phase::Uploading(None);
        self.rebuild();
    }

    /// How far the upload is.
    pub fn progress(&mut self, stage: UploadStage) {
        if matches!(self.phase, Phase::Uploading(_)) {
            self.phase = Phase::Uploading(Some(stage));
            self.dialog.body = Body::new(vec![Block::Text(self.progress_text())]);
        }
    }

    /// The upload did not start, or not into the table: the dialog is back, saying why.
    pub fn refused(&mut self, why: &str) {
        self.phase = Phase::Ready;
        self.problem = Some(why.to_string());
        self.rebuild();
    }

    fn progress_text(&self) -> String {
        let of = |n: u64| format!("{} of {} rows", thousands(n), thousands(self.rows));
        match self.phase {
            Phase::Uploading(Some(UploadStage::Checking(n))) => format!("Checking the values: {}…", of(n)),
            Phase::Uploading(Some(UploadStage::Sending(n))) => format!("Sending {}…", of(n)),
            Phase::Uploading(Some(UploadStage::Key)) => "The rows are in; adding the key…".to_string(),
            _ => format!("Starting the upload of {} rows…", thousands(self.rows)),
        }
    }

    /// Reads the fields back into the columns, while they show.
    fn sync(&mut self) {
        if self.phase != Phase::Ready || self.f.names.len() != self.cols.len() {
            return;
        }
        let form = &self.dialog.form;
        self.name = form.value(self.f.name).trim().to_string();
        self.table_text = form.value(self.f.table).trim().to_string();
        self.statement = form.checked(self.f.statement);
        for (i, c) in self.cols.iter_mut().enumerate() {
            c.name = form.value(self.f.names[i]).trim().to_string();
            c.type_sql = form.value(self.f.types[i]).trim().to_string();
            c.key = form.checked(self.f.keys[i]);
        }
    }

    /// Makes the form again for the phase and the columns as they are.
    fn rebuild(&mut self) {
        let mut f = Form::new();
        let mut blocks = Vec::new();
        self.dialog.notes.clear();
        self.dialog.keys.clear();
        match self.phase {
            Phase::Preparing => {
                blocks.push(Block::Text(format!("Copying and measuring {} in Local…", self.source_label)));
                f.add_button("Cancel", ButtonKind::Normal, UploadButton::Cancel);
                self.dialog.keys = vec![("Esc".into(), "cancels".into())];
            }
            Phase::Uploading(_) => {
                blocks.push(Block::Text(self.progress_text()));
                f.add_button("Cancel the upload", ButtonKind::Destructive, UploadButton::Cancel);
                self.dialog.keys = vec![("Esc".into(), "cancels the upload, and the table is dropped".into())];
            }
            Phase::Ready => {
                blocks.push(Block::Text(self.summary()));
                if self.paused {
                    blocks.push(Block::Text("This tab's paused result ends: the upload needs its session.".into()));
                }
                self.f = self.fields(&mut f);
                self.dialog.keys = vec![("Enter".into(), "uploads, or matches a new table first".into()), ("Esc".into(), "cancels".into())];
            }
        }
        self.dialog.body = Body::new(blocks);
        self.dialog.form = f;
        if self.phase == Phase::Ready {
            self.messages();
        }
    }

    /// What goes where: the rows, their size, the connection and the session.
    fn summary(&self) -> String {
        format!(
            "{} row{} (about {}) go to {} ({}), into a temporary table of this tab's session. Name the table they are for, and its columns are matched by name and declared as they are there.",
            thousands(self.rows),
            if self.rows == 1 { "" } else { "s" },
            size(self.bytes as usize),
            self.target.name,
            crate::connections::describe(&self.target)
        )
    }

    /// The fields of the ready dialog, added to `f`.
    fn fields(&self, f: &mut Form<UploadButton>) -> Fields {
        f.set_columns(2);
        f.group("Table");
        let name = f.add_text("Temporary table", &self.name);
        let table = f.add_text("For the table (optional)", &self.table_text);
        f.set_placeholder(table, "the table your statement changes");
        f.add_side_button(table, "Match", UploadButton::Match);
        f.group("Columns: name and type in the temporary table, and the target column");
        let target: Vec<&str> = self.table_read.as_ref().map(|(_, cols)| cols.iter().map(|c| c.name.as_str()).collect()).unwrap_or_default();
        let none = if self.table_read.is_some() { "(none)" } else { "(no target table)" };
        let options: Vec<&str> = std::iter::once(none).chain(target).collect();
        let (mut names, mut types, mut matches) = (Vec::new(), Vec::new(), Vec::new());
        for c in &self.cols {
            let local = if c.source.type_name.trim().is_empty() { "computed" } else { c.source.type_name.as_str() };
            names.push(f.add_text(&format!("{} · {local}", c.source.name), &c.name));
            let t = f.add_text("", &c.type_sql);
            f.beside(t, 170.0);
            types.push(t);
            matches.push(f.add_choice(&format!("{} is for", c.source.name), &options, c.matched.map_or(0, |k| k + 1)));
        }
        f.group("Key: the columns that identify a target row");
        let keys = self.cols.iter().map(|c| f.add_checkbox(&c.source.name, c.key)).collect();
        f.group("After the upload");
        let statement = f.add_checkbox("Write a statement into the editor: the UPDATE that joins the table, in a transaction", self.statement);
        f.wide(statement);
        f.add_button("Cancel", ButtonKind::Normal, UploadButton::Cancel);
        f.add_button("Upload", ButtonKind::Primary, UploadButton::Upload);
        Fields { name, table, names, types, matches, keys, statement }
    }

    /// The messages under the fields and the notes over them, for what the fields hold now: why
    /// a type does not fit, a type chosen with something to say, a key that cannot be one, what
    /// the statement needs, and why the last try was refused.
    fn messages(&mut self) {
        let engine = self.engine();
        let read = self.table_read.as_ref().map(|(t, _)| t.clone());
        let form = &mut self.dialog.form;
        if let Some(t) = &self.reading {
            form.set_message(self.f.table, Some(&format!("Reading the columns of {t}…")), false);
        } else if let Some(t) = read.as_deref().filter(|t| *t == self.table_text) {
            let n = self.cols.iter().filter(|c| c.matched.is_some()).count();
            form.set_message(self.f.table, Some(&format!("{n} of {} columns matched with {t}'s", self.cols.len())), false);
        } else {
            form.set_message(self.f.table, None, false);
        }
        for (i, c) in self.cols.iter().enumerate() {
            let fit = fit_problem(engine, &c.type_sql, c.source.kind, &c.measure);
            let (text, error) = match (&fit, &c.chosen.note) {
                (Some((why, error)), _) => (Some(why.clone()), *error),
                (None, Some(note)) if c.matched.is_none() && c.type_sql == c.chosen.type_sql => (Some(note.clone()), false),
                _ => (None, false),
            };
            form.set_message(self.f.types[i], text.as_deref(), error);
            let null_key = c.key && c.measure.nulls > 0;
            let why = null_key.then(|| format!("NULL in {} rows: a key column cannot be", thousands(c.measure.nulls)));
            form.set_message(self.f.keys[i], why.as_deref(), true);
        }
        let mut notes = Vec::new();
        if let Some(p) = &self.problem {
            notes.push(Note { text: p.clone(), color: NoteColor::Bad });
        }
        let columns = self.columns();
        if columns.iter().any(|c| c.key) && !key_fits(engine, &columns) {
            notes.push(Note {
                text: "The key is longer than the server indexes: the table gets no key, so the join is slower and duplicate keys are not looked for.".into(),
                color: NoteColor::Plain,
            });
        }
        if self.rows >= LARGE_ROWS || self.bytes >= LARGE_BYTES {
            notes.push(Note {
                text: "This is a large upload: the server's temporary space is shared with everyone on it. Upload asks once more.".into(),
                color: NoteColor::Plain,
            });
        }
        self.dialog.notes = notes;
    }

    /// The columns as the fields have them.
    fn columns(&self) -> Vec<UploadColumn> {
        let engine = self.engine();
        self.cols
            .iter()
            .enumerate()
            .map(|(i, c)| {
                // The matched column's collation goes with its type, or with another text type
                // typed instead; not with a type of another kind (`int COLLATE …` is refused).
                let target = c.matched.and_then(|k| self.table_read.as_ref()?.1.get(k));
                let keeps = target.is_some_and(|t| t.type_sql.eq_ignore_ascii_case(c.type_sql.trim()))
                    || (c.matched.is_some() && matches!(family_of(engine, &c.type_sql, c.source.kind), Family::Text { .. }));
                UploadColumn {
                    name: c.name.clone(),
                    source: i,
                    kind: c.source.kind,
                    type_sql: c.type_sql.clone(),
                    collation: c.collation.clone().filter(|_| keeps),
                    key: c.key,
                }
            })
            .collect()
    }

    /// Input; what the window does about it. A match chosen gives the column the target
    /// column's type; any change says again what the fields hold.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<UploadButton> {
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Changed(i)) => {
                if let Some(col) = self.f.matches.iter().position(|&m| m == i) {
                    let k = self.dialog.form.choice(i).checked_sub(1);
                    self.rematch(col, k);
                }
                self.sync();
                self.messages();
                ModalReply::Redraw(true)
            }
            Reply::Action(FormAction::Pressed(b)) => ModalReply::Act(b),
            Reply::Action(FormAction::Cancel) => ModalReply::Act(UploadButton::Cancel),
            r => ModalReply::shown(&r),
        }
    }

    /// Column `col` is for target column `k` now (`None`: none): it takes that column's type
    /// and collation, or its own chosen type back.
    fn rematch(&mut self, col: usize, k: Option<usize>) {
        let target = self.table_read.as_ref().and_then(|(_, cols)| k.and_then(|k| cols.get(k))).cloned();
        let Some(c) = self.cols.get_mut(col) else { return };
        c.matched = k.filter(|_| target.is_some());
        match target {
            Some(t) => {
                c.type_sql = t.type_sql;
                c.collation = t.collation;
            }
            None => {
                c.type_sql = c.chosen.type_sql.clone();
                c.collation = None;
            }
        }
        let (t, choice) = (c.type_sql.clone(), c.matched.map_or(0, |k| k + 1));
        if self.phase == Phase::Ready {
            self.dialog.form.set_value(self.f.types[col], &t);
            // The first option is "none".
            self.dialog.form.set_choice(self.f.matches[col], choice);
        }
    }

    /// What the dialog asks for, or the problem that stops it: the field with the problem says
    /// why, and the note over the fields when it is no field's. MySQL's row limit may change
    /// types first, which the dialog shows before it goes on.
    pub fn decide(&mut self) -> Option<Decided> {
        self.sync();
        self.problem = None;
        self.messages();
        let engine = self.engine();
        let form = &mut self.dialog.form;
        let mut bad = false;
        if let Some(p) = name_problem(engine, &self.name) {
            form.set_message(self.f.name, Some(p), true);
            bad = true;
        } else {
            form.set_message(self.f.name, None, true);
        }
        for (i, c) in self.cols.iter().enumerate() {
            let twice = self.cols.iter().take(i).any(|o| o.name.eq_ignore_ascii_case(&c.name));
            let why = if c.name.is_empty() {
                Some("a name is needed".to_string())
            } else if twice {
                Some(format!("two columns are called {}", c.name))
            } else {
                None
            };
            if let Some(w) = &why {
                form.set_message(self.f.names[i], Some(w), true);
                bad = true;
            } else {
                form.set_message(self.f.names[i], None, true);
            }
            if c.type_sql.is_empty() {
                form.set_message(self.f.types[i], Some("a type is needed"), true);
                bad = true;
            } else if fit_problem(engine, &c.type_sql, c.source.kind, &c.measure).is_some_and(|(_, error)| error) {
                bad = true;
            }
            if c.key && c.measure.nulls > 0 {
                bad = true;
            }
        }
        if bad {
            return None;
        }
        let changed = self.fit_row();
        if !changed.is_empty() {
            self.rebuild();
            self.problem =
                Some(format!("{} became longtext: a MySQL row holds at most 65,535 bytes of its columns. Upload again to go on.", changed.join(", ")));
            self.messages();
            return None;
        }
        let statement = self.statement_plan();
        if self.statement
            && let Err(why) = &statement
        {
            self.problem = Some(format!("{why}, or untick \"Write a statement\"."));
            self.messages();
            return None;
        }
        let spec = UploadSpec { name: self.name.clone(), columns: self.columns() };
        let large = self.rows >= LARGE_ROWS || self.bytes >= LARGE_BYTES;
        Some(Decided { spec, statement: statement.ok().filter(|_| self.statement), large })
    }

    /// The pairs of temporary and target columns the statement block is written from, or what
    /// it needs: a target table whose columns were read, a key, each key column matched, and a
    /// column to set.
    fn statement_plan(&self) -> Result<StatementPlan, String> {
        let Some((table, cols)) = self.table_read.as_ref().filter(|(t, _)| *t == self.table_text) else {
            return Err("The statement needs the table the rows are for: name it, and Match".into());
        };
        let pair = |c: &Col| c.matched.and_then(|k| cols.get(k)).map(|t| (c.name.clone(), t.name.clone()));
        let keys: Vec<&Col> = self.cols.iter().filter(|c| c.key).collect();
        if keys.is_empty() {
            return Err("The statement joins by the key: tick its columns".into());
        }
        let Some(keys) = keys.iter().map(|c| pair(c)).collect::<Option<Vec<_>>>() else {
            return Err("Each key column needs its target column to join by".into());
        };
        let sets: Vec<(String, String)> = self.cols.iter().filter(|c| !c.key).filter_map(pair).collect();
        if sets.is_empty() {
            return Err("The statement needs a column that is not a key matched with a target column, to set it".into());
        }
        Ok(StatementPlan { target: table.clone(), keys, sets })
    }

    /// What is kept of the dialog for "Upload again".
    pub fn again(&self, spec: &UploadSpec) -> Again {
        let matches = self.cols.iter().map(|c| c.matched.and_then(|k| self.table_read.as_ref()?.1.get(k)).map(|t| t.name.clone())).collect();
        Again {
            source: self.source.clone(),
            source_label: self.source_label.clone(),
            spec: spec.clone(),
            target_table: self.table_read.as_ref().map(|(t, _)| t.clone()).unwrap_or_default(),
            matches,
            statement: self.statement,
        }
    }

    /// The name field takes the keyboard.
    pub fn focus_name(&mut self, host: &mut dyn Host) {
        if self.phase == Phase::Ready {
            self.dialog.set_focused(host, true);
            self.dialog.form.focus_field(host, self.f.name);
        }
    }

    /// The table field takes the keyboard again (its columns were read).
    pub fn focus_table(&mut self, host: &mut dyn Host) {
        if self.phase == Phase::Ready {
            self.dialog.set_focused(host, true);
            self.dialog.form.focus_field(host, self.f.table);
        }
    }

    /// Gives the keyboard to the first field with an error, or to the form.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        if !self.dialog.focus_first_error(host) {
            self.dialog.set_focused(host, true);
        }
    }

    /// The form takes the keyboard again after it was made anew.
    pub fn refocus(&mut self, host: &mut dyn Host) {
        self.dialog.set_focused(host, true);
    }

    // What tests read and change, as typing and clicking would.

    /// The text over the fields: what goes where, or how far the upload is.
    pub fn message(&self) -> String {
        self.dialog.body.plain()
    }

    /// The notes over the fields: why the last try was refused, what the key and the size mean.
    pub fn notes(&self) -> Vec<String> {
        self.dialog.notes.iter().map(|n| n.text.clone()).collect()
    }

    /// The label of the button with the focus.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.focused_button()
    }

    /// Each column as the fields have it: its name, its type, its target column, and whether
    /// it is a key.
    pub fn column_rows(&self) -> Vec<(String, String, Option<String>, bool)> {
        let target = |c: &Col| c.matched.and_then(|k| self.table_read.as_ref()?.1.get(k)).map(|t| t.name.clone());
        if self.phase == Phase::Ready && self.f.names.len() == self.cols.len() {
            let form = &self.dialog.form;
            return self
                .cols
                .iter()
                .enumerate()
                .map(|(i, c)| (form.value(self.f.names[i]), form.value(self.f.types[i]), target(c), form.checked(self.f.keys[i])))
                .collect();
        }
        self.cols.iter().map(|c| (c.name.clone(), c.type_sql.clone(), target(c), c.key)).collect()
    }

    /// What is said under column `i`'s type, and under its key box.
    pub fn column_messages(&self, i: usize) -> (Option<&str>, Option<&str>) {
        match (self.f.types.get(i), self.f.keys.get(i)) {
            (Some(&t), Some(&k)) => (self.dialog.form.message(t), self.dialog.form.message(k)),
            _ => (None, None),
        }
    }

    /// What is said under the name.
    pub fn name_message(&self) -> Option<&str> {
        self.dialog.form.message(self.f.name)
    }

    /// What is said under the target table.
    pub fn table_message(&self) -> Option<&str> {
        self.dialog.form.message(self.f.table)
    }

    pub fn set_name(&mut self, name: &str) {
        self.dialog.form.set_value(self.f.name, name);
    }

    pub fn set_table(&mut self, table: &str) {
        self.dialog.form.set_value(self.f.table, table);
    }

    /// Column `i` is part of the key, or not, as its box does.
    pub fn set_key(&mut self, i: usize, on: bool) {
        self.dialog.form.set_checked(self.f.keys[i], on);
        self.sync();
        self.messages();
    }

    /// Column `i`'s type, as typed into it.
    pub fn set_type(&mut self, i: usize, type_sql: &str) {
        self.dialog.form.set_value(self.f.types[i], type_sql);
        self.sync();
        self.messages();
    }

    /// Column `i` is for target column `target` (`None`: none), as its choice does.
    pub fn set_match(&mut self, i: usize, target: Option<&str>) {
        let k = target.and_then(|t| self.table_read.as_ref()?.1.iter().position(|c| c.name == t));
        self.rematch(i, k);
        self.sync();
        self.messages();
    }

    /// Whether the statement is written after the upload, as its box does.
    pub fn set_statement(&mut self, on: bool) {
        self.dialog.form.set_checked(self.f.statement, on);
        self.sync();
    }
}

/// What the dialog decided: the spec for the engine, the statement block's columns when one is
/// to be written, and whether the upload is large enough to ask once more.
#[derive(Clone, Debug)]
pub struct Decided {
    pub spec: UploadSpec,
    pub statement: Option<StatementPlan>,
    pub large: bool,
}

/// What the statement block (U4) is written from: the target table as typed, and the pairs of
/// temporary and target columns to join by and to set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementPlan {
    pub target: String,
    pub keys: Vec<(String, String)>,
    pub sets: Vec<(String, String)>,
}

/// A name for the temporary table: `u_` and the first table the Local query reads, else
/// `upload`, as a plain lower-case identifier every engine takes without quotes.
pub fn suggest(sql: &str) -> String {
    let base = first_table(Engine::Sqlite, sql).unwrap_or_default();
    let base: String = base.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let base = base.trim_matches('_');
    if base.is_empty() { "upload".to_string() } else { format!("u_{base}").chars().take(60).collect() }
}

/// The large-upload question's text.
pub fn large_question(rows: u64, bytes: u64, target: &str) -> String {
    format!(
        "{} rows (about {}) go into a temporary table on {target}. Its temporary space (tempdb on SQL Server) is shared with everyone on the server.",
        thousands(rows),
        size(bytes as usize)
    )
}

/// How the dialog names the source: a pin by its name, a Local tab's result by the tab.
pub fn pin_label(name: &str) -> String {
    format!("the pin {name}")
}

/// The Local query that reads a whole pin.
pub fn pin_sql(name: &str) -> String {
    format!("SELECT * FROM {}", Engine::Sqlite.quote_ident(name))
}

form_overlay!(UploadForm);

#[cfg(test)]
mod tests;
