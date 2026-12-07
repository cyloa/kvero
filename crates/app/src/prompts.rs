//! Modal panels: what an input to one comes to ([`ModalReply`]), the first rows of a safety
//! question (where it runs: [`env_strip`]; what the SQL does: [`verdict`]), and the engine's
//! questions (PLAN section 7: unknown host keys, passwords, passphrases, keyboard-interactive;
//! section 6: a SQL Server that knows only outdated TLS), drawn as the connection, SSH and pin
//! forms are, in a [`FormDialog`].
//!
//! The engine's questions arrive as [`Event::Prompt`](kvero_engine::Event::Prompt) and are
//! answered with [`Command::Answer`](kvero_engine::Command::Answer). Each shows the host that
//! asks after this machine; an unknown host key shows its fingerprint in groups of four; a
//! password or passphrase can be remembered in the keyring.
//!
//! A host key that changed or was revoked is not a question: the connection failed for good,
//! and [`host_key_failure`] says so in a danger dialog with only Close. Fingerprints and
//! commands sit on lines of their own in the monospace face, with a Copy button each.

use kvero_core::config::{Connection, Env};
use kvero_core::driver::{DbError, Engine, HostKeyFailure, Language, Stage};
use kvero_core::query::Outline;
use kvero_core::secrets::{KeyringStatus, Secret};
use kvero_engine::{Answer, HopChain, HostKeyDecision, LoginTarget, PromptKind};
use kvero_ssh::HostKeyError;
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::theme::{EnvColors, Theme};
use kvero_ui::widgets::card::{EnvStrip, Verdict};
use kvero_ui::widgets::dialog::{Block, Body, Hop, HopState};
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::colors::look_as;
use crate::fmt::host_port;

/// What came of an input to a modal panel, for the window to act on. A form reacts to its own
/// fields itself (a field that fills in another, a note that follows a choice); what it hands
/// on is what needs the window: its answer.
#[derive(Debug)]
pub enum ModalReply<A> {
    /// Taken; whether to draw again.
    Redraw(bool),
    /// Done without an answer (Esc, Cancel): the panel goes.
    Close,
    /// The panel's answer.
    Act(A),
}

impl<A> ModalReply<A> {
    /// The same reply with the answer made into another.
    pub fn map<B>(self, f: impl FnOnce(A) -> B) -> ModalReply<B> {
        match self {
            ModalReply::Redraw(r) => ModalReply::Redraw(r),
            ModalReply::Close => ModalReply::Close,
            ModalReply::Act(a) => ModalReply::Act(f(a)),
        }
    }

    /// A widget's reply that was not an answer.
    pub fn shown<X>(r: &Reply<X>) -> ModalReply<A> {
        ModalReply::Redraw(r.redraw())
    }
}

impl<A: PartialEq> ModalReply<A> {
    /// A form's reply as its panel's, for a form whose buttons are its answers: Esc and the
    /// `cancel` button close the panel, another button is the answer, and the rest (a field
    /// that changed, which the form took care of) only wants drawing.
    pub fn of_form(r: Reply<FormAction<A>>, cancel: A) -> ModalReply<A> {
        match r {
            Reply::Action(FormAction::Pressed(b)) if b != cancel => ModalReply::Act(b),
            Reply::Action(FormAction::Pressed(_) | FormAction::Cancel) => ModalReply::Close,
            r => ModalReply::shown(&r),
        }
    }
}

/// Makes a form that shows itself in its `dialog` field, a [`FormDialog`], an
/// [`Overlay`](kvero_ui::widgets::Overlay): the window focuses and draws it as it does the dialog.
macro_rules! form_overlay {
    ($form:ty) => {
        impl kvero_ui::widgets::Overlay for $form {
            fn set_focused(&mut self, host: &mut dyn kvero_ui::widgets::Host, focused: bool) {
                self.dialog.set_focused(host, focused);
            }

            fn draw(&mut self, c: &mut kvero_ui::canvas::Canvas, ui: &mut kvero_ui::widgets::Ui, window: kvero_ui::canvas::Rect) {
                self.dialog.draw(c, ui, window);
            }
        }
    };
}
pub(crate) use form_overlay;

/// The lines of `sql` a dialog shows of it: the first few, each cut to a length a dialog
/// holds, with `…` for what is left out.
pub fn sql_excerpt(sql: &str) -> String {
    const LINES: usize = 6;
    const CHARS: usize = 110;
    let lines: Vec<&str> = sql.trim().lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let mut out: Vec<String> = lines
        .iter()
        .take(LINES)
        .map(|l| if l.chars().count() > CHARS { format!("{}…", l.chars().take(CHARS).collect::<String>()) } else { l.to_string() })
        .collect();
    if lines.len() > LINES {
        out.push(format!("… and {} more lines", lines.len() - LINES));
    }
    out.join("\n")
}

/// The first row of a safety question (a write on production, an MCP client's request): the
/// environment `env` as a word, the connection's name and its database (a SQLite file by its
/// name). A solid block on production, a tint elsewhere, neutral without an environment.
pub fn env_strip(theme: &Theme, c: &Connection, env: Option<Env>) -> EnvStrip {
    let neutral = EnvColors { env: theme.sel_blur, on: theme.fg, tint: theme.sel_blur, text: theme.fg_muted, inactive: theme.sel_blur };
    let look = look_as(theme, c, env);
    EnvStrip {
        word: look.word.map(str::to_string),
        connection: c.name.clone(),
        database: look.place,
        colors: look.colors.unwrap_or(neutral),
        solid: look.solid,
    }
}

