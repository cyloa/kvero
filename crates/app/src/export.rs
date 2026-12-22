//! Export (Ctrl+E, PLAN section 10): CSV (RFC 4180, with the delimiter and byte order mark
//! options Excel needs), JSON lines or TSV, into a file whose path is typed with Tab completion
//! or chosen in the system's dialog ([`crate::browse`]), from one of two sources:
//!
//! - **the loaded rows**, in the grid's order (sorted and filtered as it shows them), from a copy
//!   of the result's chunks (they are shared, so the copy costs nothing);
//! - **the full result**, by running the query again on a session of its own: the rows go from
//!   that session to the file and never enter the grid store.
//!
//! Either way the export is the engine's job ([`Command::Export`]): it writes the rows on a
//! thread of its own, and a full result's session waits for that thread at every chunk, so a slow
//! disk holds the server back instead of filling memory. The window only shows what the engine
//! tells: the status bar shows the rows written while it runs; Esc (when no query runs in the
//! tab) or Ctrl+E again cancels it. The rows go into a temporary file beside the target, the
//! export's own ([`ExportFile`]), which the window creates private to the user (0600, it holds
//! customer data) and which takes the target's place only when the export is complete: a
//! cancelled or failed export, or quitting during one, removes it and leaves a file that was
//! there already as it was. Replacing a file is asked about first.
//!
//! The dialog starts from the choices of the last export ([`ExportChoices`]): the format, the
//! delimiter, the column names, the mark for Excel, and how each format writes NULL. The session
//! keeps them across restarts.
//!
//! The full result runs the SQL again, so it is offered only for SQL that does no more than
//! read, and only when a fresh session sees what the tab's does: not with a transaction open
//! in the tab. The fresh session first goes to the database the tab works in after `USE`;
//! settings or temporary tables of the tab's session are not there, and the dialog says so.

use std::path::{Path, PathBuf};
use std::time::Instant;

use kvero_core::driver::Engine;
use kvero_core::export::{CsvOptions, ExportFile, RowFormat, TsvOptions};
use kvero_engine::{Command, ExportId, ExportSource, TabId};
use kvero_platform::picker::{FileType, Purpose, Request};
use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::form::{Choice, Form, FormAction};
use kvero_ui::widgets::form_dialog::{FormDialog, Note};
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::browse::{BROWSE, Chosen, browse_hint, is_browse_key, starts_at};
use crate::files::{PathField, said};
use crate::fmt::thousands;
use crate::panel::{ModalReply, form_overlay};

/// An export about to start (kept while "Replace?" is asked).
#[derive(Clone, Debug)]
pub struct Plan {
    pub path: PathBuf,
    pub format: RowFormat,
    pub source: ExportSource,
}

/// A format the dialog offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    JsonLines,
    Tsv,
}

impl Format {
    /// The file extension of the format.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::JsonLines => "jsonl",
            Format::Tsv => "tsv",
        }
    }

    /// How the format writes NULL until another text is chosen: CSV an empty field, TSV `NULL`,
    /// as each did before the choice was there. JSON lines writes JSON's null and takes none.
    pub fn null_default(self) -> Option<&'static str> {
        match self {
            Format::Csv => Some(""),
            Format::JsonLines => None,
            Format::Tsv => Some("NULL"),
        }
    }
}

const FORMATS: [(Format, &str); 3] = [(Format::Csv, "CSV"), (Format::JsonLines, "JSON lines"), (Format::Tsv, "TSV")];
const DELIMITERS: [(char, &str); 4] = [(',', "Comma  ,"), (';', "Semicolon  ;"), ('\t', "Tab"), ('|', "Pipe  |")];
/// The texts NULL can be written as: a fixed few that cover the common imports, so a typo
/// cannot make a NULL text that the import does not know. Empty is what spreadsheets read,
/// `NULL` what most tools write, and `\N` what MySQL's `LOAD DATA` and PostgreSQL's `COPY`
/// read.
const NULLS: [(&str, &str); 3] = [("", "Empty"), ("NULL", "NULL"), ("\\N", "\\N")];

