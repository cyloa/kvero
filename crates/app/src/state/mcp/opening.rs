//! The question about a `connections.toml` that was changed outside Kvero and would let an MCP
//! client do more: a higher level, or no production mark any more. The connections are held to
//! what the user agreed to meanwhile (`connections::held`), so nothing hangs on when it is
//! answered: it waits until no other dialog or menu is open.

use std::time::Instant;

use kvero_ui::widgets::dialog::{Block, Body};
use kvero_ui::widgets::{ButtonKind, Host};

use super::ARM_DELAY;
use crate::state::modal::confirmation_of;
use crate::state::{AppState, Choice, Confirm, Modal};

/// How many connections the question names, scrolling where they do not fit; it counts the rest.
const NAMED: usize = 50;

impl AppState {
    /// Asks about what `connections.toml` opens, once for each state of the file. A question
    /// still open about the file as it was before is taken back: its answer would count for
    /// what it does not name. Whether anything changed on the screen.
    pub(in crate::state) fn ask_about_opening(&mut self, host: &mut dyn Host, now: Instant) -> bool {
        let lines = self.conns.held_back();
        let state = self.conns.opening_state().to_string();
        let open = self.modals.iter().position(|m| matches!(m, Modal::Confirm { what: Confirm::OpenToMcp { .. }, .. }));
        if let Some(at) = open {
            let current = lines.is_some() && matches!(&self.modals[at], Modal::Confirm { what: Confirm::OpenToMcp { state: s }, .. } if *s == state);
            if current {
                return false;
            }
            self.remove_modal(host, at);
        }
        let (Some(mut lines), true) = (lines, self.modals.is_empty() && self.menu.is_none()) else { return open.is_some() };
        let rest = lines.len().saturating_sub(NAMED);
        lines.truncate(NAMED);
        if rest > 0 {
            lines.push(format!("and {rest} more"));
        }
        let buttons = [("Keep as before", ButtonKind::Primary, Choice::Cancel), ("Allow", ButtonKind::Normal, Choice::Go)];
        let mut dialog = confirmation_of("Let MCP clients do more?", "", &buttons, 0);
        let mut body = vec![Block::Text("connections.toml was changed outside Kvero, and would now let an MCP client do more:".into())];
        // One block for each, as each may take several lines.
        body.extend(lines.into_iter().map(Block::Text));
        body.push(Block::Text(
            "Until you allow it, the settings from before hold. If you did not make this change, keep them: an MCP client that can write your files may have made it."
                .into(),
        ));
        dialog.body = Body::new(body);
        // It may come up as the window gets the focus: a key or click on its way answers
        // nothing.
        dialog.form.set_waits(0);
        dialog.form.set_waits(1);
        dialog.form.arm(now + ARM_DELAY);
        self.ask(host, dialog, Confirm::OpenToMcp { state });
        true
    }

    /// "Allow": all that the question named holds from now on.
    pub(in crate::state) fn opening_allowed(&mut self, host: &mut dyn Host, now: Instant) {
        self.conns.agree_to_file();
        let reconnect = self.config_changed(host, now);
        self.note(format!("MCP clients may do what connections.toml says now{}", reconnect.unwrap_or_default()), false, now);
    }

    /// "Keep as before", or the question was closed.
    pub(in crate::state) fn opening_declined(&mut self, now: Instant) {
        self.conns.decline_file();
        self.note("Kept as before for MCP clients. Save MCP in a connection's form to let them do more", false, now);
    }
}
