//! The settings (Ctrl+,): the form over `settings.toml`. It starts from what the file says as it
//! opens, and Save writes what was changed in it and nothing else ([`Settings::change`]). What
//! the settings do once saved is the window's (`state::settings`).
//!
//! A number or a font left empty is the default, which its empty field shows. What is wrong in the
//! file is said under its field.

use std::ops::RangeInclusive;
use std::path::Path;

use kvero_core::config::{Problem, Settings, Subject};
use kvero_platform::picker::{Purpose, Request};
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::browse::{BROWSE, complete_typed, is_browse_key, starts_at_saved, type_into};
use crate::panel::{ModalReply, form_overlay};

/// What a button of the settings asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsButton {
    /// Every field as Kvero has it without a file, still to be saved.
    Defaults,
    Cancel,
    Save,
    /// The system's file dialog, for the Azure CLI.
    Browse,
}

/// The settings that are numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Num {
    UiSize,
    EditorSize,
    GridSize,
    RowPage,
    MemoryBudget,
    CellViewer,
    PausedTimeout,
    Keepalive,
}

impl Num {
    const ALL: [Num; 8] = [Num::UiSize, Num::EditorSize, Num::GridSize, Num::RowPage, Num::MemoryBudget, Num::CellViewer, Num::PausedTimeout, Num::Keepalive];

    fn of(self, s: &Settings) -> f64 {
        match self {
            // By way of its text: an f32 made an f64 has digits nobody wrote.
            Num::UiSize => decimal(s.ui_size),
            Num::EditorSize => decimal(s.editor_size),
            Num::GridSize => decimal(s.grid_size),
            Num::RowPage => f64::from(s.row_page),
            Num::MemoryBudget => s.memory_budget_mb as f64,
            Num::CellViewer => s.cell_viewer_mb as f64,
            Num::PausedTimeout => s.paused_timeout_minutes as f64,
            Num::Keepalive => s.keepalive_secs as f64,
        }
    }

    fn put(self, s: &mut Settings, v: f64) {
        match self {
            Num::UiSize => s.ui_size = v as f32,
            Num::EditorSize => s.editor_size = v as f32,
            Num::GridSize => s.grid_size = v as f32,
            Num::RowPage => s.row_page = v as u32,
            Num::MemoryBudget => s.memory_budget_mb = v as u64,
            Num::CellViewer => s.cell_viewer_mb = v as u64,
            Num::PausedTimeout => s.paused_timeout_minutes = v as u64,
            Num::Keepalive => s.keepalive_secs = v as u64,
        }
    }

    /// What it may be, as the file's reader has it.
    fn range(self) -> RangeInclusive<f64> {
        match self {
            Num::UiSize | Num::EditorSize | Num::GridSize => Settings::FONT_SIZES,
            Num::RowPage => Settings::ROW_PAGE,
            Num::MemoryBudget => Settings::MEMORY_BUDGET_MB,
            Num::CellViewer => Settings::CELL_VIEWER_MB,
            Num::PausedTimeout => Settings::PAUSED_TIMEOUT_MINUTES,
            Num::Keepalive => Settings::KEEPALIVE_SECS,
        }
    }

    /// A size may have a fraction, the others count something.
    fn whole(self) -> bool {
        !matches!(self, Num::UiSize | Num::EditorSize | Num::GridSize)
    }

    /// The number `text` says, or why it will not do; the default for no text.
    fn read(self, text: &str) -> Result<f64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(self.of(&Settings::default()));
        }
        let range = self.range();
        // "9,5" as much as "9.5" for a size. In a whole number a comma groups the digits, and
        // "1,000" read as 1 would be taken without a word.
        let typed = if self.whole() { text.parse::<f64>() } else { text.replace(',', ".").parse() };
        let n = typed.ok().filter(|n| range.contains(n) && !(self.whole() && n.fract() != 0.0));
        n.ok_or_else(|| format!("must be {}between {} and {}", if self.whole() { "a whole number " } else { "" }, range.start(), range.end()))
    }
}

