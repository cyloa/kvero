//! `settings.toml`: font, sizes, row limits, memory budget, keepalive. The user writes it by hand
//! or in the settings form, which changes only what the form changed ([`Settings::change`]):
//! comments, order and everything the program does not know stay as they are.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kvero_platform::paths::{self, NewFile};
use toml_edit::{DocumentMut, Item, Table, TableLike};

use super::fields::{Fields, Put, put, put_unless_default};
use super::{ConfigError, Field, Problem, Severity, Subject, parse_doc, read_file};

/// `settings.toml`. Every value has a default, so an empty or missing file is fine.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The UI font family; `None` uses the system's.
    pub ui_font: Option<String>,
    /// The monospace family, which the editor is set in; `None` uses the system's.
    pub mono_font: Option<String>,
    pub ui_size: f32,
    pub editor_size: f32,
    pub grid_size: f32,
    /// Rows loaded before a result pauses.
    pub row_page: u32,
    /// A result stops growing past this.
    pub memory_budget_mb: u64,
    /// The cell viewer shows a value up to this size whole; of a larger one, its start.
    pub cell_viewer_mb: u64,
    /// SSH keepalive interval; 0 turns keepalives off.
    pub keepalive_secs: u64,
    /// A paused result is cancelled after this long, as it holds a cursor and locks open;
    /// 0 never cancels.
    pub paused_timeout_minutes: u64,
    /// Lets the process dump core and be read through `/proc/<pid>/mem`, for crash debugging.
    /// Off, the window and `--exec` hold result rows no other process of the user can read.
    pub crash_dumps: bool,
    /// The Azure CLI that Entra ID logins run (`[azure] cli`); `None` looks for `az` on `PATH`.
    /// An app started from the desktop often has another `PATH` than the user's shell.
    pub azure_cli: Option<String>,
    /// The Azure view in the activity bar (`[azure] view`, PLAN-AZURE-VIEW section 3); off
    /// hides its icon for people without Azure.
    pub azure_view: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            ui_font: None,
            mono_font: None,
            // 13 px each, the body size of the design: the UI's other sizes are steps of it.
            ui_size: 9.75,
            editor_size: 9.75,
            grid_size: 9.75,
            row_page: 1000,
            memory_budget_mb: 256,
            cell_viewer_mb: 32,
            keepalive_secs: 30,
            paused_timeout_minutes: 10,
            crash_dumps: false,
            azure_cli: None,
            azure_view: true,
        }
    }
}

impl Settings {
    /// What the numbers may be, for the reader and for the form that asks for them: the three
    /// font sizes (points), then each setting by its name.
    pub const FONT_SIZES: RangeInclusive<f64> = 6.0..=72.0;
    pub const ROW_PAGE: RangeInclusive<f64> = 10.0..=1_000_000.0;
    pub const MEMORY_BUDGET_MB: RangeInclusive<f64> = 16.0..=65536.0;
    pub const CELL_VIEWER_MB: RangeInclusive<f64> = 1.0..=1024.0;
    pub const PAUSED_TIMEOUT_MINUTES: RangeInclusive<f64> = 0.0..=1440.0;
    pub const KEEPALIVE_SECS: RangeInclusive<f64> = 0.0..=3600.0;

    /// `~/.config/kvero/settings.toml`.
    pub fn default_path() -> PathBuf {
        kvero_platform::paths::config_dir().join("settings.toml")
    }

    /// Reads the file: the settings, and what was wrong in it. A value that is wrong keeps its
    /// default, with a problem saying so; a missing file is all defaults.
    pub fn load(path: &Path) -> Result<(Settings, Vec<Problem>), ConfigError> {
        match read_file(path)? {
            Some(text) => read(&text, Some(path)),
            None => Ok((Settings::default(), Vec::new())),
        }
    }

    pub fn parse(text: &str) -> Result<(Settings, Vec<Problem>), ConfigError> {
        read(text, None)
    }

