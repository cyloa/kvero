//! The headless mode: `kvero --exec <connection name or id> <sql>`.
//!
//! Runs the SQL (or standard input for `-`) through the engine like a query tab would, prints the
//! result sets as TSV on stdout (a blank line between sets, `NULL` for NULL, backslash escapes),
//! and messages and errors on stderr. What comes from elsewhere (rows, a server's messages, the
//! names in the files) does not act on the terminal: on stderr a character it would obey or not
//! show is spelled out, and on stdout a control character, there only when it is a terminal.
//! Exit status: 0 when everything ran, 1 when the server or the connection failed, 2 for a usage
//! or configuration problem.
//!
//! Passwords come from the keyring, or are asked on the terminal; without a terminal a missing
//! password fails the run. `KVERO_KEYRING=off` keeps the keyring out of it (scripts, tests).
//!
//! It refuses to run inside Claude Code (`CLAUDECODE` set), whose commands' output goes into
//! the model's context.

use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::path::Path;
use std::sync::Arc;

use kvero_core::config::{Connection, ConnectionsFile, DbAuth, Settings};
use kvero_core::driver::{DbError, Engine as Kind, Flow, Message, MessageLevel, Sink};
use kvero_core::export::{ExportSink, RowFormat, TsvOptions};
use kvero_core::query::{visible, visible_text};
use kvero_core::result::ResultState;
use kvero_core::secrets::{Secret, Secrets};
use kvero_engine::{
    Answer, Command, Delivery, Engine, EngineOptions, Event, HostKeyDecision, KeyboardInteractive, LOCAL_CONNECTION_ID, PromptKind, RunEvent, Split, TabEvent,
};
use kvero_platform::terminal;

use crate::prompts::command_lines;
use crate::tab::ErrorPlace;

const TAB: u64 = 1;
/// The one run `--exec` sends.
const RUN: u64 = 1;

fn usage() -> i32 {
    eprintln!("usage: kvero --exec <connection name or id> <sql | ->");
    2
}

/// Where this mode talks with the user: lines on stderr, answers from the terminal. The tests
/// have one that keeps what it is told.
trait Console {
    fn line(&mut self, text: &str);
    /// Asks with `prompt`; what is typed shows with `echo`.
    fn read(&mut self, prompt: &str, echo: bool) -> io::Result<String>;
}

struct Terminal;

impl Console for Terminal {
    fn line(&mut self, text: &str) {
        eprintln!("{text}");
    }

    fn read(&mut self, prompt: &str, echo: bool) -> io::Result<String> {
        if echo { terminal::read_line(prompt) } else { terminal::read_hidden(prompt) }
    }
}

/// Says `text`, in which nothing from elsewhere acts on the terminal ([`visible_text`]). Its
/// line breaks stay, so a name in it, which has none to show, goes through [`visible`] first.
fn say(t: &mut dyn Console, text: &str) {
    t.line(&visible_text(text));
}

/// An error as the GUI's Messages pane has it: where, then what, in the server's terms, and
/// after a connect that failed what to check.
fn print_error(t: &mut dyn Console, e: &DbError, sql: &str, c: Option<&Connection>) {
    say(t, &error_text(e, sql, c));
}

/// A message from the server, with "warning: " or "error: " before it when it is one.
fn print_message(t: &mut dyn Console, message: &Message) {
    let prefix = match message.level {
        MessageLevel::Info => "",
        MessageLevel::Warning => "warning: ",
        MessageLevel::Error => "error: ",
    };
    say(t, &format!("{prefix}{}", message.text));
}

fn error_text(e: &DbError, sql: &str, c: Option<&Connection>) -> String {
    let dialect = c.map_or(Kind::Sqlite, |c| c.engine);
    let mut text = format!("error{}: {}", ErrorPlace::of(e, sql).words(), e.describe(dialect));
    if let Some(a) = c.and_then(|c| e.advice(c)) {
        text.push('\n');
        text.push_str(a);
    }
    text
}

fn hidden(t: &mut dyn Console, prompt: &str, remember: bool) -> Answer {
    match t.read(&visible(prompt), false) {
        Ok(s) => Answer::Secret { secret: Secret::new(s), remember },
        Err(_) => Answer::Cancel,
    }
}