fn decimal(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// A setting in the form: where it stands in the file, its field, and the note under it, if it
/// has one, which an error takes the place of.
struct Place {
    section: &'static str,
    key: &'static str,
    field: usize,
    hint: &'static str,
}

/// The settings form.
pub struct SettingsForm {
    dialog: FormDialog<SettingsButton>,
    /// What the file said as the form opened, and what was wrong in it.
    was: Settings,
    problems: Vec<Problem>,
    places: Vec<Place>,
    ui_font: usize,
    mono_font: usize,
    numbers: [usize; Num::ALL.len()],
    azure_cli: usize,
    azure_view: usize,
    crash_dumps: usize,
    /// Browse… is there.
    browse: bool,
}

/// The width of the interface font's size, beside the font.
const SIZE_WIDTH: f32 = 72.0;

impl SettingsForm {
    /// The form over the file at `path`, which says `was` and has `problems`.
    pub fn new(path: &Path, was: Settings, problems: &[Problem]) -> SettingsForm {
        let mut f = Form::new();
        let mut places = Vec::new();
        let mut at = |section, key, field, hint| places.push(Place { section, key, field, hint });
        let default = Settings::default();
        let number = |f: &mut Form<SettingsButton>, label: &str, n: Num| {
            let i = f.add_text(label, &n.of(&was).to_string());
            f.set_placeholder(i, &n.of(&default).to_string());
            i
        };
        f.set_columns(2);
        f.group("Fonts");
        let ui_font = f.add_text("Interface font and size (pt)", was.ui_font.as_deref().unwrap_or(""));
        let ui_size = number(&mut f, "Interface size (pt)", Num::UiSize);
        f.beside(ui_size, SIZE_WIDTH);
        let mono_font = f.add_text("Editor font", was.mono_font.as_deref().unwrap_or(""));
        for i in [ui_font, mono_font] {
            f.set_placeholder(i, "system default");
        }
        let editor_size = number(&mut f, "Editor size (pt)", Num::EditorSize);
        let grid_size = number(&mut f, "Grid size (pt)", Num::GridSize);
        at("font", "ui", ui_font, "");
        at("font", "ui_size", ui_size, "");
        at("font", "mono", mono_font, "");
        at("font", "editor_size", editor_size, "");
        at("font", "grid_size", grid_size, "");
        f.group("Results");
        let row_page = number(&mut f, "Rows per page", Num::RowPage);
        let paused = number(&mut f, "Paused result timeout (min, 0 = off)", Num::PausedTimeout);
        let memory = number(&mut f, "Memory limit per result (MB)", Num::MemoryBudget);
        let viewer = number(&mut f, "Cell viewer limit (MB)", Num::CellViewer);
        at("results", "row_page", row_page, "");
        at("results", "paused_timeout_minutes", paused, "");
        at("results", "memory_budget_mb", memory, "");
        at("results", "cell_viewer_mb", viewer, "");
        f.group("Azure");
        let azure_view = f.add_checkbox("Show the Azure view", was.azure_view);
        f.wide(azure_view);
        at("azure", "view", azure_view, "Turning it off also hides the activity bar");
        let azure_cli = f.add_text("Azure CLI", was.azure_cli.as_deref().unwrap_or(""));
        f.set_placeholder(azure_cli, "az from PATH");
        f.wide(azure_cli);
        at("azure", "cli", azure_cli, "");
        f.group("Advanced");
        let keepalive = number(&mut f, "SSH keepalive (s, 0 = off)", Num::Keepalive);
        at("ssh", "keepalive_seconds", keepalive, "");
        let crash_dumps = f.add_checkbox("Allow crash dumps", was.crash_dumps);
        at("debug", "crash_dumps", crash_dumps, "Dumps can contain rows and passwords");
        f.add_button_left("Restore defaults", ButtonKind::Normal, SettingsButton::Defaults);
        f.add_button("Cancel", ButtonKind::Normal, SettingsButton::Cancel);
        f.add_button("Save", ButtonKind::Primary, SettingsButton::Save);
        let mut dialog = FormDialog::new("Settings", "", f);
        dialog.subtitle = crate::files::display(path);
        dialog.width = PANEL_WIDE;
        let mut s = SettingsForm {
            dialog,
            was,
            problems: problems.to_vec(),
            places,
            ui_font,
            mono_font,
            numbers: [ui_size, editor_size, grid_size, row_page, memory, viewer, paused, keepalive],
            azure_cli,
            azure_view,
            crash_dumps,
            browse: false,
        };
        for i in 0..s.places.len() {
            s.say_hint(i);
        }
        for p in problems {
            let Subject::Settings(section) = &p.subject else { continue };
            let Some(place) = s.places.iter().find(|a| a.section == section && Some(a.key) == p.field()) else { continue };
            s.dialog.form.set_message(place.field, Some(&format!("settings.toml: {}", p.message)), true);
        }
        s
    }

    /// Puts a setting's own note back under its field, or nothing.
    fn say_hint(&mut self, place: usize) {
        let p = &self.places[place];
        self.dialog.form.set_message(p.field, Some(p.hint).filter(|h| !h.is_empty()), false);
    }

    /// Input; what the window does about it.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<SettingsButton> {
        if self.browse && is_browse_key(input) {
            return ModalReply::Act(SettingsButton::Browse);
        }
        if complete_typed(&mut self.dialog.form, Some(self.azure_cli), input) {
            return ModalReply::Redraw(true);
        }
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Pressed(SettingsButton::Defaults)) => {
                self.fill(&Settings::default());
                ModalReply::Redraw(true)
            }
            Reply::Action(FormAction::Changed(i)) => {
                // What was wrong with it is being mended.
                if let Some(p) = self.places.iter().position(|p| p.field == i) {
                    self.say_hint(p);
                }
                ModalReply::Redraw(true)
            }
            r => ModalReply::of_form(r, SettingsButton::Cancel),
        }
    }

    /// Puts `s` into the fields.
    fn fill(&mut self, s: &Settings) {
        let f = &mut self.dialog.form;
        for (i, v) in [(self.ui_font, &s.ui_font), (self.mono_font, &s.mono_font), (self.azure_cli, &s.azure_cli)] {
            f.set_value(i, v.as_deref().unwrap_or(""));
        }
        for (i, n) in self.numbers.into_iter().zip(Num::ALL) {
            f.set_value(i, &n.of(s).to_string());
        }
        f.set_checked(self.azure_view, s.azure_view);
        f.set_checked(self.crash_dumps, s.crash_dumps);
        for p in 0..self.places.len() {
            self.say_hint(p);
        }
        self.dialog.message.clear();
    }

    /// The settings the form opened with, and those it says now; `None` when a field will not
    /// do, which says why.
    pub fn read(&mut self) -> Option<(Settings, Settings)> {
        let f = &mut self.dialog.form;
        let text = |v: String| Some(v.trim().to_string()).filter(|v| !v.is_empty());
        let mut new = Settings {
            ui_font: text(f.value(self.ui_font)),
            mono_font: text(f.value(self.mono_font)),
            azure_cli: text(f.value(self.azure_cli)),
            azure_view: f.checked(self.azure_view),
            crash_dumps: f.checked(self.crash_dumps),
            ..self.was.clone()
        };
        let mut good = true;
        for (i, n) in self.numbers.into_iter().zip(Num::ALL) {
            match n.read(&f.value(i)) {
                Ok(v) => n.put(&mut new, v),
                Err(why) => {
                    f.set_message(i, Some(&why), true);
                    good = false;
                }
            }
        }
        good.then(|| (self.was.clone(), new))
    }

    /// What was wrong in the file as the form opened, which it said under the fields.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Gives the keyboard to the first field that will not do.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// Why the file was not written, said under the title.
    pub fn say_not_saved(&mut self, why: String) {
        self.dialog.message = why;
    }

    /// Puts Browse… beside the Azure CLI: this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.dialog.form.add_side_button(self.azure_cli, BROWSE, SettingsButton::Browse);
    }

    /// The system's dialog for the Azure CLI, starting in `folder` when the field names none.
    pub fn cli_request(&self, folder: &Path) -> Request {
        let (folder, name) = starts_at_saved(&self.dialog.form.value(self.azure_cli), folder);
        Request { purpose: Purpose::Open, title: "Choose the Azure CLI".into(), folder: Some(folder), name, types: Vec::new(), owner: None }
    }

    /// Puts the program chosen into its field, as if `path` were typed.
    pub fn choose_cli(&mut self, host: &mut dyn Host, path: &str) {
        self.dialog.form.focus_field(host, self.azure_cli);
        type_into(&mut self.dialog.form, self.azure_cli, path);
        self.dialog.form.set_message(self.azure_cli, None, false);
    }

    /// Says `text` under the Azure CLI, an error or not; `None` takes it away.
    pub fn say_at_cli(&mut self, text: Option<&str>, error: bool) {
        self.dialog.form.set_message(self.azure_cli, text, error);
    }

    /// The panel the form is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<SettingsButton> {
        &self.dialog
    }

    /// What the field labelled `label` holds, and what stands under it, for tests.
    pub fn told(&self, label: &str) -> Option<(String, Option<&str>)> {
        let i = self.dialog.form.find(label)?;
        Some((self.dialog.form.value(i), self.dialog.form.message(i)))
    }

    /// Types `text` into the field labelled `label`, or ticks a checkbox with "on" (a test's
    /// typing).
    pub fn set(&mut self, label: &str, text: &str) {
        let Some(i) = self.dialog.form.find(label) else { return };
        if [self.azure_view, self.crash_dumps].contains(&i) {
            self.dialog.form.set_checked(i, text == "on");
        } else {
            self.dialog.form.set_value(i, text);
        }
    }
}