/// The choices an export dialog starts from: those of the last export, which the session keeps.
/// "NULL as" is each format's own, so a CSV export's choice does not change how the next TSV
/// one writes NULL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportChoices {
    pub format: Format,
    pub delimiter: char,
    pub header: bool,
    pub bom: bool,
    /// How CSV writes NULL, and how TSV does: one of the texts of [`NULLS`].
    pub csv_null: &'static str,
    pub tsv_null: &'static str,
}

impl Default for ExportChoices {
    fn default() -> ExportChoices {
        ExportChoices {
            format: Format::Csv,
            delimiter: ',',
            header: true,
            bom: false,
            csv_null: Format::Csv.null_default().unwrap_or(""),
            tsv_null: Format::Tsv.null_default().unwrap_or("NULL"),
        }
    }
}

impl ExportChoices {
    /// How `format` writes NULL; `None` for JSON lines, which writes JSON's null.
    pub fn null(&self, format: Format) -> Option<&'static str> {
        match format {
            Format::Csv => Some(self.csv_null),
            Format::JsonLines => None,
            Format::Tsv => Some(self.tsv_null),
        }
    }

    fn set_null(&mut self, format: Format, null: &'static str) {
        match format {
            Format::Csv => self.csv_null = null,
            Format::JsonLines => {}
            Format::Tsv => self.tsv_null = null,
        }
    }

    /// The choices as lines of `key value` for the session file.
    pub fn encode(&self) -> Vec<(&'static str, String)> {
        let null = |n: &str| NULLS.iter().find(|(t, _)| *t == n).map_or("Empty", |(_, label)| *label).to_string();
        vec![
            ("export-format", self.format.extension().to_string()),
            ("export-delimiter", u32::from(self.delimiter).to_string()),
            ("export-header", u8::from(self.header).to_string()),
            ("export-bom", u8::from(self.bom).to_string()),
            ("export-null-csv", null(self.csv_null)),
            ("export-null-tsv", null(self.tsv_null)),
        ]
    }

    /// Takes in a line of the session file; false for a key that is not one of these. A value
    /// the dialog does not offer leaves the choice as it was.
    pub fn decode(&mut self, key: &str, value: &str) -> bool {
        let null = || NULLS.iter().find(|(_, label)| *label == value).map(|(t, _)| *t);
        match key {
            "export-format" => {
                if let Some((f, _)) = FORMATS.iter().find(|(f, _)| f.extension() == value) {
                    self.format = *f;
                }
            }
            "export-delimiter" => {
                if let Some((d, _)) = DELIMITERS.iter().find(|(d, _)| value.parse::<u32>().ok() == Some(u32::from(*d))) {
                    self.delimiter = *d;
                }
            }
            "export-header" => self.header = value != "0",
            "export-bom" => self.bom = value == "1",
            "export-null-csv" => self.csv_null = null().unwrap_or(self.csv_null),
            "export-null-tsv" => self.tsv_null = null().unwrap_or(self.tsv_null),
            _ => return false,
        }
        true
    }
}

/// Whether the full result can be exported by running its SQL again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FullResult {
    Offered,
    /// Offered, though the fresh session lacks something the tab's has: what, for the dialog.
    Warned(String),
    /// Not offered, only the loaded rows: why, for the dialog.
    NotOffered(String),
}

/// The result an export dialog is for.
#[derive(Clone, Debug)]
pub struct Exported {
    pub tab: TabId,
    /// The result's name as its sub-tab shows it ("orders"), for the title; empty for none.
    pub name: String,
    pub connection: String,
    pub dialect: Engine,
    /// The SQL the full result runs again.
    pub sql: String,
    /// Loaded rows; `complete` when that is all of them, `viewed` when sorted or filtered.
    pub rows: u64,
    pub columns: usize,
    pub complete: bool,
    pub viewed: bool,
    pub full: FullResult,
    /// The database the tab's session works in after `USE`, when it is not the profile's.
    pub database: Option<String>,
    /// The result the rows came from ([`crate::results::ResultKey`]): the export writes that
    /// result or none, whatever the tab shows when the dialog is confirmed.
    pub result: crate::results::ResultKey,
}