/// What a text does, as a safety question says it before the text: "writes" or "reads", the
/// tables it names, and the verbs and count of the statements that run ("DELETE, 1
/// statement"), as core outlines them ([`outline`](kvero_core::query::outline): in T-SQL, looked
/// through `IF`, `WHILE` and blocks); for KQL, the table each query starts from and the count of
/// queries. `hot` when it writes where that is confirmed (production).
pub fn verdict(engine: Engine, o: &Outline, writes: bool, hot: bool) -> Verdict {
    let (one, many) = match engine.language() {
        Language::Sql => ("statement", "statements"),
        Language::Kql => ("query", "queries"),
    };
    let count = if o.count == 1 { format!("1 {one}") } else { format!("{} {many}", o.count) };
    let detail = if o.verbs.is_empty() { count } else { format!("{}, {count}", o.verbs.join(", ")) };
    Verdict { word: if writes { "writes" } else { "reads" }.into(), tables: o.tables.clone(), detail, hot }
}

/// An engine question on screen.
pub struct PromptDialog {
    pub prompt: u64,
    pub kind: PromptKind,
    dialog: FormDialog<Choice>,
    /// The question in full, on one line.
    question: String,
    /// The form's fields: the secrets typed, and the "remember" checkbox if there is one.
    secrets: Vec<usize>,
    remember: Option<usize>,
}

/// What a button of the question answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Cancel,
    Reject,
    Once,
    Save,
    Submit,
}

/// Said under the question for a pasted Entra ID token.
pub const ENTRA_TOKEN_NOTE: &str = "A token for https://database.windows.net/, as `az account get-access-token --resource https://database.windows.net/` prints it. Kept in memory until it runs out, never stored.";

/// What the dialog says where no keyring is available, by whether the engine keeps the answer
/// in memory all the same (`kept`). A connection's database password is kept until Kvero
/// quits. An SSH password or passphrase is kept only with "Remember", which needs a keyring,
/// and the password of a connection test is kept nowhere.
fn keyring_note(status: &KeyringStatus, kept: bool) -> Option<&'static str> {
    match status {
        KeyringStatus::SessionOnly(_) if kept => Some("No keyring is available: it is kept in memory until Kvero quits."),
        KeyringStatus::SessionOnly(_) => Some("No keyring is available, so it is not kept, not even in memory: the next login asks again."),
        _ => None,
    }
}

/// The way to `host` as a host key failure shows it: this machine, then that host. The error
/// names no other.
fn hops_to(host: &str, caption: &str, state: HopState) -> Block {
    Block::Hops(vec![this_machine(), Hop { host: host.to_string(), caption: caption.to_string(), state }])
}

/// Where every way starts.
fn this_machine() -> Hop {
    Hop { host: "you".into(), caption: "this machine".into(), state: HopState::Here }
}

/// `host:port` as a hop's chip shows it: the port only when it is not SSH's own, so a chain
/// of several hosts keeps to one line.
fn address(host: &str, port: u16) -> String {
    if port == 22 { host.to_string() } else { host_port(host, port) }
}

/// The way a question is asked on, as its dialog shows it (S26, S27): this machine, every SSH
/// host of the connection's chain (the jump hosts, then the SSH host), and the database
/// behind the last, by the connection's name. The host that asks is highlighted, its caption
/// followed by `note` ("asking", "new key"); the hosts before it were reached, those after it
/// and the database not yet. A question without a chain (one a test makes up) shows this
/// machine and `alone`, the host that asks.
fn chain_hops(chain: &HopChain, alone: Hop, note: &str) -> Block {
    let mut hops = vec![this_machine()];
    if chain.hops.is_empty() {
        hops.push(alone);
        return Block::Hops(hops);
    }
    let last = chain.hops.len() - 1;
    for (i, h) in chain.hops.iter().enumerate() {
        let role = if i == last { "SSH host" } else { "jump host" };
        let (caption, state) = match i.cmp(&chain.asking) {
            std::cmp::Ordering::Less => (role.to_string(), HopState::Passed),
            std::cmp::Ordering::Equal => (format!("{role} · {note}"), HopState::Asking),
            std::cmp::Ordering::Greater => (role.to_string(), HopState::Ahead),
        };
        hops.push(Hop { host: address(&h.host, h.port), caption, state });
    }
    if let Some(to) = &chain.to {
        let caption = if to.name.is_empty() { "database".to_string() } else { to.name.clone() };
        hops.push(Hop { host: host_port(&to.host, to.port), caption, state: HopState::Ahead });
    }
    Block::Hops(hops)
}

/// [`chain_hops`] for the login `t`: the host that logs in asking.
fn login_hops(t: &LoginTarget) -> Block {
    let alone = Hop { host: address(&t.host, t.port), caption: format!("{} · asking", t.profile), state: HopState::Asking };
    chain_hops(&t.chain, alone, "asking")
}

/// The line an unknown-host question gets when the host's certificate was set aside, from
/// the engine's clause (`why`, "it expired on 2026-10-01"): one sentence.
pub fn host_certificate_line(why: &str) -> String {
    let end = if why.ends_with('.') { "" } else { "." };
    format!("The host's certificate was not used: {why}{end}")
}

/// The footer's keys of a question with a field: Enter answers it, Esc cancels.
fn answer_keys(answer: &str) -> Vec<(String, String)> {
    vec![("Enter".into(), answer.into()), ("Esc".into(), "cancels".into())]
}

