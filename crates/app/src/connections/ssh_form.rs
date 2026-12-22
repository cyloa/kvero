//! The SSH profile form: host, user and port (an alias of `~/.ssh/config` says what it fills
//! in), the authentication, a jump host, the SSH client to connect with and the script before
//! connecting.

use kvero_core::config::{ConnectionsFile, Problem, SshAuth, SshField, SshProfile, SshVia};
use kvero_platform::picker::{Purpose, Request};
use kvero_ssh::SshConfig;
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::form::{Choice, Form, FormAction};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use super::conn_form::{add_script_choice, script_names};
use super::show_problems;
use crate::browse::{BROWSE, complete_typed, is_browse_key, starts_at_saved, type_into};
use crate::panel::{ModalReply, form_overlay};

/// What a button of the SSH profile form asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshButton {
    /// The script form, for the script chosen before connecting or a new one.
    Script,
    /// The system's file dialog, for the key file.
    Browse,
    Cancel,
    Save,
}

pub struct SshForm {
    dialog: FormDialog<SshButton>,
    /// The name of the profile being edited, `None` for a new one.
    pub editing: Option<String>,
    /// What the form says when nothing is wrong: the aliases `~/.ssh/config` offers.
    intro: String,
    config: SshConfig,
    name: usize,
    host: usize,
    user: usize,
    port: usize,
    auth: Choice<SshAuth>,
    key: usize,
    jump: Choice<Option<String>>,
    via: Choice<SshVia>,
    /// The script before connecting.
    before: Choice<Option<String>>,
    /// The key file has Browse… beside it.
    browse: bool,
}

impl SshForm {
    pub fn new(p: SshProfile, editing: Option<String>, file: &ConnectionsFile, aliases: &[String], config: SshConfig) -> SshForm {
        // Two columns, as the connection form: the host and its port share a cell.
        let mut f = Form::new();
        f.set_columns(2);
        let name = f.add_text("Name", &p.name);
        f.set_placeholder(name, "acme-jump");
        let host = f.add_text("Host and port", &p.host);
        f.set_placeholder(host, "jump.example.com or a ~/.ssh/config alias");
        let port = f.add_number("Port", p.port.map(i64::from));
        f.set_placeholder(port, "22");
        f.beside(port, 72.0);
        let user = f.add_text("User", p.user.as_deref().unwrap_or(""));
        f.set_placeholder(user, "from ~/.ssh/config, else your login");
        let auth = f.add_enum("Authentication", &SshAuth::ALL.into_iter().zip(["SSH agent", "Key file", "Password"]).collect::<Vec<_>>(), &p.auth);
        let key = f.add_text("Key file", p.key.as_deref().unwrap_or(""));
        f.set_placeholder(key, "~/.ssh/id_ed25519");
        let mut jumps: Vec<Option<String>> = vec![None];
        jumps.extend(file.ssh_profiles().iter().filter(|o| Some(o.name.as_str()) != editing.as_deref()).map(|o| Some(o.name.clone())));
        let labels: Vec<String> = jumps.iter().map(|j| j.clone().unwrap_or_else(|| "None".to_string())).collect();
        let options: Vec<(Option<String>, &str)> = jumps.into_iter().zip(labels.iter().map(String::as_str)).collect();
        let jump = f.add_enum("Jump host", &options, &p.jump);
        let via = f.add_enum("Connect with", &SshVia::ALL.into_iter().zip(["Built-in SSH", "System ssh (ssh -W)"]).collect::<Vec<_>>(), &p.via);
        let before = add_script_choice(&mut f, &script_names(file, p.before.as_deref()), &p.before);
        f.add_side_button(before.field(), "Script…", SshButton::Script);
        f.add_button("Cancel", ButtonKind::Normal, SshButton::Cancel);
        f.add_button("Save", ButtonKind::Primary, SshButton::Save);
        let title = if editing.is_some() { "Edit SSH profile" } else { "New SSH profile" };
        let intro = if aliases.is_empty() {
            String::new()
        } else {
            let shown: Vec<&str> = aliases.iter().take(8).map(String::as_str).collect();
            format!("Aliases in ~/.ssh/config: {}{}", shown.join(", "), if aliases.len() > 8 { ", …" } else { "" })
        };
        let mut dialog = FormDialog::new(title, &intro, f);
        dialog.width = PANEL_WIDE;
        let mut s = SshForm { dialog, editing, intro, config, name, host, user, port, auth, key, jump, via, before, browse: false };
        s.host_changed();
        s
    }

