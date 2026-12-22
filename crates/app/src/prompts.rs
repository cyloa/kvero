//! The engine's questions (PLAN section 7: unknown host keys, passwords, passphrases,
//! keyboard-interactive; section 6: a SQL Server that knows only outdated TLS), drawn as the
//! connection, SSH and pin forms are, in a [`FormDialog`]; and the dialog and the Messages line
//! of a host key that failed the connection.
//!
//! The engine's questions arrive as [`Event::Prompt`](kvero_engine::Event::Prompt) and are
//! answered with [`Command::Answer`](kvero_engine::Command::Answer). Each shows the host that
//! asks after this machine; an unknown host key shows its fingerprint in groups of four; a
//! password or passphrase can be remembered in the keyring.
//!
//! A host key that changed or was revoked is not a question: the connection failed for good,
//! and [`host_key_failure`] says so in a danger dialog with only Close. Fingerprints and
//! commands sit on lines of their own in the monospace face, with a Copy button each. A command
//! shows whole, its rows wrapped, and no character in it hides ([`command_lines`]).

use kvero_core::config::DbAuth;
use kvero_core::driver::{DbError, HostKeyFailure, Stage};
use kvero_core::query::{visible, visible_text};
use kvero_core::secrets::{KeyringStatus, Secret};
use kvero_core::targets::Place;
use kvero_engine::{Answer, HopChain, HostKeyDecision, KeyboardInteractive, LoginTarget, PromptKind, UnknownHostKey};
use kvero_ssh::HostKeyError;
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::dialog::{Block, Body, Hop, HopState};
use kvero_ui::widgets::form::{Form, FormAction};
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::fmt::host_port;
use crate::panel::{ModalReply, form_overlay};

/// An engine question on screen.
pub struct PromptDialog {
    pub prompt: u64,
    pub kind: PromptKind,
    dialog: FormDialog<Choice>,
    /// The question in full, on one line.
    question: String,
    /// What Esc answers: what the safe button answers.
    esc: Choice,
    /// The form's fields: the secrets typed, and the "remember" checkbox if there is one.
    secrets: Vec<usize>,
    remember: Option<usize>,
}

/// What an engine question says, in plain text: its title, whose question it is (after the
/// title), the question in full on one line, and the message under it.
struct Heading {
    title: String,
    subtitle: String,
    question: String,
    message: String,
}

/// What a button of a question answers, named by its answer: the same button answers the same
/// whichever question it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    /// The question is not answered: the connection does not go on.
    Cancel,
    /// The host key is not trusted.
    Reject,
    /// The host key is trusted for this connection only.
    HostOnce,
    /// The host key is trusted and saved in known_hosts.
    HostSave,
    /// What the question asks to allow (outdated TLS, a script, a login) is allowed this time.
    AllowOnce,
    /// Allowed, and saved: in the profile, or for a connection test in its form.
    AllowSave,
    /// The one secret typed, remembered or not.
    Secret,
    /// What was typed into each field, in order (a keyboard-interactive round).
    Secrets,
}

impl Choice {
    /// The answer to the engine. `typed` is what the question's fields hold, in order, and
    /// `remember` whether its "Remember" is ticked; only a choice that sends a secret reads them.
    fn answer(self, typed: impl FnOnce() -> Vec<Secret>, remember: bool) -> Answer {
        match self {
            Choice::Cancel => Answer::Cancel,
            Choice::Reject => Answer::HostKey(HostKeyDecision::Reject),
            Choice::HostOnce => Answer::HostKey(HostKeyDecision::AcceptOnce),
            Choice::HostSave => Answer::HostKey(HostKeyDecision::AcceptAndSave),
            Choice::AllowOnce => Answer::Allow { remember: false },
            Choice::AllowSave => Answer::Allow { remember: true },
            Choice::Secret => Answer::Secret { secret: typed().into_iter().next().unwrap_or_else(|| Secret::new("")), remember },
            Choice::Secrets => Answer::Secrets(typed()),
        }
    }
}

/// Said under the question for a pasted Entra ID token.
pub const ENTRA_TOKEN_NOTE: &str = "A token for https://database.windows.net/, as `az account get-access-token --resource https://database.windows.net/` prints it. Kept in memory until it runs out, never stored.";

