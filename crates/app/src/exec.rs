//! The headless mode: `kvero --exec <connection name or id> <sql>`.
//!
//! Runs the SQL (or standard input for `-`) through the engine like a query tab would, prints the
//! result sets as TSV on stdout (a blank line between sets, `NULL` for NULL, backslash escapes),
//! and messages and errors on stderr. Exit status: 0 when everything ran, 1 when the server or
//! the connection failed, 2 for a usage or configuration problem.
//!
//! Passwords come from the keyring, or are asked on the terminal; without a terminal a missing
//! password fails the run. `KVERO_KEYRING=off` keeps the keyring out of it (scripts, tests).
//!
//! It refuses to run inside Claude Code (`CLAUDECODE` set), whose commands' output goes into
//! the model's context.

use std::io::{self, BufWriter, Read, Write};
use std::sync::Arc;

use kvero_core::config::{Connection, ConnectionsFile, DbAuth, Settings};
use kvero_core::driver::{DbError, Engine as Kind, Flow, MessageLevel, Sink};
use kvero_core::export::{ExportSink, RowFormat, TsvOptions};
use kvero_core::result::ResultState;
use kvero_core::secrets::{Secret, Secrets};
use kvero_engine::{Answer, Command, Delivery, Engine, EngineOptions, Event, HostKeyDecision, LOCAL_CONNECTION_ID, PromptKind, RunEvent, Split, TabEvent};
use kvero_platform::terminal;

use crate::tab::ErrorPlace;

const TAB: u64 = 1;
/// The one run `--exec` sends.
const RUN: u64 = 1;

fn usage() -> i32 {
    eprintln!("usage: kvero --exec <connection name or id> <sql | ->");
    2
}