    /// Input; what the window does about it. A changed host says what `~/.ssh/config` fills in.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<SshButton> {
        if self.browse && is_browse_key(input) && !self.dialog.form.choice_open() {
            return ModalReply::Act(SshButton::Browse);
        }
        if complete_typed(&mut self.dialog.form, Some(self.key), input) {
            return ModalReply::Redraw(true);
        }
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Changed(i)) => {
                // The user takes part in what ssh_config says (`Match user`); a change of it
                // leaves an error under the host as it is, which only the host's own change ends.
                if i == self.host || (i == self.user && !self.dialog.form.has_error(self.host)) {
                    self.host_changed();
                }
                ModalReply::Redraw(true)
            }
            r => ModalReply::of_form(r, SshButton::Cancel),
        }
    }

    /// Puts Browse… beside the key file: this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.dialog.form.add_side_button(self.key, BROWSE, SshButton::Browse);
        // A path and the button share the row.
        self.dialog.form.wide(self.key);
    }

    /// The system's dialog for the key file, starting in `folder` when the field is empty. Keys
    /// have no extension of their own, so every file is offered.
    pub fn key_request(&self, folder: &std::path::Path) -> Request {
        let (folder, name) = starts_at_saved(&self.dialog.form.value(self.key), folder);
        Request { purpose: Purpose::Open, title: "Choose a private key".into(), folder: Some(folder), name, types: Vec::new(), owner: None }
    }

    /// Puts the key file chosen into its field, as if `path` were typed.
    pub fn choose_key(&mut self, host: &mut dyn Host, path: &str) {
        self.dialog.form.focus_field(host, self.key);
        type_into(&mut self.dialog.form, self.key, path);
        self.dialog.form.set_message(self.key, None, false);
    }

    /// Says `text` under the key file, an error or not; `None` takes it away.
    pub fn say_at_key(&mut self, text: Option<&str>, error: bool) {
        self.dialog.form.set_message(self.key, text, error);
    }

    /// The panel the form is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<SshButton> {
        &self.dialog
    }

    /// The host or user field changed: an alias from `~/.ssh/config` says what it fills in for
    /// the profile's user, as connecting reads it.
    fn host_changed(&mut self) {
        let host = self.dialog.form.value(self.host).trim().to_string();
        let user = self.dialog.form.value(self.user).trim().to_string();
        let r = self.config.resolve_for(&host, Some(user.as_str()).filter(|u| !u.is_empty()));
        let mut said = Vec::new();
        if let Some(h) = &r.host_name {
            said.push(format!("host {h}"));
        }
        // A user the profile names is the one that logs in, whatever ssh_config says.
        if let Some(u) = r.user.as_ref().filter(|_| user.is_empty()) {
            said.push(format!("user {u}"));
        }
        if let Some(p) = r.port {
            said.push(format!("port {p}"));
        }
        if let Some(j) = &r.proxy_jump {
            said.push(format!("jump {j}"));
        }
        let note = (!host.is_empty() && !said.is_empty()).then(|| format!("~/.ssh/config: {}", said.join(", ")));
        self.dialog.form.set_message(self.host, note.as_deref(), false);
    }

    /// Why the profile was not saved, said under the title.
    pub fn set_message(&mut self, message: String) {
        self.dialog.message = message;
    }

    /// Types `name` into the name field.
    pub fn set_name(&mut self, name: &str) {
        self.dialog.form.set_value(self.name, name);
    }

    /// Types `host` into the host field.
    pub fn set_host(&mut self, host: &str) {
        self.dialog.form.set_value(self.host, host);
        self.host_changed();
    }

    /// The label of the field with the keyboard, if a field has it.
    pub fn focused_field(&self) -> Option<&str> {
        self.dialog.form.focused_field().map(|i| self.dialog.form.label(i))
    }

    /// The label of the button with the keyboard, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.form.focused_button()
    }

    pub fn read(&self) -> SshProfile {
        let f = &self.dialog.form;
        let text = |i: usize| Some(f.value(i).trim().to_string()).filter(|s| !s.is_empty());
        SshProfile {
            name: f.value(self.name).trim().to_string(),
            host: f.value(self.host).trim().to_string(),
            user: text(self.user),
            port: f.number(self.port).and_then(|n| u16::try_from(n).ok()).filter(|&p| p > 0),
            auth: f.get(&self.auth),
            key: text(self.key),
            jump: f.get(&self.jump),
            via: f.get(&self.via),
            before: f.get(&self.before),
        }
    }

    /// The script chosen before connecting, if any.
    pub fn script_choice(&self) -> Option<String> {
        self.dialog.form.get(&self.before)
    }

    /// The scripts of `file` to choose from, `select` chosen (the one the script form saved).
    /// The form is laid out again with what was typed into it; it is told again that it has the
    /// keyboard.
    pub fn set_scripts(&mut self, file: &ConnectionsFile, select: Option<String>) {
        let mut p = self.read();
        if select.is_some() {
            p.before = select;
        }
        let mut s = SshForm::new(p, self.editing.take(), file, &[], self.config.clone());
        s.intro.clone_from(&self.intro);
        s.dialog.message.clone_from(&self.intro);
        if self.browse {
            s.offer_browse();
        }
        *self = s;
    }

    /// Gives the keyboard to the first field a save was refused for: in a form scrolled away
    /// from it, it comes into view.
    pub fn focus_problem(&mut self, host: &mut dyn Host) {
        self.dialog.focus_first_error(host);
    }

    /// Shows the problems at their fields, and a port that is no port; whether any stops
    /// saving.
    pub fn show_problems(&mut self, problems: &[Problem]) -> bool {
        self.host_changed();
        let jump = self.jump.field();
        let at = |p: &Problem| match p.ssh_field() {
            Some(SshField::Name) => Some(self.name),
            Some(SshField::Host) => Some(self.host),
            Some(SshField::User) => Some(self.user),
            Some(SshField::Port) => Some(self.port),
            Some(SshField::Key) => Some(self.key),
            Some(SshField::Jump) => Some(jump),
            _ => None,
        };
        let cleared = [self.name, self.user, self.port, self.key, jump];
        show_problems(&mut self.dialog, &self.intro, &cleared, Some(self.port), problems, at)
    }
}