    /// Writes what differs between `was` (the settings a form started from) and `new` into the
    /// file, and returns the settings as the file has them now, with what is still wrong in it.
    ///
    /// The file is read again first, so a setting changed there since by hand or by another
    /// window stays, unless the form changed the same one. A setting at its default is not added
    /// to the file. `wrong` is what the form said is wrong in the file: such a value becomes the
    /// one used in its place, which the form showed; every other value that was not changed stays
    /// as it is written. A file that cannot be read, or that has something else where a section
    /// belongs, is left as it is. It is written through a temporary file and a rename, as
    /// `connections.toml` is.
    pub fn change(path: &Path, was: &Settings, new: &Settings, wrong: &[Problem]) -> Result<(Settings, Vec<Problem>), ConfigError> {
        let text = read_file(path)?.unwrap_or_default();
        let (now, _) = read(&text, Some(path))?;
        let mut doc = parse_doc(&text, Some(path))?;
        let before = doc.to_string();
        let next = now.clone().with_changes(was, new);
        write(&mut doc, &now, &next, wrong).map_err(|message| ConfigError::Syntax { path: Some(path.to_path_buf()), message })?;
        let changed = doc.to_string();
        if changed != before {
            save(path, &with_ends_of(&text, &changed)).map_err(|error| ConfigError::Io { path: path.to_path_buf(), error })?;
        }
        read(&changed, Some(path))
    }

    /// These settings with each one that differs between `was` and `new` as `new` has it.
    fn with_changes(self, was: &Settings, new: &Settings) -> Settings {
        fn pick<T: PartialEq + Clone>(now: T, was: &T, new: &T) -> T {
            if was == new { now } else { new.clone() }
        }
        Settings {
            ui_font: pick(self.ui_font, &was.ui_font, &new.ui_font),
            mono_font: pick(self.mono_font, &was.mono_font, &new.mono_font),
            ui_size: pick(self.ui_size, &was.ui_size, &new.ui_size),
            editor_size: pick(self.editor_size, &was.editor_size, &new.editor_size),
            grid_size: pick(self.grid_size, &was.grid_size, &new.grid_size),
            row_page: pick(self.row_page, &was.row_page, &new.row_page),
            memory_budget_mb: pick(self.memory_budget_mb, &was.memory_budget_mb, &new.memory_budget_mb),
            cell_viewer_mb: pick(self.cell_viewer_mb, &was.cell_viewer_mb, &new.cell_viewer_mb),
            keepalive_secs: pick(self.keepalive_secs, &was.keepalive_secs, &new.keepalive_secs),
            paused_timeout_minutes: pick(self.paused_timeout_minutes, &was.paused_timeout_minutes, &new.paused_timeout_minutes),
            crash_dumps: pick(self.crash_dumps, &was.crash_dumps, &new.crash_dumps),
            azure_cli: pick(self.azure_cli, &was.azure_cli, &new.azure_cli),
            azure_view: pick(self.azure_view, &was.azure_view, &new.azure_view),
        }
    }

    pub fn memory_budget_bytes(&self) -> u64 {
        self.memory_budget_mb * 1024 * 1024
    }

    pub fn cell_viewer_bytes(&self) -> usize {
        (self.cell_viewer_mb * 1024 * 1024) as usize
    }

    pub fn keepalive(&self) -> Option<Duration> {
        (self.keepalive_secs > 0).then(|| Duration::from_secs(self.keepalive_secs))
    }

    pub fn paused_timeout(&self) -> Option<Duration> {
        (self.paused_timeout_minutes > 0).then(|| Duration::from_secs(self.paused_timeout_minutes * 60))
    }
}