/// An error as the GUI's Messages pane has it: where, then what, in the server's terms, and
/// after a connect that failed what to check.
fn print_error(e: &DbError, sql: &str, c: Option<&Connection>) {
    eprintln!("{}", error_text(e, sql, c));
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

fn hidden(prompt: &str, remember: bool) -> Answer {
    match terminal::read_hidden(prompt) {
        Ok(s) => Answer::Secret { secret: Secret::new(s), remember },
        Err(_) => Answer::Cancel,
    }
}

/// Answers a prompt on the terminal; without one every question is declined.
fn ask(kind: &PromptKind) -> Answer {
    match kind {
        PromptKind::HostKey(k) => {
            eprintln!("The SSH host {}:{} is not known. Its {} key has the fingerprint\n  {}", k.host, k.port, k.key_type, k.fingerprint);
            if let Some(why) = &k.certificate_set_aside {
                eprintln!("{}", crate::prompts::host_certificate_line(why));
            }
            if !k.other_known_types.is_empty() {
                eprintln!("Other key types on record for it: {}", k.other_known_types.join(", "));
            }
            match terminal::read_line("Trust it? [y]es and save / [o]nce / [N]o: ") {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::HostKey(HostKeyDecision::AcceptAndSave),
                Ok(a) if a.eq_ignore_ascii_case("o") || a.eq_ignore_ascii_case("once") => Answer::HostKey(HostKeyDecision::AcceptOnce),
                _ => Answer::HostKey(HostKeyDecision::Reject),
            }
        }
        PromptKind::SshPassword { target: t, .. } => {
            if let Some(moved) = kvero_engine::ssh_place(t).and_then(|p| p.moved_text("saved SSH password")) {
                eprintln!("{moved}");
            }
            hidden(&format!("SSH password for {}@{} (profile {}): ", t.user, t.host, t.profile), false)
        }
        PromptKind::KeyPassphrase { target, key, .. } => hidden(&format!("Passphrase for {} (profile {}): ", key.display(), target.profile), false),
        PromptKind::KeyboardInteractive(round) => {
            if !round.instructions.is_empty() {
                eprintln!("{}", round.instructions);
            }
            let mut answers = Vec::new();
            for (prompt, echo) in &round.prompts {
                let r = if *echo { terminal::read_line(prompt) } else { terminal::read_hidden(prompt) };
                match r {
                    Ok(a) => answers.push(Secret::new(a)),
                    Err(_) => return Answer::Cancel,
                }
            }
            Answer::Secrets(answers)
        }
        PromptKind::DatabasePassword { name, user, retry, place, .. } => {
            if *retry {
                eprintln!("The password was not accepted.");
            }
            if let Some(moved) = place.moved_text("saved password") {
                eprintln!("{moved}");
            }
            hidden(&format!("Password for {user} on {name} ({}): ", place.target.address()), false)
        }
        PromptKind::EntraToken { name, again, place, .. } => {
            if *again {
                eprintln!("The token pasted before ran out or was not accepted.");
            }
            if let Some(says) = crate::prompts::handed_over(DbAuth::EntraToken, place) {
                eprintln!("{says}");
            }
            hidden(&format!("Entra ID access token for {name} (kept until it runs out, never stored): "), false)
        }
        // Nothing is saved from here: `tls_legacy = true` in the profile does that.
        PromptKind::LegacyTls { name, host, reason, .. } => {
            eprintln!("{host} ({name}) refused the TLS handshake: {reason}");
            eprintln!("It may know only outdated TLS (TLS 1.0 or 1.1, old ciphers), which is no longer considered safe.");
            match terminal::read_line("Try again with outdated TLS allowed? [y/N]: ") {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
        // The engine records "yes" itself, as the app does.
        PromptKind::RunScript { name, profile, scope, script, command, kept } => {
            match (profile, scope) {
                (Some(p), _) => eprintln!("The SSH profile {p} runs the script {script} on this computer before connecting to {name}:"),
                (None, Some(s)) => eprintln!("The script {script} runs on this computer before connecting to {s}, here {name}:"),
                (None, None) => eprintln!("{name} runs the script {script} on this computer before connecting:"),
            }
            eprintln!("  {command}");
            if !kept {
                eprintln!("The connection is not saved: the answer is not kept.");
            }
            match terminal::read_line("Run it? [y/N]: ") {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
        // As for a script.
        PromptKind::HandOver { name, auth, place, .. } => {
            if let Some(says) = crate::prompts::handed_over(*auth, place) {
                eprintln!("{says}");
            }
            let what = if *auth == DbAuth::Windows { "Sign in as your Windows user" } else { "Send your Entra ID token" };
            match terminal::read_line(&format!("{what} to {} for {name}? [y/N]: ", place.target.address())) {
                Ok(a) if a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes") => Answer::Allow { remember: false },
                _ => Answer::Cancel,
            }
        }
    }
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
    let (Some(target), Some(sql)) = (args.first(), args.get(1)) else { return usage() };
    if args.len() > 2 {
        return usage();
    }
    let sql = if sql == "-" {
        let mut s = String::new();
        if let Err(e) = io::stdin().read_to_string(&mut s) {
            eprintln!("error: cannot read the SQL from stdin: {e}");
            return 2;
        }
        s
    } else {
        sql.clone()
    };

    let file = match ConnectionsFile::load(&ConnectionsFile::default_path()) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    for p in file.problems() {
        eprintln!("warning: {p}");
    }
    let settings = match Settings::load(&Settings::default_path()) {
        Ok((settings, _)) => settings,
        Err(e) => {
            eprintln!("warning: {e}; using default settings");
            Settings::default()
        }
    };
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
                eprintln!("error: no connection named \"{target}\" in {}", ConnectionsFile::default_path().display());
                return 2;
            }
            _ => {
                eprintln!("error: several connections are named \"{target}\"; use the id");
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
            eprintln!("error: cannot start: {e}");
            return 1;
        }
    };
    // A query of Azure Monitor Logs is sent with the profile's time range, as a new tab's
    // would: each block that filters on its own time with none.
    let range = connection.filter(|c| c.engine == Kind::AzureLogs).map(|c| kvero_core::driver::RangeAsk::Tab(c.timespan()));
    engine.send(Command::Open { tab: TAB, session: 0, connection: id, connect: false });
    engine.send(Command::Run { tab: TAB, run: RUN, sql: sql.clone(), delivery: Delivery::Stream, split: Split::Batches, range, history: true });

    let mut out = ExportSink::new(BufWriter::new(io::stdout().lock()), RowFormat::Tsv(TsvOptions::default()));
    let mut status = 0;
    let mut output_failed = false;
    for ev in events.iter() {
        let event = match ev {
            Event::Prompt { prompt, kind } => {
                engine.send(Command::Answer { prompt, answer: ask(&kind) });
                continue;
            }
            Event::Tab { event: TabEvent::Run { event, .. }, .. } => event,
            // The session could not be opened, or the run was refused: nothing more comes.
            Event::Tab { event: TabEvent::OpenFailed(error), .. } => {
                print_error(&error, &sql, connection);
                status = 1;
                break;
            }
            Event::RunRefused { why, .. } => {
                print_error(&why.error(), &sql, connection);
                status = 1;
                break;
            }
            // Something outside the run (the Local folder, say) is said and the run goes on.
            Event::Error(error) => {
                eprintln!("warning: {}", error.describe(dialect));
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
            RunEvent::Message(message) => {
                let prefix = match message.level {
                    MessageLevel::Info => "",
                    MessageLevel::Warning => "warning: ",
                    MessageLevel::Error => "error: ",
                };
                eprintln!("{prefix}{}", message.text);
            }
            RunEvent::Done { summary, .. } => {
                if let Some(e) = &summary.error {
                    print_error(e, &sql, connection);
                    status = 1;
                } else if summary.cancelled && !output_failed {
                    eprintln!("error: the query was cancelled");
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
            eprintln!("error: cannot write the output: {e}");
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
}
