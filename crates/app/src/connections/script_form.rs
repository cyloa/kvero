//! The script form (PLAN-CONNECT-SCRIPT section 2): a program Kvero runs on this computer before
//! connecting, by its name, its command line, how long it may take and when it runs. It is
//! opened from the connection and SSH profile forms, beside their "Before connecting" choice,
//! and saves into `connections.toml` at once, as the SSH profile form does.

use kvero_core::config::{DEFAULT_SCRIPT_TIMEOUT, MAX_SCRIPT_TIMEOUT, Problem, Script, ScriptField, ScriptWhen, parse_command_line};
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::form::{Choice, Form};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Ui};

use super::show_problems;
use crate::prompts::{ModalReply, form_overlay};

/// What the form says when nothing is wrong.
const INTRO: &str = "A program Kvero runs on this computer before connecting, for instance to put this \
    computer's address on a firewall's allow list. It runs without a shell; KVERO_HOST, KVERO_PORT and \
    the other KVERO_ variables tell it what it runs for. Kvero asks before it runs for the first time.";

/// When a script runs, as the form offers it.
const WHEN: [(ScriptWhen, &str); 2] =
    [(ScriptWhen::First, "Before the first connect, and again when the server refuses this computer"), (ScriptWhen::Always, "Before every new connection")];

/// What a button of the script form asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptButton {
    Cancel,
    Save,
}

pub struct ScriptForm {
    dialog: FormDialog<ScriptButton>,
    /// The name of the script being edited, `None` for a new one.
    pub editing: Option<String>,
    name: usize,
    command: usize,
    timeout: usize,
    when: Choice<ScriptWhen>,
}

impl ScriptForm {
    pub fn new(s: Script, editing: Option<String>) -> ScriptForm {
        let mut f = Form::new();
        let name = f.add_text("Name", &s.name);
        f.set_placeholder(name, "acme-firewall");
        let command = f.add_text("Command", &s.command_line());
        f.set_placeholder(command, "~/bin/allow-me --rule kvero");
        let timeout = f.add_number("Time limit in seconds", s.timeout.map(i64::from));
        f.set_placeholder(timeout, &format!("{DEFAULT_SCRIPT_TIMEOUT}; at most {MAX_SCRIPT_TIMEOUT}"));
        let when = f.add_enum("Runs", &WHEN, &s.when);
        f.add_button("Cancel", ButtonKind::Normal, ScriptButton::Cancel);
        f.add_button("Save", ButtonKind::Primary, ScriptButton::Save);
        let title = if editing.is_some() { "Edit script" } else { "New script" };
        let mut dialog = FormDialog::new(title, INTRO, f);
        dialog.width = PANEL_WIDE;
        ScriptForm { dialog, editing, name, command, timeout, when }
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<ScriptButton> {
        ModalReply::of_form(self.dialog.handle(ui, host, input), ScriptButton::Cancel)
    }

    /// Why the script was not saved, said under the title.
    pub fn set_message(&mut self, message: String) {
        self.dialog.message = message;
    }

    /// Types `text` into the field labelled `label` (a test's typing).
    pub fn set(&mut self, label: &str, text: &str) {
        if let Some(i) = [self.name, self.command, self.timeout].into_iter().find(|&i| self.dialog.form.label(i) == label) {
            self.dialog.form.set_value(i, text);
        }
    }

    /// The label of the field with the keyboard, if a field has it.
    pub fn focused_field(&self) -> Option<&str> {
        self.dialog.form.focused_field().map(|i| self.dialog.form.label(i))
    }

    /// The message under the field labelled `label`.
    pub fn message_at(&self, label: &str) -> Option<&str> {
        [self.name, self.command, self.timeout].into_iter().find(|&i| self.dialog.form.label(i) == label).and_then(|i| self.dialog.form.message(i))
    }

    /// The script as the form has it. A command line that cannot be read gives no arguments,
    /// which the file's check refuses; [`ScriptForm::show_problems`] says why at the field.
    pub fn read(&self) -> Script {
        let f = &self.dialog.form;
        Script {
            name: f.value(self.name).trim().to_string(),
            run: parse_command_line(&f.value(self.command)).unwrap_or_default(),
            timeout: f.number(self.timeout).and_then(|n| u16::try_from(n).ok()),
            when: f.get(&self.when),
        }
    }

    /// Gives the keyboard to the first field a save was refused for.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// Shows the problems at their fields, and a command line or time limit that cannot be read;
    /// whether any stops saving.
    pub fn show_problems(&mut self, problems: &[Problem]) -> bool {
        let at = |p: &Problem| match p.script_field() {
            Some(ScriptField::Name) => Some(self.name),
            Some(ScriptField::Run) => Some(self.command),
            Some(ScriptField::Timeout) => Some(self.timeout),
            _ => None,
        };
        let mut blocking = show_problems(&mut self.dialog, INTRO, &[self.name, self.command, self.timeout], None, problems, at);
        let form = &mut self.dialog.form;
        if let Err(why) = parse_command_line(&form.value(self.command)) {
            form.set_message(self.command, Some(&why), true);
            blocking = true;
        }
        let typed = form.value(self.timeout).trim().to_string();
        if !typed.is_empty() && form.number(self.timeout).and_then(|n| u16::try_from(n).ok()).is_none_or(|t| !(1..=MAX_SCRIPT_TIMEOUT).contains(&t)) {
            form.set_message(self.timeout, Some(&format!("a number of seconds from 1 to {MAX_SCRIPT_TIMEOUT}")), true);
            blocking = true;
        }
        blocking
    }
}

form_overlay!(ScriptForm);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::file;

    /// The form shows a script's command line and reads back its arguments; a line that cannot
    /// be read and a time limit out of range stop saving at their fields.
    #[test]
    fn a_script_reads_back_and_is_checked_at_its_fields() {
        let f = file();
        let s =
            Script { name: "fw".into(), run: vec!["~/bin/allow-me".into(), "--rule".into(), "my rule".into()], timeout: Some(60), when: ScriptWhen::Always };
        let mut form = ScriptForm::new(s.clone(), None);
        assert_eq!(form.dialog.form.value(form.command), "~/bin/allow-me --rule \"my rule\"");
        assert_eq!(form.read(), s);
        assert!(!form.show_problems(&f.validate_script(&form.read(), None)));

        form.set("Command", "~/bin/allow-me \"open");
        assert!(form.show_problems(&f.validate_script(&form.read(), None)));
        assert_eq!(form.message_at("Command"), Some("a quote is not closed"));
        form.set("Command", "");
        assert!(form.show_problems(&f.validate_script(&form.read(), None)));
        assert!(form.message_at("Command").is_some_and(|m| m.starts_with("missing")), "{:?}", form.message_at("Command"));

        form.set("Command", "x");
        for bad in ["0", "601", "ten"] {
            form.set("Time limit in seconds", bad);
            assert!(form.show_problems(&f.validate_script(&form.read(), None)), "{bad}");
            assert_eq!(form.message_at("Time limit in seconds"), Some("a number of seconds from 1 to 600"), "{bad}");
        }
        form.set("Time limit in seconds", "");
        assert!(!form.show_problems(&f.validate_script(&form.read(), None)));
        assert_eq!(form.read().timeout, None);
    }
}