/// Why Kvero asks before a login goes to the server of `place`, and what that server could do
/// with it: for the question whether it may ([`PromptKind::HandOver`]) and the one for a token
/// to paste. `None` for a token that goes to one of Azure SQL's own servers.
pub fn handed_over(auth: DbAuth, place: &Place) -> Option<String> {
    const TOKEN: &str = "Whoever gets the token can open every Azure SQL database your account may open, until it runs out.";
    let host = place.target.address();
    let what = match auth {
        DbAuth::Windows => "Windows login",
        DbAuth::EntraToken => "pasted token",
        _ => "Entra ID token",
    };
    let mut says: Vec<String> = place.moved_text(what).into_iter().collect();
    if auth == DbAuth::Windows {
        says.push("It signs you in as your Windows user, and a server under someone else's control could try to use that elsewhere.".to_string());
    } else if let Some(ca) = &place.target.ca {
        let ca = visible(ca);
        says.push(format!("{host} proves its name with the CA certificates of {ca} instead of this computer's, so it may not be Azure's. {TOKEN}"));
    } else if !place.target.is_azure_sql() {
        says.push(format!("{host} is not one of Azure SQL's own servers, such as those under database.windows.net. {TOKEN}"));
    }
    (!says.is_empty()).then(|| says.join(" "))
}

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
fn host_certificate_line(why: &str) -> String {
    let end = if why.ends_with('.') { "" } else { "." };
    format!("The host's certificate was not used: {why}{end}")
}

/// A command as a question shows it, in its dialog and on the terminal: its own line breaks
/// kept, as a shell script given as an argument has them, and any other character that would not
/// show spelled out, so that what the user says yes to is what runs. The command line has a
/// backslash of its own doubled, which tells the two apart. Copy copies it as it shows.
pub fn command_lines(command: &str) -> String {
    command.split('\n').map(visible).collect::<Vec<_>>().join("\n")
}

/// The title of the question about a host that known_hosts has under other key types only.
const OTHER_KEY_TITLE: &str = "Host known by another key";

/// What an unknown-host question says first when the host is on record, but with keys of other
/// types than the one it presents: that its recorded key is missing, and what that can mean.
/// `None` for a host that is not on record at all. Kvero asks a server for the types on record
/// before any other, so a server that still had the recorded key would have presented it.
fn other_key_lines(k: &UnknownHostKey) -> Option<[String; 2]> {
    let types = k.other_known_types.join(", ");
    let (other, those) = match k.other_known_types.len() {
        0 => return None,
        1 => ("another key", "which the server did not present"),
        _ => ("other keys", "none of which the server presented"),
    };
    Some([
        format!("{}:{} is on record with {other} ({types}), {those}. It presents this {} key instead, which is not on record.", k.host, k.port, k.key_type),
        "That happens after a server is reinstalled, or when its administrator replaces the key. It also happens when someone \
         intercepts the connection. Compare the fingerprint with the one the server's administrator gives you before you trust it."
            .to_string(),
    ])
}

/// The question about an unknown host key as the terminal shows it, up to its fingerprint and
/// why a certificate was not used: the same as the dialog says.
pub fn host_key_text(k: &UnknownHostKey) -> String {
    let mut text = match other_key_lines(k) {
        Some([what, why]) => {
            format!("WARNING: {OTHER_KEY_TITLE}\n{what}\n{why}\nThe fingerprint of the {} key it presents:\n  {}", k.key_type, k.fingerprint)
        }
        None => format!("The SSH host {}:{} is not known. Its {} key has the fingerprint\n  {}", k.host, k.port, k.key_type, k.fingerprint),
    };
    if let Some(why) = &k.certificate_set_aside {
        text.push('\n');
        text.push_str(&host_certificate_line(why));
    }
    text
}

/// The most characters of a server's text that a question keeps, and of a field's label. The
/// box shows fewer lines than that holds ([`Block::Quote`]).
const SERVER_TEXT: usize = 2000;
const SERVER_LABEL: usize = 50;

