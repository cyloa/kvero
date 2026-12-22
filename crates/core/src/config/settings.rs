//! `settings.toml`: font, sizes, row limits, memory budget, keepalive. The program only reads it;
//! the user writes it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use toml_edit::{DocumentMut, Item, Table};

use super::fields::Fields;
use super::{ConfigError, Field, Problem, Severity, Subject, parse_doc, read_file};

/// `settings.toml`. Every value has a default, so an empty or missing file is fine.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The UI font family; `None` uses the system's.
    pub ui_font: Option<String>,
    /// The monospace family for the editor and the grid; `None` uses the system's.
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
        ui_size: font.number(Setting("ui_size"), 6.0..=72.0, d.ui_size as f64) as f32,
        editor_size: font.number(Setting("editor_size"), 6.0..=72.0, d.editor_size as f64) as f32,
        grid_size: font.number(Setting("grid_size"), 6.0..=72.0, d.grid_size as f64) as f32,
        row_page: results.number(Setting("row_page"), 10.0..=1_000_000.0, d.row_page as f64) as u32,
        memory_budget_mb: results.number(Setting("memory_budget_mb"), 16.0..=65536.0, d.memory_budget_mb as f64) as u64,
        cell_viewer_mb: results.number(Setting("cell_viewer_mb"), 1.0..=1024.0, d.cell_viewer_mb as f64) as u64,
        paused_timeout_minutes: results.number(Setting("paused_timeout_minutes"), 0.0..=1440.0, d.paused_timeout_minutes as f64) as u64,
        keepalive_secs: ssh.number(Setting("keepalive_seconds"), 0.0..=3600.0, d.keepalive_secs as f64) as u64,
        crash_dumps: debug.bool_or(Setting("crash_dumps"), d.crash_dumps),
        azure_cli: azure.string(Setting("cli")),
        azure_view: azure.bool_or(Setting("view"), d.azure_view),
    };
    Ok((s, problems(&doc, [font, results, ssh, debug, azure])))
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