form_overlay!(SettingsForm);

#[cfg(test)]
mod tests {
    use super::*;

    /// A number is read as the file's reader would take it; none is the default.
    #[test]
    fn numbers_read_as_the_file_takes_them() {
        assert_eq!(Num::UiSize.read("9,5"), Ok(9.5));
        assert_eq!(Num::UiSize.read(" 9.75 "), Ok(9.75));
        assert_eq!(Num::RowPage.read(""), Ok(1000.0));
        assert_eq!(Num::PausedTimeout.read("0"), Ok(0.0));
        assert_eq!(Num::RowPage.read("5").unwrap_err(), "must be a whole number between 10 and 1000000");
        assert_eq!(Num::UiSize.read("100").unwrap_err(), "must be between 6 and 72");
        for no in ["2.5", "1e", "ten", "-20", "NaN", "inf"] {
            assert!(Num::RowPage.read(no).is_err(), "{no}");
        }
        assert!(Num::CellViewer.read("1,000").is_err(), "not 1 MB");
    }

    /// What the form shows for each number reads back as that number.
    #[test]
    fn a_form_left_alone_changes_nothing() {
        let was = Settings { ui_size: 10.1, grid_size: 11.3, row_page: 123, mono_font: Some("Iosevka".into()), azure_view: false, ..Settings::default() };
        let mut f = SettingsForm::new(Path::new("/x/settings.toml"), was.clone(), &[]);
        assert_eq!(f.read(), Some((was.clone(), was)));
    }
}