/// Reads the settings section by section through [`Fields`], the reader of `connections.toml`
/// too. Each section and setting is named once, where it is read; what the file holds besides is
/// unknown. A value that is wrong keeps its default, with a warning saying so.
fn read(text: &str, path: Option<&Path>) -> Result<(Settings, Vec<Problem>), ConfigError> {
    let doc = parse_doc(text, path)?;
    let none = Table::new();
    // A section that is missing, or no table, reads as an empty one.
    let section = |name: &str| Fields::keeping_defaults(doc.get(name).and_then(Item::as_table_like).unwrap_or(&none), Subject::Settings(name.to_string()));
    let (mut font, mut results, mut ssh, mut debug, mut azure) = (section("font"), section("results"), section("ssh"), section("debug"), section("azure"));
    let d = Settings::default();
    let s = Settings {
        ui_font: font.string(Setting("ui")),
        mono_font: font.string(Setting("mono")),
        ui_size: font.number(Setting("ui_size"), Settings::FONT_SIZES, d.ui_size as f64) as f32,
        editor_size: font.number(Setting("editor_size"), Settings::FONT_SIZES, d.editor_size as f64) as f32,
        grid_size: font.number(Setting("grid_size"), Settings::FONT_SIZES, d.grid_size as f64) as f32,
        row_page: results.number(Setting("row_page"), Settings::ROW_PAGE, d.row_page as f64) as u32,
        memory_budget_mb: results.number(Setting("memory_budget_mb"), Settings::MEMORY_BUDGET_MB, d.memory_budget_mb as f64) as u64,
        cell_viewer_mb: results.number(Setting("cell_viewer_mb"), Settings::CELL_VIEWER_MB, d.cell_viewer_mb as f64) as u64,
        paused_timeout_minutes: results.number(Setting("paused_timeout_minutes"), Settings::PAUSED_TIMEOUT_MINUTES, d.paused_timeout_minutes as f64) as u64,
        keepalive_secs: ssh.number(Setting("keepalive_seconds"), Settings::KEEPALIVE_SECS, d.keepalive_secs as f64) as u64,
        crash_dumps: debug.bool_or(Setting("crash_dumps"), d.crash_dumps),
        azure_cli: azure.string(Setting("cli")),
        azure_view: azure.bool_or(Setting("view"), d.azure_view),
    };
    Ok((s, problems(&doc, [font, results, ssh, debug, azure])))
}

/// `changed`, a new text for the file that held `text`, with that one's line ends and byte order
/// mark, which the parser takes away: an editor on Windows writes both.
fn with_ends_of(text: &str, changed: &str) -> String {
    let mut out = String::new();
    if text.starts_with('\u{feff}') && !changed.starts_with('\u{feff}') {
        out.push('\u{feff}');
    }
    let crlf = text.find('\n').is_some_and(|i| text[..i].ends_with('\r'));
    if crlf {
        out.push_str(&changed.replace("\r\n", "\n").replace('\n', "\r\n"));
    } else {
        out.push_str(changed);
    }
    out
}

/// A section of the file being written: what of it changed, or is wrong and gives way.
struct Section<'a> {
    name: &'static str,
    table: &'a mut dyn TableLike,
    wrong: &'a [Problem],
}

impl Section<'_> {
    /// Whether the setting `key` is written at all.
    fn takes<V: PartialEq>(&self, key: &str, now: &V, next: &V) -> bool {
        let shown = |p: &Problem| matches!(&p.subject, Subject::Settings(s) if s == self.name) && p.field() == Some(key);
        now != next || self.wrong.iter().any(shown)
    }

    /// A setting that may be missing: a font, a program.
    fn text(&mut self, key: &'static str, now: &Option<String>, next: &Option<String>) {
        if self.takes(key, now, next) {
            put(self.table, Setting(key), next.as_ref());
        }
    }

    fn value<V: Put + PartialEq>(&mut self, key: &'static str, now: &V, next: &V, default: &V) {
        if self.takes(key, now, next) {
            put_unless_default(self.table, Setting(key), next, default);
        }
    }
}