/// What a button of the export dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportButton {
    Cancel,
    Export,
    /// The system's file dialog, for the path.
    Browse,
}

/// The export dialog.
pub struct ExportForm {
    dialog: FormDialog<ExportButton>,
    pub(crate) tab: TabId,
    format: Choice<Format>,
    delimiter: Choice<char>,
    null: Choice<&'static str>,
    /// How each format writes NULL as chosen: "NULL as" shows the chosen format's.
    nulls: ExportChoices,
    bom: usize,
    header: usize,
    /// Whether the full result is chosen (the loaded rows when not).
    source: Choice<bool>,
    path: PathField,
    /// Browse… is there.
    browse: bool,
    /// The file the system's dialog put into the path field.
    chosen: Option<Chosen>,
    /// The connection and SQL of the result, for the full re-run.
    pub(crate) connection: String,
    pub(crate) sql: String,
    pub(crate) dialect: Engine,
    /// Where the full re-run goes first (`USE`), as the tab's session did.
    pub(crate) database: Option<String>,
    /// The result the dialog was opened on ([`Exported::result`]).
    pub(crate) result: crate::results::ResultKey,
    /// The result's time range (Azure Monitor Logs): the full re-run sends the same fixed one,
    /// so the file has the rows the grid shows.
    pub(crate) range: Option<kvero_core::driver::RunRange>,
    full_offered: bool,
    /// How the choice of the loaded rows reads ("The 2 rows loaded, as sorted and filtered").
    loaded: String,
}

impl ExportForm {
    /// The dialog for the result `of`, to `path` at first, with the choices of the `last` export chosen.
    pub fn new(of: Exported, path: &str, last: &ExportChoices) -> ExportForm {
        let Exported { tab, name, connection, dialect, sql, rows, columns, complete, viewed, full, database, result } = of;
        // Grouped as the connection form is: what goes out, where it goes (the path on a row
        // of its own), and how the text is written.
        let mut f = Form::new();
        f.set_columns(2);
        f.group("What");
        let format = f.add_enum("Format", &FORMATS, &last.format);
        let loaded = format!(
            "The {} row{} loaded{}",
            thousands(rows),
            if rows == 1 { "" } else { "s" },
            if viewed {
                ", as sorted and filtered"
            } else if complete {
                ""
            } else {
                " so far"
            }
        );
        let full_offered = !matches!(full, FullResult::NotOffered(_));
        let rerun = (true, "The full result: the query runs again");
        let (choices, first): (Vec<(bool, &str)>, bool) = match &full {
            FullResult::NotOffered(_) => (vec![(false, loaded.as_str())], false),
            // With a warning the full result is there to choose, not chosen.
            FullResult::Warned(_) => (vec![(false, loaded.as_str()), rerun], false),
            FullResult::Offered => (vec![(false, loaded.as_str()), rerun], !(complete || viewed)),
        };
        let source = f.add_enum("Rows", &choices, &first);
        f.group("Where");
        let p = PathField::add(&mut f, path, false);
        f.wide(p.field());
        f.group("Options");
        let delimiter = f.add_enum("Delimiter", &DELIMITERS, &last.delimiter);
        // JSON lines takes none: CSV's shows until another format is chosen.
        let null = f.add_enum("NULL as", &NULLS, &last.null(last.format).unwrap_or(last.csv_null));
        let header = f.add_checkbox("Column names first", last.header);
        // For Excel, which also runs text that looks like a formula: with the mark on, such text
        // gets a leading ' (`CsvOptions::excel_safe` follows `bom`).
        let bom = f.add_checkbox("For Excel: byte order mark, and ' before text that starts like a formula", last.bom);
        f.wide(bom);
        f.add_button("Cancel", ButtonKind::Normal, ExportButton::Cancel);
        f.add_button("Export", ButtonKind::Primary, ExportButton::Export);
        // What runs again, and where; or why it does not.
        let mut blocks = Vec::new();
        let mut intro = String::from("The loaded rows are written as the grid shows them.");
        match &full {
            FullResult::NotOffered(why) => intro.push_str(&format!(" The full result is not offered: {why}")),
            _ => intro.push_str(" The full result runs this again on a session of its own and streams every row into the file without keeping it:"),
        }
        blocks.push(Block::Text(intro));
        blocks.push(Block::Listing(crate::safety::sql_excerpt(&sql)));
        let mut after = Vec::new();
        if let (true, Some(db)) = (full_offered, &database) {
            after.push(format!("It runs in {db}, the database this tab works in."));
        }
        if let FullResult::Warned(w) = &full {
            after.push(w.clone());
        }
        if !after.is_empty() {
            blocks.push(Block::Text(after.join("\n")));
        }
        let title = if name.is_empty() { "Export the result".to_string() } else { format!("Export {name}") };
        let mut dialog = FormDialog::new(&title, "", f);
        dialog.subtitle = format!(
            "{} row{}{} · {columns} column{}",
            thousands(rows),
            if rows == 1 { "" } else { "s" },
            if complete || viewed { "" } else { " so far" },
            if columns == 1 { "" } else { "s" }
        );
        dialog.body = Body::new(blocks);
        dialog.keys = vec![("Ctrl+Enter".into(), "exports".into()), ("Tab".into(), "completes the path".into())];
        dialog.width = 560.0;
        ExportForm {
            dialog,
            tab,
            format,
            delimiter,
            null,
            nulls: last.clone(),
            bom,
            header,
            source,
            path: p,
            browse: false,
            chosen: None,
            connection,
            sql,
            dialect,
            database,
            result,
            range: None,
            full_offered,
            loaded,
        }
    }