impl PromptDialog {
    /// The dialog for an engine question. `keyring` decides whether "remember" is offered.
    pub fn new(prompt: u64, kind: PromptKind, keyring: &KeyringStatus) -> PromptDialog {
        let mut form: Form<Choice> = Form::new();
        let mut secrets = Vec::new();
        let mut remember = None;
        let can_remember = !matches!(keyring, KeyringStatus::SessionOnly(_));
        let mut blocks = Vec::new();
        let mut keys = Vec::new();
        // The title, whose question it is, the question in full, and the message.
        let (title, subtitle, question, message) = match &kind {
            PromptKind::HostKey(k) => {
                let at = format!("{}:{}", k.host, k.port);
                blocks.push(Block::Text(format!(
                    "{at} presents this {} key. Compare its fingerprint with the one the server's administrator gave you before you trust it.",
                    k.key_type
                )));
                let alone = Hop { host: at.clone(), caption: "new key".into(), state: HopState::Asking };
                blocks.push(chain_hops(&k.chain, alone, "new key"));
                blocks.push(Block::Fingerprint { label: format!("Presented now · {}", k.key_type), chip: None, text: k.fingerprint.clone() });
                // A host certificate that failed a check: the key above is the plain key
                // inside it, and the user should know why the CA's word did not count.
                if let Some(why) = &k.certificate_set_aside {
                    blocks.push(Block::Text(host_certificate_line(why)));
                }
                if !k.other_known_types.is_empty() {
                    blocks.push(Block::Text(format!(
                        "Other key types are on record for this host ({}): a new key type is worth a closer look.",
                        k.other_known_types.join(", ")
                    )));
                }
                // The dialog takes the focus whenever the engine asks, maybe while the user is
                // typing: Enter must not trust a key. Cancel is the default button and has the
                // focus; the ways to trust are set apart at the left.
                form.add_button_left("Trust once", ButtonKind::Normal, Choice::Once);
                form.add_button_left("Trust and save", ButtonKind::Normal, Choice::Save);
                let cancel = form.add_button("Cancel", ButtonKind::Normal, Choice::Reject);
                form.set_default(cancel);
                ("Unknown host key".to_string(), k.host.clone(), format!("The SSH host {} is not known", k.host), String::new())
            }
            // The question names the SSH profile that logs in: two profiles may reach the same
            // host as the same user. "Remember" only where the engine would look it up again.
            PromptKind::SshPassword { target: t, can_remember: kept } => {
                blocks.push(login_hops(t));
                secrets.push(form.add_password(&format!("Password for {}@{}", t.user, t.host)));
                if can_remember && *kept {
                    remember = Some(form.add_checkbox("Remember", false));
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Connect", ButtonKind::Primary, Choice::Submit);
                keys = answer_keys("connects");
                let question = format!("SSH password for {}@{} (profile {})", t.user, t.host, t.profile);
                ("SSH password".to_string(), format!("profile {}", t.profile), question, keyring_note(keyring, false).unwrap_or("").to_string())
            }
            PromptKind::KeyPassphrase { target, key, can_remember: kept } => {
                blocks.push(login_hops(target));
                secrets.push(form.add_password(&format!("Passphrase for {}", key.display())));
                if can_remember && *kept {
                    remember = Some(form.add_checkbox("Remember", false));
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Unlock", ButtonKind::Primary, Choice::Submit);
                keys = answer_keys("unlocks");
                let question = format!("Passphrase for the key {} (profile {})", key.display(), target.profile);
                ("Key passphrase".to_string(), format!("profile {}", target.profile), question, keyring_note(keyring, false).unwrap_or("").to_string())
            }
            PromptKind::KeyboardInteractive(round) => {
                let t = &round.target;
                blocks.push(login_hops(t));
                for (i, (label, echo)) in round.prompts.iter().enumerate() {
                    let label = label.trim().trim_end_matches(':').to_string();
                    let label = if label.is_empty() { format!("Answer {}", i + 1) } else { label };
                    secrets.push(if *echo { form.add_text(&label, "") } else { form.add_password(&label) });
                }
                let mut m = String::new();
                if !round.name.is_empty() {
                    m.push_str(&round.name);
                }
                if !round.instructions.is_empty() {
                    if !m.is_empty() {
                        m.push('\n');
                    }
                    m.push_str(&round.instructions);
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Continue", ButtonKind::Primary, Choice::Submit);
                keys = answer_keys("continues");
                ("SSH login".to_string(), format!("{}@{} · profile {}", t.user, t.host, t.profile), format!("{}@{} asks", t.user, t.host), m)
            }
            PromptKind::DatabasePassword { connection, name, user, retry } => {
                secrets.push(form.add_password(&format!("Password for {user}")));
                // A connection test asks for a connection of no id: the engine keeps nothing of
                // its answer, so there is nothing to remember.
                let test = connection.is_none();
                if can_remember && !test {
                    remember = Some(form.add_checkbox("Remember", true));
                }
                let mut m = String::new();
                if *retry {
                    m.push_str("The password was not accepted. ");
                }
                if let Some(n) = keyring_note(keyring, !test) {
                    m.push_str(n);
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Connect", ButtonKind::Primary, Choice::Submit);
                keys = answer_keys("connects");
                ("Database password".to_string(), name.clone(), format!("Password for {user} on {name}"), m.trim().to_string())
            }
            PromptKind::EntraToken { name, again, .. } => {
                secrets.push(form.add_password("Access token"));
                // Never remembered: the engine keeps it in memory until it runs out.
                let mut m = String::new();
                if *again {
                    m.push_str("The token pasted before ran out or was not accepted. ");
                }
                m.push_str(ENTRA_TOKEN_NOTE);
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Connect", ButtonKind::Primary, Choice::Submit);
                keys = answer_keys("connects");
                ("Entra ID token".to_string(), name.clone(), format!("Access token for {name}"), m)
            }
            PromptKind::LegacyTls { connection, name, host, reason } => {
                blocks.push(Block::Text(format!(
                    "{host} refused the TLS handshake ({reason}). SQL Server 2012 and older, and servers on an old Windows, know only TLS 1.0 or 1.1 and old ciphers, which are no longer considered safe. Kvero can try again with those allowed."
                )));
                blocks.push(Block::Text(
                    "The certificate is checked as the connection's TLS mode says. What goes over the connection is encrypted with the old ciphers, which someone in the network path may be able to break."
                        .to_string(),
                ));
                // As for a host key, Enter must not allow it: Cancel is the default button.
                // Saving goes into the profile, or for a test into its form.
                let save = if connection.is_none() { "Allow in the form" } else { "Allow and save" };
                form.add_button_left("Allow once", ButtonKind::Normal, Choice::Once);
                form.add_button_left(save, ButtonKind::Normal, Choice::Save);
                let cancel = form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                ("Outdated TLS".to_string(), name.clone(), format!("{host} refused the TLS handshake"), String::new())
            }
            // PLAN-CONNECT-SCRIPT section 7: a program named in connections.toml, which may have
            // changed in a synced folder, never runs without the user's word.
            PromptKind::RunScript { name, profile, script, command, kept } => {
                let whose = match profile {
                    Some(p) => format!("The SSH profile {p}"),
                    None => name.clone(),
                };
                let to = if profile.is_some() { format!(" to {name}") } else { String::new() };
                blocks.push(Block::Text(format!("{whose} runs the script {script} before connecting{to}. It runs on this computer, as you:")));
                blocks.push(Block::Code(command.clone()));
                blocks.push(Block::Text(
                    if *kept {
                        "Kvero asks again when the program or its arguments change."
                    } else {
                        "The connection is not saved yet, so Kvero asks again next time."
                    }
                    .to_string(),
                ));
                // As for a host key, Enter must not run it: "Don't run" is the default button.
                form.add_button_left("Run", ButtonKind::Normal, Choice::Once);
                let cancel = form.add_button("Don't run", ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                ("Script before connecting".to_string(), name.clone(), format!("Run {script} before connecting?"), String::new())
            }
        };
        let mut dialog = FormDialog::new(&title, &message, form);
        dialog.subtitle = subtitle;
        dialog.body = Body::new(blocks);
        dialog.keys = keys;
        if matches!(kind, PromptKind::HostKey(_) | PromptKind::LegacyTls { .. } | PromptKind::RunScript { .. }) {
            dialog.width = PANEL_WIDE;
        }
        PromptDialog { prompt, kind, dialog, question, secrets, remember }
    }

    /// Whether the secret should go into the keyring.
    pub fn remember(&self) -> bool {
        self.remember.is_some_and(|i| self.dialog.form.checked(i))
    }

    /// The question in full, on one line: what it asks, and for whom. (The panel splits it
    /// into its title, the profile after it, and the login over the field.)
    pub fn title(&self) -> &str {
        &self.question
    }

    /// What it says under the title.
    pub fn message(&self) -> &str {
        &self.dialog.message
    }

    /// The text of its body, one block a line (for tests).
    pub fn body_text(&self) -> String {
        self.dialog.body.plain()
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        self.dialog.form.focused_button()
    }

    /// The hosts the question shows the way through, this machine first; none for a question
    /// that shows no way (a database password).
    pub fn hops(&self) -> &[Hop] {
        self.dialog.body.blocks.iter().find_map(|b| if let Block::Hops(h) = b { Some(h.as_slice()) } else { None }).unwrap_or(&[])
    }

    /// Types `text` into the `k`th field the question asks for (a test's answer).
    pub fn set_secret(&mut self, k: usize, text: &str) {
        if let Some(&i) = self.secrets.get(k) {
            self.dialog.form.set_value(i, text);
        }
    }

    /// The answer `c` gives.
    fn answer_for(&self, c: Choice) -> Answer {
        match c {
            Choice::Cancel => Answer::Cancel,
            Choice::Reject => Answer::HostKey(HostKeyDecision::Reject),
            Choice::Once | Choice::Save if matches!(self.kind, PromptKind::LegacyTls { .. } | PromptKind::RunScript { .. }) => {
                Answer::Allow { remember: c == Choice::Save }
            }
            Choice::Once => Answer::HostKey(HostKeyDecision::AcceptOnce),
            Choice::Save => Answer::HostKey(HostKeyDecision::AcceptAndSave),
            Choice::Submit => {
                let values: Vec<Secret> = self.secrets.iter().map(|&i| Secret::new(self.dialog.form.value(i))).collect();
                match &self.kind {
                    PromptKind::KeyboardInteractive(_) => Answer::Secrets(values),
                    _ => Answer::Secret { secret: values.into_iter().next().unwrap_or_else(|| Secret::new("")), remember: self.remember() },
                }
            }
        }
    }

    /// Input; the answer once the user gave one (Esc and Cancel are answers too).
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<Answer> {
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Pressed(c)) => ModalReply::Act(self.answer_for(c)),
            Reply::Action(FormAction::Cancel) => ModalReply::Act(match self.kind {
                PromptKind::HostKey(_) => Answer::HostKey(HostKeyDecision::Reject),
                _ => Answer::Cancel,
            }),
            r => ModalReply::shown(&r),
        }
    }
}

form_overlay!(PromptDialog);

/// The dialog for a connection that failed at a host key there is no going past: a changed
/// key, a revoked one, or a known_hosts that cannot be read. It is a danger dialog (the error
/// icon, the error border) with Close only, which has the focus. `None` for any other error,
/// and for a key the user declined (that was their answer). It is laid out from the error's
/// typed [`HostKeyFailure`]; the system ssh gives none, and its own text is shown.
pub fn host_key_failure(e: &DbError) -> Option<FormDialog<()>> {
    if e.stage != Stage::HostKey {
        return None;
    }
    let (title, subtitle, blocks) = match e.host_key.as_deref().cloned() {
        Some(HostKeyFailure::Rejected { .. }) => return None,
        Some(HostKeyFailure::Changed { host, key_type, fingerprint, trusted, trusted_added, known_hosts, line }) => {
            let mut blocks = vec![
                Block::Text(format!(
                    "The {key_type} key {host} presents does not match the one on record, so Kvero did not connect and sent nothing. That happens after a server is reinstalled. It also happens when someone intercepts the connection."
                )),
                hops_to(&host, "key changed", HopState::Changed),
            ];
            // The key on record above the presented one, so the two can be compared with what
            // the server's administrator reads off the server; with the day Kvero trusted it,
            // when its own record says (known_hosts keeps no date, so a key trusted outside
            // Kvero has none).
            if let Some(trusted) = trusted {
                blocks.push(Block::Fingerprint { label: trusted_label(trusted_added), chip: None, text: trusted });
            }
            blocks.push(Block::Fingerprint { label: "Presented now".into(), chip: Some("changed".into()), text: fingerprint });
            blocks.push(Block::Text(format!(
                "If the change is expected (ask the server's administrator), remove the old entry ({} line {line}) and connect again:",
                known_hosts.display()
            )));
            blocks.push(Block::Code(HostKeyError::remove_command(&host, &known_hosts)));
            ("Host key changed", host, blocks)
        }
        Some(HostKeyFailure::Revoked { host, fingerprint, known_hosts, line }) => (
            "Host key revoked",
            host.clone(),
            vec![
                Block::Text(format!(
                    "{} line {line} marks the key the server presents as revoked, so Kvero did not connect and sent nothing.",
                    known_hosts.display()
                )),
                hops_to(&host, "key revoked", HopState::Changed),
                Block::Fingerprint { label: "Presented now".into(), chip: Some("revoked".into()), text: fingerprint },
            ],
        ),
        Some(HostKeyFailure::File { known_hosts, reason }) => (
            "Host key cannot be checked",
            String::new(),
            vec![Block::Text(format!("Kvero cannot use {}, so it did not connect and sent nothing:", known_hosts.display())), Block::Text(reason)],
        ),
        None => ("Host key not trusted", String::new(), vec![Block::Text(e.message.clone())]),
    };
    let mut form = Form::new();
    form.add_button("Close", ButtonKind::Normal, ());
    let mut d = FormDialog::message(title, Body::new(blocks), form);
    d.subtitle = subtitle;
    d.danger = true;
    d.width = PANEL_WIDE;
    Some(d)
}

/// The label over the fingerprint on record in the changed-key dialog: "Trusted", and the day
/// Kvero trusted it (in UTC, as `ssh` dates certificates) when that is known.
fn trusted_label(added: Option<u64>) -> String {
    match added {
        Some(secs) => format!("Trusted · added {}", kvero_platform::time::utc_date(secs)),
        None => "Trusted".to_string(),
    }
}

/// The line the Messages pane gets for a host key failure: what happened and that nothing was
/// sent; the dialog has the rest. `None` for other errors, and for a host key failure that
/// names no key (the system ssh's), whose own text is shown.
pub fn host_key_note(e: &DbError) -> Option<String> {
    if e.stage != Stage::HostKey {
        return None;
    }
    Some(match e.host_key.as_deref()? {
        HostKeyFailure::Changed { host, .. } => format!("The SSH host key of {host} has changed: not connected, nothing was sent."),
        HostKeyFailure::Revoked { host, .. } => format!("The SSH host key of {host} is revoked: not connected, nothing was sent."),
        HostKeyFailure::Rejected { host, .. } => format!("The SSH host key of {host} was not trusted: not connected, nothing was sent."),
        HostKeyFailure::File { known_hosts, .. } => format!("{} cannot be used: not connected, nothing was sent.", known_hosts.display()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_engine::{KeyboardInteractive, LoginTarget, UnknownHostKey};
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    use kvero_ui::widgets::MemoryHost;
    use kvero_ui::window::{ModifiersState, NamedKey};
    use std::time::Instant;

    /// A hop's address shows its port apart from the host, an IPv6 one too; SSH's own port is
    /// left off.
    #[test]
    fn hop_addresses_bracket_ipv6() {
        assert_eq!(address("bastion", 22), "bastion");
        assert_eq!(address("bastion", 2222), "bastion:2222");
        assert_eq!(address("fd00::7", 22), "fd00::7");
        assert_eq!(address("fd00::7", 2222), "[fd00::7]:2222");
    }

    fn press(d: &mut PromptDialog, input: Input) -> Result<Option<Answer>, bool> {
        // The tests that press look for fonts first (`fonts`), and skip without them.
        let (mut text, theme, mut host) = (Text::new(14.0).expect("fonts"), Theme::default(), MemoryHost::default());
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
        d.dialog.set_focused(&mut host, true);
        match d.handle(&mut ui, &mut host, &input) {
            ModalReply::Act(a) => Ok(Some(a)),
            ModalReply::Close => Ok(None),
            ModalReply::Redraw(r) => Err(r),
        }
    }

    /// Whether fonts are installed here, which [`press`] needs; without them, with a note, the
    /// test skips.
    fn fonts() -> bool {
        Text::for_test(14.0).is_some()
    }

    fn typed(d: &mut PromptDialog, s: &str) {
        for ch in s.chars() {
            let _ = press(d, Input::typed(&ch.to_string()));
        }
    }

    const NONE: ModifiersState = ModifiersState::empty();

    #[test]
    fn answers() {
        if !fonts() {
            return;
        }
        let key = UnknownHostKey {
            host: "jump".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            other_known_types: vec![],
            certificate_set_aside: None,
            chain: Default::default(),
        };
        let mut d = PromptDialog::new(1, PromptKind::HostKey(key), &KeyringStatus::Unknown);
        assert_eq!(d.dialog.body.codes().iter().map(|&i| d.dialog.body.block_text(i).unwrap()).collect::<Vec<_>>(), ["SHA256:abc"]);
        // Ctrl+C copies the fingerprint and answers nothing.
        assert!(matches!(press(&mut d, Input::chord("c", ModifiersState::CONTROL)), Err(true)));
        // Enter does not trust the key: Cancel is the default.
        assert!(matches!(press(&mut d, Input::named(NamedKey::Enter, NONE)), Ok(Some(Answer::HostKey(HostKeyDecision::Reject)))));
        assert!(matches!(press(&mut d, Input::named(NamedKey::Escape, NONE)), Ok(Some(Answer::HostKey(HostKeyDecision::Reject)))));
        // Trusting takes the buttons themselves: Tab past the fingerprint's Copy button to
        // "Trust once", again to "Trust and save".
        let _ = press(&mut d, Input::named(NamedKey::Tab, NONE));
        let _ = press(&mut d, Input::named(NamedKey::Tab, NONE));
        assert!(matches!(press(&mut d, Input::named(NamedKey::Enter, NONE)), Ok(Some(Answer::HostKey(HostKeyDecision::AcceptOnce)))));
        let _ = press(&mut d, Input::named(NamedKey::Tab, NONE));
        assert!(matches!(press(&mut d, Input::named(NamedKey::Enter, NONE)), Ok(Some(Answer::HostKey(HostKeyDecision::AcceptAndSave)))));

        let t = LoginTarget { profile: "jump".into(), user: "andreas".into(), host: "jump".into(), port: 22, chain: Default::default() };
        let mut d = PromptDialog::new(2, PromptKind::SshPassword { target: t.clone(), can_remember: true }, &KeyringStatus::Available);
        typed(&mut d, "pw");
        let Ok(Some(Answer::Secret { secret, remember: false })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
        assert_eq!(secret.expose(), "pw");
        // Without a keyring, no "remember".
        let d = PromptDialog::new(3, PromptKind::SshPassword { target: t.clone(), can_remember: true }, &KeyringStatus::SessionOnly("none".into()));
        assert!(d.remember.is_none() && d.dialog.message.contains("memory"));

        let round = KeyboardInteractive {
            target: t,
            name: String::new(),
            instructions: "Two factors".into(),
            prompts: vec![("Password: ".into(), false), ("Code: ".into(), true)],
        };
        let mut d = PromptDialog::new(4, PromptKind::KeyboardInteractive(round), &KeyringStatus::Available);
        typed(&mut d, "a");
        let _ = press(&mut d, Input::named(NamedKey::Tab, NONE));
        typed(&mut d, "123");
        let Ok(Some(Answer::Secrets(v))) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
        assert_eq!(v.iter().map(|s| s.expose().to_string()).collect::<Vec<_>>(), ["a", "123"]);

        let mut d = PromptDialog::new(
            5,
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: true },
            &KeyringStatus::Available,
        );
        assert!(d.dialog.message.contains("not accepted"));
        typed(&mut d, "x");
        let Ok(Some(Answer::Secret { remember: true, .. })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
        assert!(matches!(press(&mut d, Input::named(NamedKey::Escape, NONE)), Ok(Some(Answer::Cancel))));
    }

    /// An SSH password or passphrase question names the profile that logs in, and offers
    /// "Remember" only where the engine says it can keep the answer.
    #[test]
    fn ssh_questions_name_their_profile() {
        if !fonts() {
            return;
        }
        let t = LoginTarget { profile: "twin2".into(), user: "root".into(), host: "gw".into(), port: 22, chain: Default::default() };
        let d = PromptDialog::new(1, PromptKind::SshPassword { target: t.clone(), can_remember: true }, &KeyringStatus::Available);
        assert!(d.title().contains("twin2") && d.title().contains("root@gw"), "{}", d.title());
        assert_eq!((d.dialog.title.as_str(), d.dialog.subtitle.as_str()), ("SSH password", "profile twin2"), "the panel names the profile after its title");
        assert!(d.remember.is_some());
        let key = std::path::PathBuf::from("/keys/id_shared");
        let d = PromptDialog::new(2, PromptKind::KeyPassphrase { target: t.clone(), key: key.clone(), can_remember: true }, &KeyringStatus::Available);
        assert!(d.title().contains("twin2") && d.title().contains("/keys/id_shared"), "{}", d.title());
        assert!(d.remember.is_some());
        // A jump host from ssh_config, or a key file ssh_config names: nothing to remember.
        let d = PromptDialog::new(3, PromptKind::SshPassword { target: t.clone(), can_remember: false }, &KeyringStatus::Available);
        assert!(d.remember.is_none());
        let mut d = PromptDialog::new(4, PromptKind::KeyPassphrase { target: t, key, can_remember: false }, &KeyringStatus::Available);
        assert!(d.remember.is_none());
        typed(&mut d, "phrase");
        let Ok(Some(Answer::Secret { remember: false, .. })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
    }

    /// The question for a pasted Entra ID token has no "Remember", with a keyring too: the
    /// engine keeps the token in memory until it runs out. A second question says the first
    /// token ran out or was refused.
    #[test]
    fn a_pasted_token_is_never_remembered() {
        let kind = |again| PromptKind::EntraToken { connection: Some("erp".into()), name: "ERP".into(), again };
        let mut d = PromptDialog::new(1, kind(false), &KeyringStatus::Available);
        assert!(d.remember.is_none());
        assert_eq!(d.dialog.message, ENTRA_TOKEN_NOTE);
        typed(&mut d, "eyJ0.e30.x");
        let Ok(Some(Answer::Secret { secret, remember: false })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
        assert_eq!(secret.expose(), "eyJ0.e30.x");
        let d = PromptDialog::new(2, kind(true), &KeyringStatus::Available);
        assert!(d.dialog.message.starts_with("The token pasted before ran out or was not accepted. "));
    }

    /// Without a keyring an SSH password or passphrase is kept nowhere (only "Remember" keeps
    /// one, and it needs a keyring): the question says so, and does not say it is kept in
    /// memory as a connection's database password is.
    #[test]
    fn without_a_keyring_ssh_secrets_are_said_to_be_kept_nowhere() {
        let none = KeyringStatus::SessionOnly("none".into());
        let t = LoginTarget { profile: "jump".into(), user: "root".into(), host: "gw".into(), port: 22, chain: Default::default() };
        let key = std::path::PathBuf::from("/keys/id_jump");
        for kind in
            [PromptKind::SshPassword { target: t.clone(), can_remember: true }, PromptKind::KeyPassphrase { target: t.clone(), key, can_remember: true }]
        {
            let d = PromptDialog::new(1, kind, &none);
            assert!(d.remember.is_none());
            assert!(d.dialog.message.contains("not kept"), "{}", d.dialog.message);
            assert!(!d.dialog.message.contains("until Kvero quits"), "{}", d.dialog.message);
        }
        let d =
            PromptDialog::new(2, PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: false }, &none);
        assert!(d.dialog.message.contains("kept in memory until Kvero quits"), "{}", d.dialog.message);
    }

    /// A connection test's late password question (a connection of no id) offers no
    /// "Remember": the engine keeps nothing of a test. Nor does it say, without a keyring, that
    /// the password is kept in memory. A connection's question still offers it.
    #[test]
    fn a_tests_password_question_offers_no_remember() {
        if !fonts() {
            return;
        }
        let test = |connection: &str| PromptKind::DatabasePassword {
            connection: (!connection.is_empty()).then(|| connection.into()),
            name: "Shop".into(),
            user: "u".into(),
            retry: true,
        };
        let mut d = PromptDialog::new(1, test(""), &KeyringStatus::Available);
        assert!(d.remember.is_none());
        typed(&mut d, "pw");
        let Ok(Some(Answer::Secret { remember: false, .. })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!("answered without Remember") };
        let d = PromptDialog::new(2, test(""), &KeyringStatus::SessionOnly("none".into()));
        assert!(d.remember.is_none() && !d.dialog.message.contains("until Kvero quits"), "{}", d.dialog.message);
        let d = PromptDialog::new(3, test("shop"), &KeyringStatus::Available);
        assert!(d.remember.is_some() && d.remember());
    }

    /// A changed or revoked key is a dialog with Close only, the fingerprint (and the command
    /// that removes the old entry) as code; a declined key and other errors are no dialog.
    #[test]
    fn host_key_failures() {
        let changed = DbError::new(Stage::HostKey, "Host key: the ssh-ed25519 key of [db]:2222 has CHANGED. The server now presents SHA256:new, but /h/.ssh/known_hosts line 7 holds a different key. Either …").with_host_key(HostKeyFailure::Changed {
            host: "[db]:2222".into(),
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:new".into(),
            trusted: Some("SHA256:old".into()),
            trusted_added: None,
            known_hosts: "/h/.ssh/known_hosts".into(),
            line: 7,
        });
        let d = host_key_failure(&changed).expect("a dialog");
        assert_eq!((d.title.as_str(), d.subtitle.as_str(), d.danger), ("Host key changed", "[db]:2222", true));
        assert_eq!(d.focused_button(), Some("Close"));
        let codes: Vec<&str> = d.body.codes().into_iter().map(|i| d.body.block_text(i).unwrap()).collect();
        assert_eq!(codes, ["SHA256:old", "SHA256:new", "ssh-keygen -R '[db]:2222' -f /h/.ssh/known_hosts"]);
        assert!(d.body.plain().contains("sent nothing"));
        let revoked = DbError::new(Stage::HostKey, "Host key: db presents SHA256:old, which /h/.ssh/known_hosts line 2 marks as revoked.")
            .with_host_key(HostKeyFailure::Revoked { host: "db".into(), fingerprint: "SHA256:old".into(), known_hosts: "/h/.ssh/known_hosts".into(), line: 2 });
        let d = host_key_failure(&revoked).expect("a dialog");
        assert_eq!(d.body.codes().len(), 1);
        let rejected = DbError::new(Stage::HostKey, "Host key: the key SHA256:x of db was not accepted.")
            .with_host_key(HostKeyFailure::Rejected { host: "db".into(), fingerprint: "SHA256:x".into() });
        assert!(host_key_failure(&rejected).is_none());
        assert!(host_key_failure(&DbError { stage: Stage::SshAuth, ..changed }).is_none());
        assert_eq!(host_key_note(&revoked).as_deref(), Some("The SSH host key of db is revoked: not connected, nothing was sent."));
    }

    /// The way through a bastion and a jump host to an SSH host and the database "Shop", the
    /// host at `asking` the one asking.
    fn two_jumps(asking: usize) -> HopChain {
        let hop = |profile: &str, host: &str, port: u16| kvero_engine::ChainHop { profile: profile.into(), user: "ops".into(), host: host.into(), port };
        HopChain {
            hops: vec![hop("bastion", "bastion.example", 2222), hop("mid", "mid.internal", 22), hop("db-host", "db-host.internal", 22)],
            asking,
            to: Some(kvero_engine::Destination::new("10.0.0.7", 5432, "Shop")),
        }
    }

    /// Each hop as (host, caption, state), for comparing.
    fn shown(hops: &[Hop]) -> Vec<(&str, &str, HopState)> {
        hops.iter().map(|h| (h.host.as_str(), h.caption.as_str(), h.state)).collect()
    }

    /// S26: a question shows the whole way: this machine, the jump hosts, the SSH host and the
    /// database by the connection's name. The host that asks is highlighted with what it asks
    /// for, those before it reached, those after it and the database not yet. A host key
    /// question two jumps deep marks the SSH host; the bastion's password question the bastion.
    #[test]
    fn a_question_shows_the_whole_chain_with_the_asking_hop_marked() {
        let key = UnknownHostKey {
            host: "db-host.internal".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            other_known_types: vec![],
            certificate_set_aside: None,
            chain: two_jumps(2),
        };
        let d = PromptDialog::new(1, PromptKind::HostKey(key), &KeyringStatus::Available);
        assert_eq!(
            shown(d.hops()),
            [
                ("you", "this machine", HopState::Here),
                ("bastion.example:2222", "jump host", HopState::Passed),
                ("mid.internal", "jump host", HopState::Passed),
                ("db-host.internal", "SSH host · new key", HopState::Asking),
                ("10.0.0.7:5432", "Shop", HopState::Ahead),
            ]
        );
        assert!(d.body_text().contains("you → bastion.example:2222 → mid.internal → db-host.internal → 10.0.0.7:5432"), "{}", d.body_text());

        let target = LoginTarget { profile: "bastion".into(), user: "ops".into(), host: "bastion.example".into(), port: 2222, chain: two_jumps(0) };
        let d = PromptDialog::new(2, PromptKind::SshPassword { target: target.clone(), can_remember: true }, &KeyringStatus::Available);
        assert_eq!(
            shown(d.hops()),
            [
                ("you", "this machine", HopState::Here),
                ("bastion.example:2222", "jump host · asking", HopState::Asking),
                ("mid.internal", "jump host", HopState::Ahead),
                ("db-host.internal", "SSH host", HopState::Ahead),
                ("10.0.0.7:5432", "Shop", HopState::Ahead),
            ]
        );
        // The passphrase and keyboard-interactive questions show it alike; a connection test
        // of a form without a name shows the database as such.
        let mut unnamed = two_jumps(1);
        unnamed.to = Some(kvero_engine::Destination::new("10.0.0.7", 5432, ""));
        let mid = LoginTarget { profile: "mid".into(), host: "mid.internal".into(), port: 22, chain: unnamed, ..target };
        let kinds = [
            PromptKind::KeyPassphrase { target: mid.clone(), key: "/keys/id_mid".into(), can_remember: true },
            PromptKind::KeyboardInteractive(KeyboardInteractive {
                target: mid,
                name: String::new(),
                instructions: String::new(),
                prompts: vec![("Code:".into(), true)],
            }),
        ];
        for kind in kinds {
            let d = PromptDialog::new(3, kind, &KeyringStatus::Available);
            let hops = shown(d.hops());
            assert_eq!(hops[2], ("mid.internal", "jump host · asking", HopState::Asking));
            assert_eq!(hops[4], ("10.0.0.7:5432", "database", HopState::Ahead));
        }

        // Without a chain (made up), this machine and the host that asks.
        let alone = LoginTarget { profile: "gw".into(), user: "root".into(), host: "gw".into(), port: 22, chain: HopChain::default() };
        let d = PromptDialog::new(4, PromptKind::SshPassword { target: alone, can_remember: false }, &KeyringStatus::Available);
        assert_eq!(shown(d.hops()), [("you", "this machine", HopState::Here), ("gw", "gw · asking", HopState::Asking)]);
        let d = PromptDialog::new(
            5,
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "u".into(), retry: false },
            &KeyringStatus::Available,
        );
        assert!(d.hops().is_empty());
    }

    /// S27: the changed-key dialog shows the day Kvero trusted the key on record next to its
    /// fingerprint, when its record has it, and nothing more when it has not (a key trusted
    /// outside Kvero).
    #[test]
    fn a_changed_key_shows_when_the_trusted_one_was_added() {
        let changed = |added: Option<u64>| {
            DbError::new(Stage::HostKey, "Host key: the key of db has CHANGED.").with_host_key(HostKeyFailure::Changed {
                host: "db".into(),
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:new".into(),
                trusted: Some("SHA256:old".into()),
                trusted_added: added,
                known_hosts: "/h/.ssh/known_hosts".into(),
                line: 7,
            })
        };
        let d = host_key_failure(&changed(Some(1_764_633_600))).expect("a dialog");
        assert!(d.body.plain().contains("Trusted · added 2025-12-02: SHA256:old"), "{}", d.body.plain());
        let d = host_key_failure(&changed(None)).expect("a dialog");
        assert!(d.body.plain().contains("\nTrusted: SHA256:old"), "{}", d.body.plain());
        assert!(!d.body.plain().contains("added"), "{}", d.body.plain());
        // Late on a day in UTC is still that day.
        assert_eq!(trusted_label(Some(1_764_633_600 + 86_399)), "Trusted · added 2025-12-02");
    }
}