/// Writes into the file's document what differs between `now`, which it says, and `next`, and
/// what is `wrong` in it. Every setting is taken apart here, so one the writer misses does not
/// compile. The error says which section is something else in the file.
fn write(doc: &mut DocumentMut, now: &Settings, next: &Settings, wrong: &[Problem]) -> Result<(), String> {
    let Settings {
        ui_font,
        mono_font,
        ui_size,
        editor_size,
        grid_size,
        row_page,
        memory_budget_mb,
        cell_viewer_mb,
        keepalive_secs,
        paused_timeout_minutes,
        crash_dumps,
        azure_cli,
        azure_view,
    } = next;
    let d = Settings::default();
    write_section(doc, "font", wrong, |s| {
        s.text("ui", &now.ui_font, ui_font);
        s.text("mono", &now.mono_font, mono_font);
        s.value("ui_size", &now.ui_size, ui_size, &d.ui_size);
        s.value("editor_size", &now.editor_size, editor_size, &d.editor_size);
        s.value("grid_size", &now.grid_size, grid_size, &d.grid_size);
    })?;
    write_section(doc, "results", wrong, |s| {
        s.value("row_page", &now.row_page, row_page, &d.row_page);
        s.value("memory_budget_mb", &now.memory_budget_mb, memory_budget_mb, &d.memory_budget_mb);
        s.value("cell_viewer_mb", &now.cell_viewer_mb, cell_viewer_mb, &d.cell_viewer_mb);
        s.value("paused_timeout_minutes", &now.paused_timeout_minutes, paused_timeout_minutes, &d.paused_timeout_minutes);
    })?;
    write_section(doc, "ssh", wrong, |s| s.value("keepalive_seconds", &now.keepalive_secs, keepalive_secs, &d.keepalive_secs))?;
    write_section(doc, "azure", wrong, |s| {
        s.text("cli", &now.azure_cli, azure_cli);
        s.value("view", &now.azure_view, azure_view, &d.azure_view);
    })?;
    write_section(doc, "debug", wrong, |s| s.value("crash_dumps", &now.crash_dumps, crash_dumps, &d.crash_dumps))
}

/// Lets `puts` write into the section `name`. One the file does not have is added at its end,
/// after its last comments, if there is anything to write into it.
fn write_section(doc: &mut DocumentMut, name: &'static str, wrong: &[Problem], puts: impl FnOnce(&mut Section)) -> Result<(), String> {
    if let Some(table) = doc.get_mut(name).and_then(Item::as_table_like_mut) {
        puts(&mut Section { name, table, wrong });
        return Ok(());
    }
    let mut t = Table::new();
    puts(&mut Section { name, table: &mut t, wrong });
    if t.is_empty() {
        return Ok(());
    }
    if doc.contains_key(name) {
        return Err(format!("\"{name}\" is not a [{name}] section"));
    }
    // Comments at the end of the file belong to what is before them: they stay over the new
    // section instead of going under it.
    let mut before = doc.trailing().as_str().unwrap_or_default().to_string();
    if !before.is_empty() && !before.ends_with('\n') {
        before.push('\n');
    }
    if !(doc.is_empty() && before.is_empty()) {
        before.push('\n');
    }
    doc.set_trailing("");
    t.decor_mut().set_prefix(before);
    doc.insert(name, Item::Table(t));
    Ok(())
}

/// Writes the file, private to the user, and its folder when there is none yet
/// ([`paths::replace`]).
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
        && !dir.exists()
    {
        paths::create_private_dir(dir)?;
    }
    paths::replace(path, text.as_bytes(), NewFile::Private)
}

/// The key of a setting in its section.
#[derive(Clone, Copy)]
struct Setting(&'static str);

impl From<Setting> for Field {
    fn from(s: Setting) -> Field {
        Field::Other(s.0.to_string())
    }
}

/// What was wrong in the file. What it holds that no setting reads goes first, in the order of
/// the file, as the file is read top down: a section no setting is in, one that is no table, a
/// key of a section no setting has. Then the values that are wrong, as they were read.
fn problems<const N: usize>(doc: &DocumentMut, sections: [Fields<'_, Setting>; N]) -> Vec<Problem> {
    let mut out = Vec::new();
    for (name, item) in doc.iter() {
        let at_file = |message| Problem::at(&Subject::File, Field::Other(name.to_string()), message, Severity::Warning);
        match sections.iter().find(|s| matches!(s.subject(), Subject::Settings(n) if n == name)) {
            None => out.push(at_file("unknown section, ignored")),
            Some(_) if !item.is_table_like() => out.push(at_file("expected a [section]")),
            Some(section) => out.extend(section.unknown()),
        }
    }
    for section in sections {
        out.extend(section.finish(()).1);
    }
    out
}

#[cfg(test)]
mod tests;