    /// Input; what the window does about it. Tab in the path completes it, and another format
    /// gives the file name its extension.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, base: &Path) -> ModalReply<ExportButton> {
        if self.browse && is_browse_key(input) && !self.dialog.form.choice_open() {
            return ModalReply::Act(ExportButton::Browse);
        }
        if self.path.tab(&mut self.dialog, input, base) {
            return ModalReply::Redraw(true);
        }
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Changed(i)) if i == self.format.field() => {
                self.format_changed();
                ModalReply::Redraw(true)
            }
            Reply::Action(FormAction::Changed(i)) if i == self.null.field() => {
                self.null_changed();
                ModalReply::Redraw(true)
            }
            r => ModalReply::of_form(r, ExportButton::Cancel),
        }
    }

    /// Adds Browse… beside the path: this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.dialog.form.add_side_button(self.path.field(), BROWSE, ExportButton::Browse);
        // Three keys share the footer with the buttons, so Tab's is said in a word.
        self.dialog.keys.truncate(1);
        self.dialog.keys.extend([("Tab".into(), "completes".into()), browse_hint()]);
    }

    /// The system's dialog for the file to export to, with the name the field has.
    pub fn request(&self, base: &Path) -> Request {
        let (folder, name) = starts_at(&self.path_text(), base);
        let format = self.dialog.form.get(&self.format);
        let label = FORMATS.iter().find(|(f, _)| *f == format).map_or("", |(_, l)| l);
        let types = vec![FileType::new(&format!("{label} files"), &[format.extension()])];
        Request { purpose: Purpose::Save, title: self.dialog.title.clone(), folder: Some(folder), name, types, owner: None }
    }

    /// Puts `path`, chosen in the system's dialog, into the path field. The export starts with
    /// its button only: the format and the rest of the choices are still to be made.
    pub fn choose(&mut self, host: &mut dyn Host, path: PathBuf) {
        let chosen = Chosen::new(path);
        self.path.set_text(&mut self.dialog, chosen.text());
        self.path.focus_end(&mut self.dialog, host);
        self.dialog.notes.clear();
        self.chosen = Some(chosen);
    }

    /// Whether `path` was chosen in the system's dialog, which asked about replacing it.
    pub fn may_replace(&self, path: &Path) -> bool {
        self.chosen.as_ref().is_some_and(|c| c.may_replace(&self.path_text(), path))
    }

    /// The panel the form is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<ExportButton> {
        &self.dialog
    }

    /// Says `text` under the fields, in red when it is an error; `None` takes away what is said.
    pub fn say(&mut self, text: Option<&str>, error: bool) {
        self.dialog.notes = said(text, error);
    }

    /// The path field takes the keyboard, the caret before the extension: the name is what is
    /// usually changed.
    pub fn focus_path(&mut self, host: &mut dyn Host) {
        self.dialog.form.focus_field(host, self.path.field());
        let field = self.dialog.form.field_input(self.path.field());
        let end = field.end();
        let v = field.text();
        let at = v.rfind('.').filter(|&d| d > v.rfind('/').map_or(0, |s| s + 1)).unwrap_or(v.len());
        field.set_cursor(kvero_ui::widgets::textfield::Pos::new(end.line, at));
    }

    /// What the dialog says under its title: what runs again, and why not.
    pub fn message(&self) -> String {
        self.dialog.body.plain()
    }

    /// The path as typed.
    pub fn path_text(&self) -> String {
        self.path.text(&self.dialog)
    }

    pub fn set_path_text(&mut self, text: &str) {
        self.path.set_text(&mut self.dialog, text);
    }

    /// Chooses a format, as the choice does: a file name ending in another format's extension
    /// follows.
    pub fn set_format(&mut self, format: Format) {
        self.dialog.form.set(&self.format, &format);
        self.format_changed();
    }

    pub fn set_delimiter(&mut self, delimiter: char) {
        self.dialog.form.set(&self.delimiter, &delimiter);
    }

    /// Whether the column names go first, as the box does.
    pub fn set_header(&mut self, on: bool) {
        self.dialog.form.set_checked(self.header, on);
    }

    /// Chooses how NULL is written, as the choice does: one of `""`, `NULL` and `\N`, for the
    /// format chosen. Another format keeps its own.
    pub fn set_null(&mut self, null: &'static str) {
        self.dialog.form.set(&self.null, &null);
        self.null_changed();
    }

    /// "NULL as" was chosen: the format chosen writes NULL so from now on.
    fn null_changed(&mut self) {
        let (format, null) = (self.dialog.form.get(&self.format), self.null_text());
        self.nulls.set_null(format, null);
    }

    /// The choices as they are now, for the next export to start from.
    pub fn choices(&self) -> ExportChoices {
        let f = &self.dialog.form;
        ExportChoices {
            format: f.get(&self.format),
            delimiter: f.get(&self.delimiter),
            header: f.checked(self.header),
            bom: f.checked(self.bom),
            ..self.nulls.clone()
        }
    }

    /// How NULL is written, as the choice shows it.
    pub fn null_text(&self) -> &'static str {
        self.dialog.form.get(&self.null)
    }

    /// The title, which names the result.
    pub fn title(&self) -> &str {
        &self.dialog.title
    }

    /// Chooses the full result, or the loaded rows; the full result only where it is offered.
    pub fn set_full(&mut self, full: bool) {
        self.dialog.form.set(&self.source, &full);
    }

    /// What the full result runs: the SQL, after a `USE` of the tab's database where the tab's
    /// session moved to another one. PostgreSQL's and SQLite's sessions never move, and Azure
    /// Monitor Logs has no databases.
    pub fn rerun_sql(&self) -> String {
        match (&self.database, self.dialect) {
            (Some(db), Engine::Mssql | Engine::Mysql) => format!("USE {};\n{}", self.dialect.quote_ident(db), self.sql),
            (None, _) | (_, Engine::Postgres | Engine::Sqlite | Engine::AzureLogs) => self.sql.clone(),
        }
    }

    /// The format chosen changed: a file name ending in another format's extension follows, and
    /// "NULL as" shows the format's own.
    fn format_changed(&mut self) {
        let format = self.dialog.form.get(&self.format);
        if let Some(null) = self.nulls.null(format) {
            self.dialog.form.set(&self.null, &null);
        }
        let ext = format.extension();
        let v = self.path_text();
        for (other, _) in FORMATS {
            if let Some(stem) = v.strip_suffix(&format!(".{}", other.extension())) {
                self.path.set_text(&mut self.dialog, &format!("{stem}.{ext}"));
                break;
            }
        }
    }

    /// The format with its options as chosen.
    pub fn export_format(&self) -> RowFormat {
        let f = &self.dialog.form;
        let header = f.checked(self.header);
        match f.get(&self.format) {
            Format::JsonLines => RowFormat::JsonLines,
            Format::Tsv => RowFormat::Tsv(TsvOptions { header, null: self.null_text().into(), ..TsvOptions::default() }),
            Format::Csv => RowFormat::Csv(CsvOptions {
                delimiter: f.get(&self.delimiter),
                bom: f.checked(self.bom),
                header,
                null: self.null_text().into(),
                ..CsvOptions::default()
            }),
        }
    }

    /// Whether the full result is chosen.
    pub fn full(&self) -> bool {
        self.full_offered && self.dialog.form.get(&self.source)
    }

    /// How the choice of the loaded rows reads.
    pub fn loaded_label(&self) -> &str {
        &self.loaded
    }

    /// Whether the full result is there to choose.
    pub fn full_offered(&self) -> bool {
        self.full_offered
    }

    /// The path typed, `~` expanded and relative to `base`, or the file chosen; the format's
    /// extension added when the name has none.
    pub fn path(&self, base: &Path) -> Option<PathBuf> {
        let text = self.path_text();
        let v = text.trim();
        if v.is_empty() || v.ends_with('/') {
            return None;
        }
        let mut p = self.chosen.as_ref().and_then(|c| c.path(&text)).map_or_else(|| base.join(crate::files::expand(v)), Path::to_path_buf);
        if p.extension().is_none() {
            p.set_extension(self.dialog.form.get(&self.format).extension());
        }
        Some(p)
    }

    /// Says what went wrong under the path field.
    pub fn problem(&mut self, text: &str) {
        PathField::problem(&mut self.dialog, text);
    }

    /// The lines under the fields: the matches of a completion, or what went wrong.
    pub fn notes(&self) -> &[Note] {
        &self.dialog.notes
    }
}