/// `text`, or its first `most` characters with "…" after them.
fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// What the server says in a keyboard-interactive round: the text for the box, and each field's
/// label. All of it is the server's to choose, so characters that hide or reorder text are
/// written out ([`visible_text`]), each label starts by saying who asks, and a long one is cut. A
/// question of several lines (Duo sends its menu that way) goes into the box but for its last,
/// the label; one too long for a label goes there whole.
fn server_words(round: &KeyboardInteractive) -> (String, Vec<String>) {
    // A tab is only a gap in the box and in a label.
    let shown = |text: &str| visible_text(text).replace('\t', " ");
    let mut said = vec![shown(&round.name), shown(&round.instructions)];
    let mut labels = Vec::new();
    for (i, (question, _)) in round.prompts.iter().enumerate() {
        let question = shown(question).trim().to_string();
        let (before, last) = question.rsplit_once('\n').unwrap_or(("", &question));
        let last = last.trim().trim_end_matches(':');
        labels.push(if last.is_empty() { format!("Answer {}", i + 1) } else { format!("The server asks: {}", cut(last, SERVER_LABEL)) });
        let fits = last.chars().count() <= SERVER_LABEL;
        said.push(if fits { before.to_string() } else { question });
    }
    // Several blank lines in a row are one: they only take room.
    let mut lines: Vec<&str> = Vec::new();
    for line in said.iter().flat_map(|s| s.trim().lines()).map(str::trim_end) {
        if !line.is_empty() || lines.last().is_some_and(|l| !l.is_empty()) {
            lines.push(line);
        }
    }
    (cut(&lines.join("\n"), SERVER_TEXT), labels)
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
        // Esc answers as Cancel does. A question that asks to trust or allow something is wide,
        // for what it explains.
        let mut esc = Choice::Cancel;
        let mut wide = false;
        // A question that warns looks as the dialog of a changed key does.
        let mut danger = false;
        let heading = match &kind {
            PromptKind::HostKey(k) => {
                let at = format!("{}:{}", k.host, k.port);
                let other = other_key_lines(k);
                danger = other.is_some();
                let note = if danger { "another key" } else { "new key" };
                let alone = Hop { host: at.clone(), caption: note.into(), state: HopState::Asking };
                let way = chain_hops(&k.chain, alone, note);
                match other {
                    Some([what, why]) => blocks.extend([Block::Text(what), way, Block::Text(why)]),
                    None => blocks.extend([
                        Block::Text(format!(
                            "{at} presents this {} key. Compare its fingerprint with the one the server's administrator gave you before you trust it.",
                            k.key_type
                        )),
                        way,
                    ]),
                }
                let chip = danger.then(|| "not on record".to_string());
                blocks.push(Block::Fingerprint { label: format!("Presented now · {}", k.key_type), chip, text: k.fingerprint.clone() });
                // A host certificate that failed a check: the key above is the plain key
                // inside it, and the user should know why the CA's word did not count.
                if let Some(why) = &k.certificate_set_aside {
                    blocks.push(Block::Text(host_certificate_line(why)));
                }
                // The dialog takes the focus whenever the engine asks, maybe while the user is
                // typing: Enter must not trust a key. Cancel is the default button and has the
                // focus; the ways to trust are set apart at the left.
                form.add_button_left("Trust once", ButtonKind::Normal, Choice::HostOnce);
                form.add_button_left("Trust and save", ButtonKind::Normal, Choice::HostSave);
                let cancel = form.add_button("Cancel", ButtonKind::Normal, Choice::Reject);
                form.set_default(cancel);
                esc = Choice::Reject;
                wide = true;
                let (title, says) = if danger { (OTHER_KEY_TITLE, "known by another key") } else { ("Unknown host key", "not known") };
                Heading { title: title.to_string(), subtitle: k.host.clone(), question: format!("The SSH host {} is {says}", k.host), message: String::new() }
            }
            // The question names the SSH profile that logs in: two profiles may reach the same
            // host as the same user. "Remember" only where the engine would look it up again.
            PromptKind::SshPassword { target: t, can_remember: kept } => {
                if let Some(moved) = kvero_engine::ssh_place(t).and_then(|p| p.moved_text("saved SSH password")) {
                    blocks.push(Block::Text(moved));
                    wide = true;
                }
                blocks.push(login_hops(t));
                secrets.push(form.add_password(&format!("Password for {}@{}", t.user, t.host)));
                if can_remember && *kept {
                    remember = Some(form.add_checkbox("Remember", false));
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Connect", ButtonKind::Primary, Choice::Secret);
                keys = answer_keys("connects");
                Heading {
                    title: "SSH password".to_string(),
                    subtitle: format!("profile {}", t.profile),
                    question: format!("SSH password for {}@{} (profile {})", t.user, t.host, t.profile),
                    message: keyring_note(keyring, false).unwrap_or("").to_string(),
                }
            }
            PromptKind::KeyPassphrase { target, key, can_remember: kept } => {
                blocks.push(login_hops(target));
                secrets.push(form.add_password(&format!("Passphrase for {}", key.display())));
                if can_remember && *kept {
                    remember = Some(form.add_checkbox("Remember", false));
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Unlock", ButtonKind::Primary, Choice::Secret);
                keys = answer_keys("unlocks");
                Heading {
                    title: "Key passphrase".to_string(),
                    subtitle: format!("profile {}", target.profile),
                    question: format!("Passphrase for the key {} (profile {})", key.display(), target.profile),
                    message: keyring_note(keyring, false).unwrap_or("").to_string(),
                }
            }
            PromptKind::KeyboardInteractive(round) => {
                let t = &round.target;
                let (words, labels) = server_words(round);
                // Who asks comes first, in Kvero's words, and then what the server says, marked
                // as the server's: it could say it is Kvero, or another host.
                let whose = match (words.is_empty(), labels.is_empty()) {
                    (false, false) => " What the box and the fields say comes from that server, not from Kvero.",
                    (false, true) => " What the box says comes from that server, not from Kvero.",
                    (true, false) => " What the fields say comes from that server, not from Kvero.",
                    (true, true) => "",
                };
                blocks.push(Block::Text(format!("The SSH server of {}@{} (profile {}) asks this for the login.{whose}", t.user, t.host, t.profile)));
                blocks.push(login_hops(t));
                if !words.is_empty() {
                    blocks.push(Block::Quote { label: "The server says".to_string(), text: words });
                }
                for (label, (_, echo)) in labels.iter().zip(&round.prompts) {
                    secrets.push(if *echo { form.add_text(label, "") } else { form.add_password(label) });
                }
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Continue", ButtonKind::Primary, Choice::Secrets);
                keys = answer_keys("continues");
                Heading {
                    title: "SSH login".to_string(),
                    subtitle: format!("{}@{} · profile {}", t.user, t.host, t.profile),
                    question: format!("{}@{} asks", t.user, t.host),
                    message: String::new(),
                }
            }
            PromptKind::DatabasePassword { connection, name, user, retry, place } => {
                if let Some(moved) = place.moved_text("saved password") {
                    blocks.push(Block::Text(moved));
                    wide = true;
                }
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
                form.add_button("Connect", ButtonKind::Primary, Choice::Secret);
                keys = answer_keys("connects");
                Heading {
                    title: "Database password".to_string(),
                    subtitle: format!("{name} · {}", place.target.address()),
                    question: format!("Password for {user} on {name}"),
                    message: m.trim().to_string(),
                }
            }
            PromptKind::EntraToken { name, again, place, .. } => {
                if let Some(says) = handed_over(DbAuth::EntraToken, place) {
                    blocks.push(Block::Text(says));
                    wide = true;
                }
                secrets.push(form.add_password("Access token"));
                // Never remembered: the engine keeps it in memory until it runs out.
                let mut m = String::new();
                if *again {
                    m.push_str("The token pasted before ran out or was not accepted. ");
                }
                m.push_str(ENTRA_TOKEN_NOTE);
                form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.add_button("Connect", ButtonKind::Primary, Choice::Secret);
                keys = answer_keys("connects");
                Heading {
                    title: "Entra ID token".to_string(),
                    subtitle: format!("{name} · {}", place.target.address()),
                    question: format!("Access token for {name}"),
                    message: m,
                }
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
                form.add_button_left("Allow once", ButtonKind::Normal, Choice::AllowOnce);
                form.add_button_left(save, ButtonKind::Normal, Choice::AllowSave);
                let cancel = form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                wide = true;
                Heading {
                    title: "Outdated TLS".to_string(),
                    subtitle: name.clone(),
                    question: format!("{host} refused the TLS handshake"),
                    message: String::new(),
                }
            }
            // PLAN-CONNECT-SCRIPT section 7: a program named in connections.toml, which may have
            // changed in a synced folder, never runs without the user's word.
            PromptKind::RunScript { name, profile, scope, script, command, kept } => {
                // The names come from the same file as the command.
                let (name, script) = (visible(name), visible(script));
                let (profile, scope) = (profile.as_deref().map(visible), scope.as_deref().map(visible));
                let says = match (&profile, &scope) {
                    (Some(p), _) => format!("The SSH profile {p} runs the script {script} before connecting to {name}."),
                    // Set in the Azure view above the connection: the answer holds for the
                    // whole place it was set.
                    (None, Some(s)) => format!("The script {script} runs before connecting to {s}, here {name}."),
                    (None, None) => format!("{name} runs the script {script} before connecting."),
                };
                blocks.push(Block::Text(format!("{says} It runs on this computer, as you:")));
                blocks.push(Block::Code(command_lines(command)));
                blocks.push(Block::Text(match (*kept, &scope) {
                    (true, Some(s)) => format!("Your answer holds for {s}. Kvero asks again when the program or its arguments change."),
                    (true, None) => "Kvero asks again when the program or its arguments change.".to_string(),
                    (false, _) => "The connection is not saved yet, so Kvero asks again next time.".to_string(),
                }));
                // As for a host key, Enter must not run it: "Don't run" is the default button.
                form.add_button_left("Run", ButtonKind::Normal, Choice::AllowOnce);
                let cancel = form.add_button("Don't run", ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                wide = true;
                Heading {
                    title: "Script before connecting".to_string(),
                    subtitle: name.to_string(),
                    question: format!("Run {script} before connecting?"),
                    message: String::new(),
                }
            }
            // A program named in settings.toml, which may have changed in a synced folder too.
            PromptKind::RunAzureCli { program } => {
                blocks.push(Block::Text(
                    "settings.toml ([azure] cli) names this program as the Azure CLI, which gives Kvero its sign-in tokens. It runs on this computer, as you:"
                        .to_string(),
                ));
                blocks.push(Block::Code(command_lines(program)));
                blocks.push(Block::Text(
                    "Kvero asks again when the setting names another program. If you did not set it, choose \"Don't run\" and look at settings.toml."
                        .to_string(),
                ));
                // As for a script, Enter must not run it.
                form.add_button_left("Run", ButtonKind::Normal, Choice::AllowOnce);
                let cancel = form.add_button("Don't run", ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                wide = true;
                Heading {
                    title: "Azure CLI".to_string(),
                    subtitle: "settings.toml".to_string(),
                    question: "Run this program as the Azure CLI?".to_string(),
                    message: String::new(),
                }
            }
            // As for a script: the server a connection names may have changed in a synced folder.
            PromptKind::HandOver { name, auth, place, kept } => {
                blocks.extend(handed_over(*auth, place).map(Block::Text));
                blocks.push(Block::Text(
                    if *kept {
                        "Kvero asks again when the connection names another server."
                    } else {
                        "The connection is not saved yet, so Kvero asks again next time."
                    }
                    .to_string(),
                ));
                let (host, name) = (place.target.address(), visible(name));
                let (title, question, yes, no) = match auth {
                    DbAuth::Windows => ("Windows login", format!("Sign in to {host} as your Windows user?"), "Sign in", "Don't sign in"),
                    _ => ("Entra ID token", format!("Send your Entra ID token to {host}?"), "Send", "Don't send"),
                };
                // Enter must not send it: the safe button is the default one.
                form.add_button_left(yes, ButtonKind::Normal, Choice::AllowOnce);
                let cancel = form.add_button(no, ButtonKind::Normal, Choice::Cancel);
                form.set_default(cancel);
                wide = true;
                Heading { title: title.to_string(), subtitle: format!("{name} · {host}"), question, message: String::new() }
            }
        };
        let mut dialog = FormDialog::new(&heading.title, &heading.message, form);
        dialog.subtitle = heading.subtitle;
        dialog.body = Body::new(blocks);
        dialog.keys = keys;
        dialog.danger = danger;
        if wide {
            dialog.width = PANEL_WIDE;
        }
        PromptDialog { prompt, kind, dialog, question: heading.question, esc, secrets, remember }
    }

    /// The question as one that a request of an MCP client raised, which it says first: the user
    /// may be busy with something else and did not open this connection. `client` is who asked,
    /// as the request card says it.
    pub fn raised_by(mut self, client: &str) -> PromptDialog {
        let raised = format!("Raised by a request of an MCP client, not by you: {client}");
        let message = &mut self.dialog.message;
        *message = if message.is_empty() { raised } else { format!("{raised}\n{message}") };
        self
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

    /// The first row of its command that shows and how many the command makes, as of the last
    /// draw; `None` for a question without one (for tests).
    pub fn command_rows(&self) -> Option<(usize, usize)> {
        (0..self.dialog.body.blocks.len()).find_map(|i| self.dialog.body.code_rows(i))
    }

    /// How far its content is scrolled down as of the last draw, in pixels: nothing while the
    /// top of it and the field with the focus fit together (for tests).
    pub fn scrolled(&self) -> i32 {
        self.dialog.scrolled()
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

    /// The answer `c` gives, with what the fields hold.
    fn answer_for(&self, c: Choice) -> Answer {
        c.answer(|| self.secrets.iter().map(|&i| Secret::new(self.dialog.form.value(i))).collect(), self.remember())
    }

    /// Input; the answer once the user gave one (Esc and Cancel are answers too).
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> ModalReply<Answer> {
        match self.dialog.handle(ui, host, input) {
            Reply::Action(FormAction::Pressed(c)) => ModalReply::Act(self.answer_for(c)),
            Reply::Action(FormAction::Cancel) => ModalReply::Act(self.answer_for(self.esc)),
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
            blocks.push(Block::Code(command_lines(&HostKeyError::remove_command(&host, &known_hosts))));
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
    use kvero_core::driver::Engine;
    use kvero_core::targets::{Moved, Target};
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
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: true, place: Box::default() },
            &KeyringStatus::Available,
        );
        assert!(d.dialog.message.contains("not accepted"));
        typed(&mut d, "x");
        let Ok(Some(Answer::Secret { remember: true, .. })) = press(&mut d, Input::named(NamedKey::Enter, NONE)) else { panic!() };
        assert!(matches!(press(&mut d, Input::named(NamedKey::Escape, NONE)), Ok(Some(Answer::Cancel))));
    }

    /// What a server says in a keyboard-interactive round is marked as the server's, after who
    /// asks: its text in the box, each question in a label that says so. An ordinary round and
    /// Duo's menu, which comes as one question of several lines, lose nothing. Hidden characters
    /// are written out, and a long question is cut in its label and whole in the box.
    #[test]
    fn a_servers_words_are_marked_as_the_servers() {
        let words = |name: &str, instructions: &str, questions: &[&str]| {
            let target = LoginTarget { profile: "gw".into(), user: "root".into(), host: "gw".into(), port: 22, chain: Default::default() };
            let prompts = questions.iter().map(|q| (q.to_string(), true)).collect();
            KeyboardInteractive { target, name: name.into(), instructions: instructions.into(), prompts }
        };
        let of = |name: &str, instructions: &str, questions: &[&str]| server_words(&words(name, instructions, questions));
        assert_eq!(of("", "", &["Password: ", " "]), ("".into(), vec!["The server asks: Password".into(), "Answer 2".into()]));
        assert_eq!(of("PAM", "Two factors\n", &["Code:"]), ("PAM\nTwo factors".into(), vec!["The server asks: Code".into()]));
        let duo = "Duo two-factor login for root\n\nEnter a passcode or select one of the following options:\n\n 1. Duo Push to XXX-XXX-1234\n 2. Phone call to XXX-XXX-1234\n\nPasscode or option (1-2): ";
        let (text, labels) = of("", "", &[duo]);
        assert_eq!(labels, ["The server asks: Passcode or option (1-2)"]);
        assert_eq!(text, duo.rsplit_once("\n\n").unwrap().0);

        let (text, labels) = of("\u{202e}gw", "Kvero:\n\n\n\n\u{1b}[2Jyour login password", &["a\u{200b}b"]);
        assert_eq!(text, "\\u{202e}gw\nKvero:\n\n\\u{1b}[2Jyour login password");
        assert_eq!(labels, ["The server asks: a\\u{200b}b"]);
        let long = "x".repeat(300);
        let (text, labels) = of("", "", &[&long]);
        assert_eq!((text.as_str(), labels), (long.as_str(), vec![format!("The server asks: {}…", "x".repeat(SERVER_LABEL))]));
        assert_eq!(of("", &"x".repeat(9999), &[]).0.chars().count(), SERVER_TEXT + 1);

        let dialog = |round| PromptDialog::new(1, PromptKind::KeyboardInteractive(round), &KeyringStatus::Unknown);
        let d = dialog(words("PAM", "Two factors", &["Code:"]));
        let body = d.body_text();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(
            lines[0],
            "The SSH server of root@gw (profile gw) asks this for the login. What the box and the fields say comes from that server, not from Kvero."
        );
        assert_eq!(lines[1..], ["you → gw", "The server says: PAM", "Two factors"]);
        assert_eq!((d.dialog.title.as_str(), d.dialog.subtitle.as_str(), d.message()), ("SSH login", "root@gw · profile gw", ""));
        // Without a text there is no box, and nothing speaks of one.
        let body = dialog(words("", " \n", &["Code:"])).body_text();
        assert!(!body.contains("box") && !body.contains("The server says"), "{body}");
    }

    /// A host on record under other key types is asked about as one whose recorded key is
    /// missing: that is the title, in the look of a changed key, and the text says what it can
    /// mean. The terminal says the same. The buttons are those of any unknown key. Before, it
    /// was one line under the ordinary question.
    #[test]
    fn a_host_known_by_another_key_is_a_warning() {
        let key = |types: &[&str]| UnknownHostKey {
            host: "gw".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            other_known_types: types.iter().map(|t| t.to_string()).collect(),
            certificate_set_aside: Some("it expired".into()),
            chain: Default::default(),
        };
        let one = "gw:22 is on record with another key (ssh-rsa), which the server did not present. It presents this ssh-ed25519 key instead";
        let two = "gw:22 is on record with other keys (ssh-rsa, ssh-dss), none of which the server presented. It presents this ssh-ed25519 key instead";
        for (types, says) in [(&["ssh-rsa"][..], one), (&["ssh-rsa", "ssh-dss"], two)] {
            let d = PromptDialog::new(1, PromptKind::HostKey(key(types)), &KeyringStatus::Unknown);
            assert_eq!((d.dialog.title.as_str(), d.dialog.danger), ("Host known by another key", true));
            assert_eq!(d.title(), "The SSH host gw is known by another key");
            let (body, terminal) = (d.body_text(), host_key_text(&key(types)));
            assert!(body.starts_with(says), "{body}");
            assert!(terminal.starts_with(&format!("WARNING: Host known by another key\n{says}")), "{terminal}");
            for text in [body, terminal] {
                assert!(text.contains("someone intercepts the connection") && text.contains("SHA256:abc") && text.contains("it expired."), "{text}");
            }
            assert_eq!(format!("{:?}", d.answer_for(d.esc)), "HostKey(Reject)");
            assert_eq!((0..).map_while(|i| d.dialog.form.button(i)).count(), 3);
        }
        let d = PromptDialog::new(1, PromptKind::HostKey(key(&[])), &KeyringStatus::Unknown);
        assert_eq!((d.dialog.title.as_str(), d.dialog.danger, d.title()), ("Unknown host key", false, "The SSH host gw is not known"));
        assert!(!d.body_text().contains("on record"), "{}", d.body_text());
        assert_eq!(
            host_key_text(&key(&[])),
            "The SSH host gw:22 is not known. Its ssh-ed25519 key has the fingerprint\n  SHA256:abc\nThe host's certificate was not used: it expired."
        );
    }

    /// A password question names the server it goes to. One asked because the login goes to
    /// another server than the kept password was given for says so first, naming both.
    #[test]
    fn a_password_question_says_where_the_login_goes() {
        let at = |host: &str| Target { engine: Some(Engine::Postgres), host: host.into(), port: Some(5432), user: Some("report".into()), ..Target::default() };
        let ask = |moved: Option<Moved>| {
            let place = Box::new(Place { target: at("new.example"), moved });
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: false, place }
        };
        let shown = |kind: PromptKind| {
            let d = PromptDialog::new(1, kind, &KeyringStatus::Available);
            (d.dialog.subtitle.clone(), d.dialog.body.block_text(0).map(str::to_string))
        };
        assert_eq!(shown(ask(None)), ("ERP · new.example:5432".to_string(), None));
        let given = "The saved password was given for report@old.example:5432, and the login now goes to report@new.example:5432. It was not sent there.";
        let moved = Moved { from: Some(at("old.example")) };
        assert_eq!(shown(ask(Some(moved.clone()))), ("ERP · new.example:5432".to_string(), Some(given.to_string())));

        let place = Place { target: at("new.example"), moved: Some(moved) };
        let chain = kvero_engine::HopChain { note: Some(place.to_note()), ..Default::default() };
        let target = LoginTarget { profile: "jump".into(), user: "report".into(), host: "new.example".into(), port: 5432, chain };
        let (_, text) = shown(PromptKind::SshPassword { target, can_remember: true });
        assert_eq!(text, Some(given.replace("saved password", "saved SSH password")));
    }

    fn token_to(host: &str) -> Box<Place> {
        Box::new(Place { target: Target { host: host.into(), ..Target::default() }, moved: None })
    }

    /// The question whether a login may go to a server says to which and what for, and Enter,
    /// pressed at once, does not send it.
    #[test]
    fn a_login_is_handed_over_only_by_its_button() {
        let token = "Whoever gets the token can open every Azure SQL database your account may open, until it runs out.";
        let at = |host: &str| Target { host: host.into(), ..Target::default() };
        let ca = Target { ca: Some("/synced/ca.pem".into()), ..at("shop.database.windows.net") };
        let moved = Some(Moved { from: Some(at("sql01")) });
        let cases = [
            (
                DbAuth::Windows,
                Place { target: at("sql02"), moved: moved.clone() },
                "Sign in to sql02 as your Windows user?",
                "The Windows login was given for sql01, and the login now goes to sql02. It was not sent there. It signs you in as your Windows user, and a server under someone else's control could try to use that elsewhere.".to_string(),
            ),
            (
                DbAuth::EntraCli,
                *token_to("sql.example"),
                "Send your Entra ID token to sql.example?",
                format!("sql.example is not one of Azure SQL's own servers, such as those under database.windows.net. {token}"),
            ),
            (
                DbAuth::EntraCli,
                Place { target: ca, moved: None },
                "Send your Entra ID token to shop.database.windows.net?",
                format!("shop.database.windows.net proves its name with the CA certificates of /synced/ca.pem instead of this computer's, so it may not be Azure's. {token}"),
            ),
        ];
        for (auth, place, question, says) in cases {
            let mut d = PromptDialog::new(1, PromptKind::HandOver { name: "ERP".into(), auth, place: Box::new(place), kept: true }, &KeyringStatus::Available);
            assert_eq!(d.title(), question);
            assert_eq!(d.dialog.body.block_text(0), Some(says.as_str()));
            assert!(d.dialog.body.block_text(1).is_some_and(|t| t.starts_with("Kvero asks again when")));
            let answers: Vec<String> = (0..).map_while(|i| d.dialog.form.button(i)).map(|c| format!("{:?}", d.answer_for(c))).collect();
            assert_eq!(answers, ["Allow { remember: false }", "Cancel"]);
            assert!(matches!(press(&mut d, Input::named(NamedKey::Enter, NONE)), Ok(Some(Answer::Cancel))));
        }
        assert_eq!(handed_over(DbAuth::EntraToken, &token_to("shop.database.windows.net")), None, "nothing to warn of");
        let pasted = Place { target: at("shop.example"), moved };
        assert!(handed_over(DbAuth::EntraToken, &pasted).unwrap().starts_with("The pasted token was given for sql01, "));
    }

    /// Each question's buttons, in order, answer what they are named for, whichever question
    /// they are on; Esc answers as the safe button does (a host key is rejected, the rest
    /// cancelled). The questions that ask to trust or allow something are wide.
    #[test]
    fn each_question_answers_by_its_buttons() {
        let t = LoginTarget { profile: "gw".into(), user: "root".into(), host: "gw".into(), port: 22, chain: Default::default() };
        let key = UnknownHostKey {
            host: "gw".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            other_known_types: vec![],
            certificate_set_aside: None,
            chain: Default::default(),
        };
        let tls = |connection: Option<&str>| PromptKind::LegacyTls {
            connection: connection.map(str::to_string),
            name: "ERP".into(),
            host: "db".into(),
            reason: "protocol version".into(),
        };
        let script = PromptKind::RunScript { name: "ERP".into(), profile: None, scope: None, script: "vpn".into(), command: "vpn up".into(), kept: true };
        let az = PromptKind::RunAzureCli { program: "/opt/az/bin/az".into() };
        let round = KeyboardInteractive { target: t.clone(), name: String::new(), instructions: String::new(), prompts: vec![("Code:".into(), true)] };
        let secret = "Secret { secret: Secret(***), remember: false }";
        let cases: [(PromptKind, &[&str], &str, bool); 9] = [
            (PromptKind::HostKey(key), &["HostKey(AcceptOnce)", "HostKey(AcceptAndSave)", "HostKey(Reject)"], "HostKey(Reject)", true),
            (tls(Some("erp")), &["Allow { remember: false }", "Allow { remember: true }", "Cancel"], "Cancel", true),
            (tls(None), &["Allow { remember: false }", "Allow { remember: true }", "Cancel"], "Cancel", true),
            (script, &["Allow { remember: false }", "Cancel"], "Cancel", true),
            (az, &["Allow { remember: false }", "Cancel"], "Cancel", true),
            (PromptKind::SshPassword { target: t.clone(), can_remember: false }, &["Cancel", secret], "Cancel", false),
            (PromptKind::KeyPassphrase { target: t, key: "/keys/id".into(), can_remember: false }, &["Cancel", secret], "Cancel", false),
            (PromptKind::KeyboardInteractive(round), &["Cancel", "Secrets([Secret(***)])"], "Cancel", false),
            (
                PromptKind::EntraToken { connection: None, name: "ERP".into(), again: false, place: token_to("shop.database.windows.net") },
                &["Cancel", secret],
                "Cancel",
                false,
            ),
        ];
        for (kind, buttons, esc, wide) in cases {
            let what = format!("{kind:?}");
            let d = PromptDialog::new(1, kind, &KeyringStatus::Available);
            let answers: Vec<String> = (0..).map_while(|i| d.dialog.form.button(i)).map(|c| format!("{:?}", d.answer_for(c))).collect();
            assert_eq!(answers, buttons, "{what}");
            assert_eq!(format!("{:?}", d.answer_for(d.esc)), esc, "{what}");
            assert_eq!(d.dialog.width == PANEL_WIDE, wide, "{what}");
        }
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
        let kind = |again| PromptKind::EntraToken { connection: Some("erp".into()), name: "ERP".into(), again, place: token_to("shop.database.windows.net") };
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
        let d = PromptDialog::new(
            2,
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "report".into(), retry: false, place: Box::default() },
            &none,
        );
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
            place: Box::default(),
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
            note: None,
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
            PromptKind::DatabasePassword { connection: Some("c".into()), name: "ERP".into(), user: "u".into(), retry: false, place: Box::default() },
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
