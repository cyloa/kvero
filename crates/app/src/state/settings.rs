//! The settings while the window is open (Ctrl+,, and the gear in the activity bar): the form
//! over `settings.toml` ([`SettingsForm`]), and what saving it changes at once. Two settings are
//! only looked at as Kvero starts: how often SSH connections are kept alive, and whether the
//! process may dump core.

use std::time::Instant;

use kvero_core::config::Settings;
use kvero_ui::text::Face;
use kvero_ui::widgets::Host;

use crate::problems::FileProblems;
use crate::settings_form::{SettingsButton, SettingsForm};
use crate::sidebar::View;

use super::{AppState, Modal};

const FILE: &str = "settings.toml";

impl AppState {
    /// Ctrl+,: the settings as the file has them now, which may be edited by hand at any time.
    /// One that cannot be read is not written over, so there is no form: what is wrong is said.
    pub(super) fn open_settings(&mut self, host: &mut dyn Host, now: Instant) {
        match Settings::load(&self.settings_file) {
            Ok((settings, problems)) => {
                let form = SettingsForm::new(&self.settings_file, settings, &problems);
                self.push_modal(host, Modal::Settings(Box::new(form)));
            }
            Err(e) => {
                let fix = "fix it there, then open the settings again";
                self.tell_problems(vec![FileProblems::unreadable(FILE, e.reason(), Some(fix))], now);
            }
        }
    }

    /// A button of the settings form other than Cancel.
    pub(super) fn settings_button(&mut self, host: &mut dyn Host, b: SettingsButton, now: Instant) {
        match b {
            SettingsButton::Browse => self.browse(),
            SettingsButton::Save => self.save_settings(host, now),
            // The form's own.
            SettingsButton::Defaults | SettingsButton::Cancel => {}
        }
    }

    /// Writes what the form changed and goes by the file as it is then: also what was changed
    /// in it by hand since it was last read. A form that will not do stays open and says why.
    fn save_settings(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(Modal::Settings(f)) = self.modals.last_mut() else { return };
        let Some((was, new)) = f.read() else { return f.focus_problem(host) };
        match Settings::change(&self.settings_file, &was, &new, f.problems()) {
            Ok((settings, problems)) => {
                self.pop_modal(host);
                let mut said = self.apply_settings(host, settings);
                // What saving came to is the notice; what is wrong in the file is in Messages.
                if self.tell_problems(vec![FileProblems::found(FILE, problems)], now) {
                    said.push_str(&format!(". {FILE} has problems, see Messages"));
                }
                self.note(said, false, now);
            }
            Err(e) => f.say_not_saved(format!("{FILE} was not saved: {}", e.reason())),
        }
    }

    /// Goes by `new` from now on; what to say about it.
    fn apply_settings(&mut self, host: &mut dyn Host, new: Settings) -> String {
        let old = std::mem::replace(&mut self.settings, new);
        let new = &self.settings;
        let mut said = vec!["Settings saved".to_string()];
        // A size asked for shows as it was asked for, whatever the font keys did before.
        if (old.ui_size, old.editor_size, old.grid_size) != (new.ui_size, new.editor_size, new.grid_size) {
            self.font_step = 0.0;
        }
        let (ui, mono) = (old.ui_font != new.ui_font, old.mono_font != new.mono_font);
        if ui || mono {
            let fonts = kvero_platform::fonts::ui_fonts_named(new.ui_font.as_deref(), new.mono_font.as_deref());
            if self.text.set_fonts(&fonts) {
                // The system gives its nearest font for a name it does not know: say so then.
                for (changed, asked, face) in [(ui, &new.ui_font, Face::Sans), (mono, &new.mono_font, Face::Mono)] {
                    let used = self.text.family(face);
                    if let Some(asked) = asked.as_deref().filter(|a| changed && !a.eq_ignore_ascii_case(used)) {
                        said.push(format!("Using {used} for \"{asked}\""));
                    }
                }
            } else {
                said.push("Fonts not changed: no font file could be read".into());
            }
        }
        // Set back to what Kvero runs with, nothing waits for a restart.
        let (keepalive, dumps) = self.started_with;
        let later = [
            (old.keepalive_secs != new.keepalive_secs && new.keepalive_secs != keepalive, "SSH keepalive"),
            (old.crash_dumps != new.crash_dumps && new.crash_dumps != dumps, "crash dump"),
        ];
        let later: Vec<&str> = later.into_iter().filter(|(changed, _)| *changed).map(|(_, what)| what).collect();
        if !later.is_empty() {
            said.push(format!("Restart Kvero to apply the {} setting{}", later.join(" and "), if later.len() == 1 { "" } else { "s" }));
        }
        // A value cut at the size before shows as the new one has it: the viewer asks for it again.
        if old.cell_viewer_mb != new.cell_viewer_mb && self.viewer.cell_key().is_some() {
            self.viewer.show(None, None);
        }
        self.apply_font();
        self.panes.bar = self.views().len() > 1;
        // The view that shows was switched off: the connections take its place, folded away or not.
        if !self.views().contains(&self.sidebar.view()) {
            let folded = self.panes.side_folded;
            self.show_view(host, View::Connections, false);
            self.panes.side_folded = folded;
        }
        self.send_config();
        said.join(". ")
    }
}
