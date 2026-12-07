//! The scripts before connecting as the app sees them (PLAN-CONNECT-SCRIPT sections 3 and 6):
//! the last run of each, kept for "Show last output"; "Run now" from the sidebar, whose end the
//! status bar says; and the connection test's step, told how long its scripts took.
//!
//! A script's output can hold a token (`az` prints them) or a customer's address. It is kept in
//! memory only and shown on the screen only: never in the log, the session file, a
//! notification or an MCP answer.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use kvero_core::driver::ScriptOutput;
use kvero_engine::{Command, ScriptEvent, ScriptReason};
use kvero_ui::metrics::PANEL_WIDE;
use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::{ButtonKind, Host};

use super::{AppState, Modal};
use crate::fmt::duration;

/// How many of the last lines of a script's output the app shows.
pub const OUTPUT_LINES: usize = 40;

/// How a script's last run ended.
struct LastRun {
    reason: ScriptReason,
    took: Duration,
    result: Result<(), String>,
    output: ScriptOutput,
}

/// What the app keeps of the scripts' runs in this run of the app.
#[derive(Default)]
pub(super) struct ScriptRuns {
    /// The last run of each script that ended, by its name.
    last: HashMap<String, LastRun>,
    /// The scripts the user asked to run now whose run has not ended: the status bar says how it
    /// ended.
    asked: HashSet<String>,
}

impl ScriptRuns {
    /// Whether a run of `script` ended in this run of the app, so it has an output to show.
    pub(super) fn ran(&self, script: &str) -> bool {
        self.last.contains_key(script)
    }
}

impl AppState {
    /// A run of a script started, ended, stopped or was refused. One that ended is kept as the
    /// script's last run, and a connection test under way that waited for it counts its time;
    /// one the user asked for is said however it went. A run stopped before its end leaves the
    /// last run as it was: it has no output of its own.
    pub(super) fn script_event(&mut self, e: &ScriptEvent, now: Instant) -> bool {
        match e {
            ScriptEvent::Started { .. } => false,
            ScriptEvent::Ended { script, reason, took, result, output } => {
                for m in &mut self.modals {
                    if let Modal::Conn(f) = m
                        && let Some(t) = &mut f.test
                    {
                        t.script_ended(script, *reason, *took);
                        f.update_notes();
                    }
                }
                if self.scripts.asked.remove(script) {
                    match result {
                        Ok(()) => self.note(format!("Script {script} ran in {}", duration(*took)), false, now),
                        Err(why) => self.note(format!("Script {script}: {why}"), true, now),
                    }
                }
                self.scripts.last.insert(script.clone(), LastRun { reason: *reason, took: *took, result: result.clone(), output: output.clone() });
                true
            }
            ScriptEvent::Stopped { script, .. } => {
                if self.scripts.asked.remove(script) {
                    self.note(format!("Script {script} was stopped before it ended"), true, now);
                }
                true
            }
            ScriptEvent::Refused { script, error } => {
                self.scripts.asked.remove(script);
                self.note(error.to_string(), true, now);
                true
            }
        }
    }

    /// Runs `script`, one of those a connect of `connection` runs, now ("Run now").
    pub(super) fn run_script_now(&mut self, connection: &str, script: &str, now: Instant) {
        self.scripts.asked.insert(script.to_string());
        self.send(Command::RunScript { connection: connection.to_string(), script: script.to_string() });
        self.note(format!("Running script {script}…"), false, now);
    }

    /// Shows how `script`'s last run ended and the last lines of its output.
    pub(super) fn show_script_output(&mut self, host: &mut dyn Host, script: &str) {
        let Some(last) = self.scripts.last.get(script) else { return };
        let mut form = Form::new();
        form.add_button("Close", ButtonKind::Normal, ());
        let d = output_dialog(script, last, form);
        self.push_modal(host, Modal::Info(Box::new(d)));
    }
}

/// The dialog of "Show last output": why the run was, how it ended and after how long, then the
/// output's last lines.
fn output_dialog(script: &str, last: &LastRun, form: Form<()>) -> FormDialog<()> {
    let why = match last.reason {
        ScriptReason::First => "before the first connect",
        ScriptReason::Always => "before a connect",
        ScriptReason::Retry => "again after a connect failed",
        ScriptReason::Test => "for a connection test",
        ScriptReason::Manual => "because you asked",
    };
    let ended = match &last.result {
        Ok(()) => format!("It ran {why} and ended well after {}.", duration(last.took)),
        Err(e) => format!("It ran {why}, and failed: {e}."),
    };
    let mut blocks = vec![Block::Text(ended)];
    if last.output.is_empty() {
        blocks.push(Block::Text("It printed nothing.".to_string()));
    } else {
        let shown = last.output.last_lines(OUTPUT_LINES);
        let all = shown.len() == last.output.text().trim_end().len();
        blocks.push(Block::Text(if all { "What it printed:".to_string() } else { format!("The last {OUTPUT_LINES} lines it printed:") }));
        blocks.push(Block::Listing(shown.to_string()));
    }
    let mut d = FormDialog::message("Last output", Body::new(blocks), form);
    d.subtitle = script.to_string();
    d.width = PANEL_WIDE;
    d
}