form_overlay!(SshForm);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::tests::file;

    /// What `~/.ssh/config` fills in is said for the profile's user, as connecting reads it: a
    /// `Match user` block counts for that user only.
    #[test]
    fn the_ssh_config_note_reads_as_the_profiles_user() {
        let cfg = SshConfig::parse("Match user alice\n  Port 2222\nHost bastion\n  HostName bastion.example\n", std::path::Path::new("/"));
        let p = SshProfile { name: "jump".into(), host: "bastion".into(), user: Some("alice".into()), ..SshProfile::default() };
        let mut form = SshForm::new(p, None, &file(), &[], cfg);
        form.host_changed();
        assert_eq!(form.dialog.form.message(form.host), Some("~/.ssh/config: host bastion.example, port 2222"));
        form.dialog.form.set_value(form.user, "bob");
        form.host_changed();
        assert_eq!(form.dialog.form.message(form.host), Some("~/.ssh/config: host bastion.example"));
    }

    /// The note names ssh_config's user only while the profile names none, which is when it
    /// logs in; editing the user leaves an error under the host alone.
    #[test]
    fn the_note_names_the_config_user_only_without_ones_own() {
        let cfg = SshConfig::parse("Host bastion\n  User deploy\n", std::path::Path::new("/"));
        let p = SshProfile { name: "jump".into(), host: "bastion".into(), ..SshProfile::default() };
        let mut form = SshForm::new(p, None, &file(), &[], cfg);
        form.host_changed();
        assert_eq!(form.dialog.form.message(form.host), Some("~/.ssh/config: user deploy"));
        form.dialog.form.set_value(form.user, "alice");
        form.host_changed();
        assert_eq!(form.dialog.form.message(form.host), None);

        form.dialog.form.set_value(form.host, "");
        let problems = file().validate_ssh(&form.read(), None);
        assert!(form.show_problems(&problems));
        let missing = form.dialog.form.message(form.host).map(str::to_string);
        assert!(missing.is_some() && form.dialog.form.has_error(form.host));
        let (Some(mut text), theme) = (kvero_ui::text::Text::for_test(14.0), kvero_ui::theme::Theme::default()) else { return };
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: std::time::Instant::now(), glide: false };
        let mut host = kvero_ui::widgets::MemoryHost::default();
        form.dialog.form.focus_field(&mut host, form.user);
        form.handle(&mut ui, &mut host, &Input::typed("x"));
        assert_eq!(form.dialog.form.value(form.user), "alicex", "typed into the user");
        assert_eq!(form.dialog.form.message(form.host), missing.as_deref(), "an edit of the user leaves the host's error");
    }

    /// B60: a port out of range in the SSH profile form stops saving at the field, instead of
    /// being left out (the profile would connect to 22). An empty port is the default.
    #[test]
    fn an_ssh_port_out_of_range_is_refused() {
        let f = file();
        let p = SshProfile { name: "jump".into(), host: "jump.example".into(), ..SshProfile::default() };
        let mut form = SshForm::new(p, None, &f, &[], SshConfig::default());
        for bad in ["70000", "0", "22x"] {
            form.dialog.form.set_value(form.port, bad);
            let problems = f.validate_ssh(&form.read(), None);
            assert!(form.show_problems(&problems), "{bad} is refused");
            assert_eq!(form.dialog.form.message(form.port), Some("a port is a number from 1 to 65535"), "{bad}");
        }
        for good in ["", "2222"] {
            form.dialog.form.set_value(form.port, good);
            let problems = f.validate_ssh(&form.read(), None);
            assert!(!form.show_problems(&problems), "{good:?} is a port");
            assert_eq!(form.dialog.form.message(form.port), None);
        }
    }
}