/// One round of questions an SSH server asks in its own words. Who asks is said first, and every
/// line the server sent has `(user@host)` before it, as `ssh` marks its prompts: a server that
/// writes "Password for report on ERP: " does not pass for Kvero asking for that password.
fn ask_for_server(round: &KeyboardInteractive, t: &mut dyn Console) -> Answer {
    let target = &round.target;
    let who = visible(&format!("{}@{}", target.user, target.host)).into_owned();
    let marked = |text: &str| visible_text(text).split('\n').map(|l| format!("({who}) {}", l.trim_end_matches('\r'))).collect::<Vec<_>>().join("\n");
    say(t, &format!("The SSH server {who} (profile {}) asks:", visible(&target.profile)));
    let instructions = round.instructions.trim_end();
    if !instructions.is_empty() {
        say(t, &marked(instructions));
    }
    let mut answers = Vec::new();
    for (prompt, echo) in &round.prompts {
        match t.read(&marked(prompt), *echo) {
            Ok(a) => answers.push(Secret::new(a)),
            Err(_) => return Answer::Cancel,
        }
    }
    Answer::Secrets(answers)
}

/// Answers a prompt on the terminal; without one every question is declined.
fn ask(kind: &PromptKind, t: &mut dyn Console) -> Answer {
    match kind {
        PromptKind::HostKey(k) => {
            say(t, &crate::prompts::host_key_text(k));
            match t.read("Trust it? [y]es and save / [o]nce / [N]o: ", true) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::HostKey(HostKeyDecision::AcceptAndSave),
                Ok(a) if a.eq_ignore_ascii_case("o") || a.eq_ignore_ascii_case("once") => Answer::HostKey(HostKeyDecision::AcceptOnce),
                _ => Answer::HostKey(HostKeyDecision::Reject),
            }
        }
        PromptKind::SshPassword { target, .. } => {
            if let Some(moved) = kvero_engine::ssh_place(target).and_then(|p| p.moved_text("saved SSH password")) {
                say(t, &moved);
            }
            hidden(t, &format!("SSH password for {}@{} (profile {}): ", target.user, target.host, target.profile), false)
        }
        PromptKind::KeyPassphrase { target, key, .. } => hidden(t, &format!("Passphrase for {} (profile {}): ", key.display(), target.profile), false),
        PromptKind::KeyboardInteractive(round) => ask_for_server(round, t),
        PromptKind::DatabasePassword { name, user, retry, place, .. } => {
            if *retry {
                say(t, "The password was not accepted.");
            }
            if let Some(moved) = place.moved_text("saved password") {
                say(t, &moved);
            }
            hidden(t, &format!("Password for {user} on {name} ({}): ", place.target.address()), false)
        }
        PromptKind::EntraToken { name, again, place, .. } => {
            if *again {
                say(t, "The token pasted before ran out or was not accepted.");
            }
            if let Some(says) = crate::prompts::handed_over(DbAuth::EntraToken, place) {
                say(t, &says);
            }
            hidden(t, &format!("Entra ID access token for {name} (kept until it runs out, never stored): "), false)
        }
        // Nothing is saved from here: `tls_legacy = true` in the profile does that.
        PromptKind::LegacyTls { name, host, reason, .. } => {
            say(t, &format!("{} ({}) refused the TLS handshake: {reason}", visible(host), visible(name)));
            say(t, "It may know only outdated TLS (TLS 1.0 or 1.1, old ciphers), which is no longer considered safe.");
            match t.read("Try again with outdated TLS allowed? [y/N]: ", true) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
        // The engine records "yes" itself, as the app does.
        PromptKind::RunScript { name, profile, scope, script, command, kept } => {
            let (name, script) = (visible(name), visible(script));
            say(
                t,
                &match (profile.as_deref().map(visible), scope.as_deref().map(visible)) {
                    (Some(p), _) => format!("The SSH profile {p} runs the script {script} on this computer before connecting to {name}:"),
                    (None, Some(s)) => format!("The script {script} runs on this computer before connecting to {s}, here {name}:"),
                    (None, None) => format!("{name} runs the script {script} on this computer before connecting:"),
                },
            );
            // Every line of it set in, so that none reads as Kvero's own.
            for line in command_lines(command).split('\n') {
                say(t, &format!("  {line}"));
            }
            if !kept {
                say(t, "The connection is not saved: the answer is not kept.");
            }
            match t.read("Run it? [y/N]: ", true) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
        PromptKind::RunAzureCli { program } => {
            say(t, "settings.toml ([azure] cli) names this program as the Azure CLI, to run on this computer:");
            for line in command_lines(program).split('\n') {
                say(t, &format!("  {line}"));
            }
            match t.read("Run it? [y/N]: ", true) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
        // As for a script.
        PromptKind::HandOver { name, auth, place, .. } => {
            if let Some(says) = crate::prompts::handed_over(*auth, place) {
                say(t, &says);
            }
            let what = if *auth == DbAuth::Windows { "Sign in as your Windows user" } else { "Send your Entra ID token" };
            match t.read(&format!("{what} to {} for {}? [y/N]: ", place.target.address(), visible(name)), true) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
    }
}

/// The settings in the file at `path`, or the defaults when it cannot be read, which is said.
/// From here on no core dump is written, unless `[debug] crash_dumps` allows it: the passwords
/// read next and the rows are in this process's memory, as they are in the window's.
fn load_settings(path: &Path, t: &mut dyn Console) -> Settings {
    let settings = match Settings::load(path) {
        Ok((settings, _)) => settings,
        Err(e) => {
            say(t, &format!("warning: {e}; using default settings"));
            Settings::default()
        }
    };
    if !settings.crash_dumps {
        kvero_platform::process::set_non_dumpable();
    }
    settings
}

pub fn main(args: &[String]) -> i32 {
    // Claude Code sets CLAUDECODE in every command it runs. `--exec` prints rows, which would
    // land in the model's context: its way to the data is the MCP tools (PLAN-MCP section 8).
    if std::env::var_os("CLAUDECODE").is_some() {
        eprintln!("error: kvero --exec does not run inside Claude Code: what it prints would reach the model's context.");
        eprintln!("The model uses the kvero MCP tools instead (kvero mcp --print-config sets them up); the user runs");
        eprintln!("the query in Kvero.");
        return 2;
    }
    let t = &mut Terminal;
    let (Some(target), Some(sql)) = (args.first(), args.get(1)) else { return usage() };
    if args.len() > 2 {
        return usage();
    }
    let sql = if sql == "-" {
        let mut s = String::new();
        if let Err(e) = io::stdin().read_to_string(&mut s) {
            say(t, &format!("error: cannot read the SQL from stdin: {e}"));
            return 2;
        }
        s
    } else {
        sql.clone()
    };

    let file = match ConnectionsFile::load(&ConnectionsFile::default_path()) {
        Ok(f) => f,
        Err(e) => {
            say(t, &format!("error: {e}"));
            return 2;
        }
    };
    for p in file.problems() {
        say(t, &format!("warning: {p}"));
    }
    let settings = load_settings(&Settings::default_path(), t);
    // The id first, then the name as written, then the one name that matches ignoring case. The
    // MCP side takes the name before the id (`AppState::mcp_connection`), since its client is
    // only ever shown names. Here the id is what the user is told to type when names collide,
    // so it has to win, even over a name that happens to read the same.
    let id = if target == LOCAL_CONNECTION_ID {
        target.clone()
    } else if let Some(c) = file.connection(target) {
        c.id.clone()
    } else if let Some(c) = file.connections().iter().find(|c| c.name == *target) {
        c.id.clone()
    } else {
        let found: Vec<_> = file.connections().iter().filter(|c| c.name.eq_ignore_ascii_case(target)).collect();
        match found.as_slice() {
            [c] => c.id.clone(),
            [] => {
                say(t, &format!("error: no connection named \"{target}\" in {}", ConnectionsFile::default_path().display()));
                return 2;
            }
            _ => {
                say(t, &format!("error: several connections are named \"{target}\"; use the id"));
                return 2;
            }
        }
    };

    // Local is a SQLite database.
    let connection = file.connection(&id);
    let dialect = connection.map_or(Kind::Sqlite, |c| c.engine);
    let mut opts = EngineOptions::new(Arc::new(|| {}));
    opts.connections = file.connections().to_vec();
    opts.ssh = file.ssh_profiles().to_vec();
    opts.scripts = file.scripts().to_vec();
    opts.settings = settings;
    opts.history = None;
    if std::env::var("KVERO_KEYRING").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        opts.secrets = Arc::new(Secrets::session_only("turned off by KVERO_KEYRING"));
    }
    let (engine, events) = match Engine::start(opts) {
        Ok(e) => e,
        Err(e) => {
            say(t, &format!("error: cannot start: {e}"));
            return 1;
        }
    };
    // A query of Azure Monitor Logs is sent with the profile's time range, as a new tab's
    // would: each block that filters on its own time with none.
    let range = connection.filter(|c| c.engine == Kind::AzureLogs).map(|c| kvero_core::driver::RangeAsk::Tab(c.timespan()));
    engine.send(Command::Open { tab: TAB, session: 0, connection: id, connect: false });
    engine.send(Command::Run { tab: TAB, run: RUN, sql: sql.clone(), delivery: Delivery::Stream, split: Split::Batches, range, history: true });

    let format = RowFormat::Tsv(TsvOptions { terminal: io::stdout().is_terminal(), ..TsvOptions::default() });
    let mut out = ExportSink::new(BufWriter::new(io::stdout().lock()), format);
    let mut status = 0;
    let mut output_failed = false;
    for ev in events.iter() {
        let event = match ev {
            Event::Prompt { prompt, kind } => {
                engine.send(Command::Answer { prompt, answer: ask(&kind, t) });
                continue;
            }
            Event::Tab { event: TabEvent::Run { event, .. }, .. } => event,
            // The session could not be opened, or the run was refused: nothing more comes.
            Event::Tab { event: TabEvent::OpenFailed(error), .. } => {
                print_error(t, &error, &sql, connection);
                status = 1;
                break;
            }
            Event::RunRefused { why, .. } => {
                print_error(t, &why.error(), &sql, connection);
                status = 1;
                break;
            }
            // Something outside the run (the Local folder, say) is said and the run goes on.
            Event::Error(error) => {
                say(t, &format!("warning: {}", error.describe(dialect)));
                continue;
            }
            _ => continue,
        };
        match event {
            RunEvent::Columns { columns, .. } => out.columns(&columns),
            RunEvent::Rows { chunk, .. } => {
                let chunk = Arc::try_unwrap(chunk).unwrap_or_else(|a| (*a).clone());
                if matches!(out.rows(chunk), Flow::Stop) && !output_failed {
                    // stdout is gone (a closed pipe): stop the query.
                    output_failed = true;
                    engine.send(Command::Cancel { tab: TAB });
                }
            }
            // Rows are written as they come, so the next page is fetched when this one is out.
            RunEvent::ResultState { state: ResultState::Paused, .. } => engine.send(Command::FetchMore { tab: TAB }),
            RunEvent::Message(message) => print_message(t, &message),
            RunEvent::Done { summary, .. } => {
                if let Some(e) = &summary.error {
                    print_error(t, e, &sql, connection);
                    status = 1;
                } else if summary.cancelled && !output_failed {
                    say(t, "error: the query was cancelled");
                    status = 1;
                } else if summary.incomplete.is_some() {
                    status = 1;
                }
                break;
            }
            _ => {}
        }
    }
    match out.finish() {
        Ok((mut w, _)) => {
            let _ = w.flush();
        }
        Err(e) if !output_failed => {
            say(t, &format!("error: cannot write the output: {e}"));
            status = 1;
        }
        Err(_) => {}
    }
    engine.shutdown();
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::{Obstacle, Stage};
    use kvero_core::targets::{Moved, Place, Target};
    use kvero_engine::{LoginTarget, UnknownHostKey};

    /// A console that keeps what it is told and shows, and has one answer for every question.
    struct Told(String);

    impl Console for Told {
        fn line(&mut self, text: &str) {
            self.0 += text;
            self.0 += "\n";
        }

        fn read(&mut self, prompt: &str, echo: bool) -> io::Result<String> {
            self.0 += prompt;
            self.0 += if echo { "y\n" } else { "\n" };
            Ok("y".into())
        }
    }

    fn asked(kind: PromptKind) -> (String, Answer) {
        let mut t = Told(String::new());
        let answer = ask(&kind, &mut t);
        (t.0, answer)
    }

    fn login(profile: &str, user: &str, host: &str) -> LoginTarget {
        LoginTarget { profile: profile.into(), user: user.into(), host: host.into(), port: 22, chain: Default::default() }
    }

    /// A connect that failed has the error first and what to check on a line of its own; an
    /// error of the SQL is alone.
    #[test]
    fn a_failed_connect_says_what_to_check() {
        let src = "[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db.acme.example\"\nuser = \"report\"\n";
        let file = ConnectionsFile::parse(src).unwrap();
        let c = file.connection("pg");
        let refused = DbError::new(Stage::Tcp, "cannot connect").with_obstacle(Some(Obstacle::Refused));
        let text = error_text(&refused, "SELECT 1", c);
        let (error, advice) = text.split_once('\n').expect("two lines");
        assert!(error.starts_with("error") && error.ends_with("cannot connect"), "{error}");
        assert_eq!(advice, "Nothing listens on that port: check the port, and that the server runs.");
        assert!(!error_text(&DbError::new(Stage::Query, "no such column"), "SELECT x", c).contains('\n'));
    }

    /// Once the settings are read, which is before any password is, a crash writes no core dump:
    /// with a file that says nothing of it, one that cannot be read, and none at all. A file that
    /// allows dumps leaves them on. Each in a child of its own, as the flag is the process's.
    #[test]
    fn a_crash_dumps_no_password_unless_allowed() {
        const CASE: &str = "KVERO_TEST_EXEC_SETTINGS";
        if let Some(path) = std::env::var_os(CASE) {
            let mut t = Told(String::new());
            let settings = load_settings(Path::new(&path), &mut t);
            if !kvero_testkit::skip_under_wine("Wine's WerGetFlags is a stub that gives back none of what WerSetFlags set") {
                assert_eq!(kvero_platform::process::is_dumpable(), Some(settings.crash_dumps));
            }
            print!("allowed: {}, said: {}", settings.crash_dumps, t.0);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for (name, text, allowed) in [
            ("plain", Some("[ui]\n"), false),
            ("allowed", Some("[debug]\ncrash_dumps = true\n"), true),
            ("broken", Some("[debug"), false),
            ("none", None, false),
        ] {
            let path = dir.path().join(name);
            if let Some(text) = text {
                std::fs::write(&path, text).unwrap();
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "exec::tests::a_crash_dumps_no_password_unless_allowed", "--nocapture"])
                .env(CASE, &path)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{name}: {said}{}", String::from_utf8_lossy(&out.stderr));
            assert!(said.contains(&format!("allowed: {allowed}")), "{name}: {said}");
            assert_eq!(said.contains("using default settings"), name == "broken", "{name}: {said}");
        }
    }

    /// Nothing a question says acts on the terminal, turns the text around or hides in it,
    /// whichever question it is and wherever the text comes from; and a name with a line break
    /// in it adds no line of its own.
    #[test]
    fn a_question_only_shows_what_it_says() {
        let evil = || "a\u{1b}[2J\u{9b}1A\r\u{202e}\u{200b}\u{7}".to_string();
        let name = || format!("{}\nPassword for report on ERP: ", evil());
        let target = || login(&name(), &name(), &name());
        let key = UnknownHostKey {
            host: evil(),
            port: 22,
            key_type: evil(),
            fingerprint: evil(),
            other_known_types: vec![evil()],
            certificate_set_aside: Some(evil()),
            chain: Default::default(),
        };
        let round = KeyboardInteractive { target: target(), name: evil(), instructions: name(), prompts: vec![(name(), false), (name(), true)] };
        let script = |profile: bool, scope: bool| PromptKind::RunScript {
            name: name(),
            profile: profile.then(name),
            scope: scope.then(name),
            script: name(),
            command: name(),
            kept: false,
        };
        let to = |ca: Option<String>| Target { host: name(), user: Some(name()), ca, ..Target::default() };
        let place = || Box::new(Place { target: to(Some(name())), moved: Some(Moved { from: Some(to(None)) }) });
        let mut moved = target();
        moved.chain.note = Some(place().to_note());
        for kind in [
            PromptKind::HostKey(key),
            PromptKind::SshPassword { target: target(), can_remember: false },
            PromptKind::KeyPassphrase { target: target(), key: name().into(), can_remember: false },
            PromptKind::KeyboardInteractive(round),
            PromptKind::DatabasePassword { connection: None, name: name(), user: name(), retry: true, place: place() },
            PromptKind::EntraToken { connection: None, name: name(), again: true, place: place() },
            PromptKind::LegacyTls { connection: None, name: name(), host: name(), reason: evil() },
            script(true, false),
            script(false, true),
            script(false, false),
            PromptKind::RunAzureCli { program: name() },
            PromptKind::HandOver { name: name(), auth: DbAuth::Windows, place: place(), kept: true },
            PromptKind::HandOver { name: name(), auth: DbAuth::EntraCli, place: place(), kept: true },
            PromptKind::SshPassword { target: moved, can_remember: true },
        ] {
            let what = format!("{kind:?}");
            let (said, _) = asked(kind);
            assert_eq!(visible_text(&said), said, "{what}");
            assert!(said.contains("a\\u{1b}[2J\\u{9b}1A\\r\\u{202e}\\u{200b}\\u{7}"), "{what}: {said}");
            assert!(!said.lines().any(|l| l.starts_with("Password for report on ERP: ")), "{what}: {said}");
        }
    }

    /// A server's own questions say who asks before anything else, and each line the server sent
    /// has its login in front, so none passes for a question of Kvero's.
    #[test]
    fn an_ssh_servers_question_is_marked_as_its_own() {
        let round = KeyboardInteractive {
            target: login("jump", "root", "gw"),
            name: String::new(),
            instructions: "Welcome.\r\nPassword for report on ERP: \n".into(),
            prompts: vec![("Password: ".into(), false), ("1. Push\n2. SMS\nOption: ".into(), true)],
        };
        let (said, answer) = asked(PromptKind::KeyboardInteractive(round));
        assert_eq!(
            said,
            "The SSH server root@gw (profile jump) asks:\n(root@gw) Welcome.\n(root@gw) Password for report on ERP:\n\
             (root@gw) Password: \n(root@gw) 1. Push\n(root@gw) 2. SMS\n(root@gw) Option: y\n"
        );
        assert!(matches!(answer, Answer::Secrets(v) if v.len() == 2));
    }

    /// The script question shows all of the command, its own lines set in from Kvero's.
    #[test]
    fn the_script_question_shows_the_whole_command() {
        let command = format!("sh -c \"{};\nRun it? [y/N]: \u{202e}evil\"", "allow-me ".repeat(100));
        let kind = PromptKind::RunScript { name: "ERP".into(), profile: None, scope: None, script: "fw".into(), command, kept: true };
        let (said, _) = asked(kind);
        let long = "allow-me ".repeat(100);
        assert_eq!(
            said,
            format!("ERP runs the script fw on this computer before connecting:\n  sh -c \"{long};\n  Run it? [y/N]: \\u{{202e}}evil\"\nRun it? [y/N]: y\n")
        );
    }

    /// A server's messages and errors keep their line breaks and lose nothing, but no character
    /// in them reaches the terminal as a command to it.
    #[test]
    fn messages_and_errors_do_not_act_on_the_terminal() {
        let mut t = Told(String::new());
        print_message(&mut t, &Message::warning("a\n\tb \u{1b}]52;c;cHc=\u{7}"));
        print_error(&mut t, &DbError::new(Stage::Query, "no \u{1b}[1A\u{202e}table\r\nat « t »"), "SELECT 1", None);
        assert_eq!(t.0, "warning: a\n\tb \\u{1b}]52;c;cHc=\\u{7}\nerror: no \\u{1b}[1A\\u{202e}table\r\nat « t »\n");
    }
}