form_overlay!(ExportForm);

/// An export under way, as the engine tells of it.
pub struct Job {
    /// The number its events carry.
    pub export: ExportId,
    pub path: PathBuf,
    /// The temporary file the rows go to until the export is complete.
    pub part: PathBuf,
    pub started: Instant,
    /// The rows written, as the engine last told.
    rows: u64,
    /// A cancel was sent: the status bar says so until the export ends.
    pub cancelling: bool,
    /// The full result: its SQL runs again, and goes into the history.
    pub full: bool,
}

impl Job {
    /// Creates the temporary file of `plan`'s export and the command that hands it to the
    /// engine as export `export`. A file that cannot be made is said here, in the dialog.
    pub fn start(plan: Plan, export: ExportId, now: Instant) -> Result<(Job, Command), String> {
        let file = ExportFile::create(&plan.path).map_err(|e| format!("{}: {e}", crate::files::display(&plan.path)))?;
        let full = matches!(plan.source, ExportSource::Full { .. });
        let job = Job { export, path: plan.path, part: file.part().to_path_buf(), started: now, rows: 0, cancelling: false, full };
        Ok((job, Command::Export { export, source: plan.source, format: plan.format, file }))
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// The engine told the rows written so far.
    pub fn progress(&mut self, rows: u64) {
        self.rows = rows;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(rows: u64, complete: bool, full: FullResult) -> Exported {
        Exported {
            tab: 1,
            name: String::new(),
            connection: "c".into(),
            dialect: Engine::Mysql,
            sql: "SELECT 1".into(),
            rows,
            columns: 1,
            complete,
            viewed: false,
            full,
            database: None,
            result: crate::results::ResultKey { run: 1, set: 0 },
        }
    }

    #[test]
    fn the_form() {
        let mut f = ExportForm::new(of(1000, false, FullResult::Offered), "out.csv", &ExportChoices::default());
        assert!(f.full(), "a paused result exports in full by default");
        assert!(f.message().contains("SELECT 1"), "the dialog shows what runs again");
        assert_eq!(f.rerun_sql(), "SELECT 1");
        f.database = Some("tenant b".into());
        assert_eq!(f.rerun_sql(), "USE `tenant b`;\nSELECT 1", "where the tab's session went");
        f.set_format(Format::JsonLines);
        assert_eq!(f.path_text(), "out.jsonl");
        assert_eq!(f.export_format(), RowFormat::JsonLines);
        f.set_path_text("report");
        assert_eq!(f.path(Path::new("/tmp")), Some(PathBuf::from("/tmp/report.jsonl")));
        f.set_path_text("dir/");
        assert_eq!(f.path(Path::new("/tmp")), None);
        let f = ExportForm::new(of(10, true, FullResult::Offered), "out.csv", &ExportChoices::default());
        assert!(!f.full());
        assert_eq!(f.export_format(), RowFormat::Csv(CsvOptions::default()));
        // SQL that does more than read is never run again: only the loaded rows.
        let mut f = ExportForm::new(of(1000, false, FullResult::NotOffered("it writes".into())), "out.csv", &ExportChoices::default());
        f.set_full(true);
        assert!(!f.full() && !f.full_offered());
        assert!(f.message().contains("it writes"));
        // A warning leaves the choice to the user, the loaded rows first.
        let f = ExportForm::new(of(1000, false, FullResult::Warned("no temp tables".into())), "out.csv", &ExportChoices::default());
        assert!(!f.full() && f.full_offered());
    }

    /// The title names the result where it has a name; "NULL as" is each format's own: CSV's
    /// empty and TSV's `NULL` until chosen, and a choice for one format leaves the other's.
    #[test]
    fn the_title_and_null_as() {
        let f = ExportForm::new(of(1, true, FullResult::Offered), "out.csv", &ExportChoices::default());
        assert_eq!(f.title(), "Export the result");
        let mut f = ExportForm::new(Exported { name: "orders".into(), ..of(1, true, FullResult::Offered) }, "out.csv", &ExportChoices::default());
        assert_eq!(f.title(), "Export orders");
        assert_eq!(f.null_text(), "");
        f.set_format(Format::Tsv);
        assert_eq!(f.null_text(), "NULL");
        assert_eq!(f.export_format(), RowFormat::Tsv(TsvOptions::default()));
        f.set_format(Format::JsonLines);
        f.set_format(Format::Csv);
        assert_eq!(f.null_text(), "");
        f.set_null("\\N");
        f.set_format(Format::Tsv);
        assert_eq!(f.export_format(), RowFormat::Tsv(TsvOptions::default()), "TSV keeps its own");
        f.set_null("");
        f.set_format(Format::JsonLines);
        f.set_format(Format::Csv);
        assert_eq!(f.export_format(), RowFormat::Csv(CsvOptions { null: "\\N".into(), ..CsvOptions::default() }));
        let c = f.choices();
        assert_eq!((c.format, c.csv_null, c.tsv_null), (Format::Csv, "\\N", ""));
    }

    /// A dialog starts from the choices given, and the choices go into the session's lines and
    /// come back from them; a value the dialog does not offer is passed over.
    #[test]
    fn choices_start_the_dialog_and_round_trip() {
        let choices = ExportChoices { format: Format::Tsv, delimiter: ';', header: false, bom: true, csv_null: "NULL", tsv_null: "\\N" };
        let mut f = ExportForm::new(of(1, true, FullResult::Offered), "out.tsv", &choices);
        assert_eq!(f.export_format(), RowFormat::Tsv(TsvOptions { header: false, null: "\\N".into(), ..TsvOptions::default() }));
        assert_eq!(f.choices(), choices);
        f.set_format(Format::Csv);
        assert_eq!(f.export_format(), RowFormat::Csv(CsvOptions { delimiter: ';', bom: true, header: false, null: "NULL".into(), ..CsvOptions::default() }));
        let mut back = ExportChoices::default();
        for (k, v) in choices.encode() {
            assert!(back.decode(k, &v), "{k}");
        }
        assert_eq!(back, choices);
        let mut back = ExportChoices::default();
        for (k, v) in [("export-format", "xlsx"), ("export-delimiter", "66"), ("export-null-csv", "nil")] {
            assert!(back.decode(k, v));
        }
        assert_eq!(back, ExportChoices::default());
        assert!(!back.decode("tab", "a"));
    }
}
