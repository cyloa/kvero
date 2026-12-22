//! The script form (PLAN-CONNECT-SCRIPT section 2): a program Kvero runs on this computer before
//! connecting, by its name, its command line, how long it may take and when it runs. It is
//! opened from the connection and SSH profile forms, beside their "Before connecting" choice,
//! and saves into `connections.toml` at once, as the SSH profile form does.

use kvero_core::config::{DEFAULT_SCRIPT_TIMEOUT, MAX_SCRIPT_TIMEOUT, Problem, Script, ScriptField, ScriptWhen, parse_command_line};
use kvero_platform::picker::{Purpose, Request};
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::form::{Choice, Form};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Ui};

use super::show_problems;
use crate::browse::{BROWSE, is_browse_key, starts_at_saved, type_into};
use crate::panel::{ModalReply, form_overlay};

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
    /// The system's file dialog, for the program.
    Browse,
}

pub struct ScriptForm {
    dialog: FormDialog<ScriptButton>,
    /// The name of the script being edited, `None` for a new one.
    pub editing: Option<String>,
    name: usize,
    command: usize,
    timeout: usize,
    when: Choice<ScriptWhen>,
    /// The command has Browse… beside it.
    browse: bool,
}

/// Where the first argument of the command line `line` ends: the program, as
/// [`parse_command_line`] reads it. All of a line whose first quote is not closed is the program.
fn program_end(line: &str) -> usize {
    let start = line.len() - line.trim_start().len();
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in line[start..].char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => return start + i,
            _ => {}
        }
    }
    line.len()
}

/// The program of the command line `line`, without what follows it.
fn program(line: &str) -> String {
    parse_command_line(&line[..program_end(line)]).ok().and_then(|a| a.into_iter().next()).unwrap_or_default()
}

/// The command line `line` with `program` in place of the one it runs, quoted as
/// [`parse_command_line`] reads it back; the arguments stay as they are typed.
fn with_program(line: &str, program: &str) -> String {
    let quoted = Script { run: vec![program.to_string()], ..Script::default() }.command_line();
    match line[program_end(line)..].trim_start() {
        "" => quoted,
        rest => format!("{quoted} {rest}"),
    }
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
        ScriptForm { dialog, editing, name, command, timeout, when, browse: false }
    }

    /// Puts Browse… beside the command: this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.dialog.form.add_side_button(self.command, BROWSE, ScriptButton::Browse);
    }

    /// The system's dialog for the program, starting in `folder` when the command names none, or
    /// one of the search path. Every file is offered: a script can have any extension, or none.
    pub fn program_request(&self, folder: &std::path::Path) -> Request {
        let named = program(&self.dialog.form.value(self.command));
        let named = if named.contains(std::path::is_separator) { named } else { String::new() };
        let (folder, name) = starts_at_saved(&named, folder);
        Request { purpose: Purpose::Open, title: "Choose a program".into(), folder: Some(folder), name, types: Vec::new(), owner: None }
    }

    /// Puts the program chosen at the front of the command line, in place of the one there; the
    /// arguments stay.
    pub fn choose_program(&mut self, host: &mut dyn Host, path: &str) {
        let line = with_program(&self.dialog.form.value(self.command), path);
        self.dialog.form.focus_field(host, self.command);
        type_into(&mut self.dialog.form, self.command, &line);
        self.dialog.form.set_message(self.command, None, false);
    }

    /// Says `text` under the command, an error or not; `None` takes it away.
    pub fn say_at_program(&mut self, text: Option<&str>, error: bool) {
        self.dialog.form.set_message(self.command, text, error);
    }

    /// The label of the button with the keyboard, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.form.focused_button()
    }

    /// The panel the form is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<ScriptButton> {
        &self.dialog
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<ScriptButton> {
        if self.browse && is_browse_key(input) && !self.dialog.form.choice_open() {
            return ModalReply::Act(ScriptButton::Browse);
        }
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

    /// Another program takes the first one's place in the command line and reads back as it is,
    /// whatever its name has in it; the arguments stay as they were typed, also in a line that
    /// cannot be read yet.
    #[test]
    fn a_program_chosen_keeps_the_arguments() {
        let odd = r#"/opt/my "tools"/allow\me"#;
        for (line, first, rest) in [
            ("", "", ""),
            ("~/bin/allow-me", "~/bin/allow-me", ""),
            ("  ~/bin/allow-me   --rule  \"my rule\"", "~/bin/allow-me", "--rule  \"my rule\""),
            (r#""/opt/my tools/x" -v"#, "/opt/my tools/x", "-v"),
            (r"/opt/my\ tools/x -v", "/opt/my tools/x", "-v"),
            ("run \"open", "run", "\"open"),
        ] {
            assert_eq!(program(line), first, "{line}");
            let new = with_program(line, "/bin/new");
            assert_eq!(new, format!("/bin/new {rest}").trim_end(), "{line}");
            let new = with_program(line, odd);
            assert_eq!(program(&new), odd, "{new}");
            assert!(new.ends_with(rest));
        }
        assert_eq!(parse_command_line(&with_program("x --rule \"my rule\"", odd)).unwrap(), [odd, "--rule", "my rule"]);
        assert_eq!(with_program("\"open all of it", "/bin/new"), "/bin/new", "all of it was the program");
    }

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
