//! Problems in the configuration files, shown in the window: the notice names the first, and
//! every one is a line of the Messages pane, to be read after the notice has gone.

use std::time::Instant;

use kvero_core::driver::MessageLevel;

use super::AppState;
use crate::problems::FileProblems;
use crate::results::MessageLine;

/// The configuration files' problems, and where they were said.
#[derive(Default)]
pub(super) struct Problems {
    /// Each file's, as it was last read: a file read again with the same ones is not said.
    files: Vec<FileProblems>,
    /// Lines no tab could show yet (only a Query Store's page was open): the next tab opened
    /// has them.
    waiting: Vec<MessageLine>,
}

impl Problems {
    /// The lines the next tab opened shows first.
    pub(super) fn take_waiting(&mut self) -> Vec<MessageLine> {
        std::mem::take(&mut self.waiting)
    }
}

impl AppState {
    /// The configuration files' problems as last read, for the terminal.
    pub fn problems(&self) -> &[FileProblems] {
        &self.problems.files
    }

    /// `connections.toml`'s, from its last reading.
    pub(super) fn connection_problems(&self) -> FileProblems {
        const FILE: &str = "connections.toml";
        match &self.conns.load_error {
            Some(why) => FileProblems::unreadable(FILE, why, None),
            None => FileProblems::found(FILE, self.conns.file.problems()),
        }
    }

    /// Says what is wrong in the files just read, but for one that was read with the
    /// problems it had before. The first goes into the notice, which a tab's Messages goes on from: there
    /// each has a line, after the notice this one takes the place of. Whether there was anything
    /// to say.
    pub fn tell_problems(&mut self, files: Vec<FileProblems>, now: Instant) -> bool {
        let mut lines = Vec::new();
        for f in files {
            let known = self.problems.files.iter().position(|k| k.file == f.file);
            // A file that still cannot be read is said again: it was just edited, to no avail.
            if !f.unreadable && known.is_some_and(|k| self.problems.files[k] == f) {
                continue;
            }
            let level = if f.unreadable { MessageLevel::Error } else { MessageLevel::Warning };
            lines.extend(f.lines.iter().map(|l| (level, l.clone())));
            match known {
                Some(k) => self.problems.files[k] = f,
                None => self.problems.files.push(f),
            }
        }
        let Some((_, first)) = lines.first() else { return false };
        let notice = match lines.len() - 1 {
            0 => first.clone(),
            more => format!("{first} ({more} more in Messages)"),
        };
        if let Some(n) = self.notice.take().filter(|n| n.until > now) {
            lines.insert(0, (if n.error { MessageLevel::Warning } else { MessageLevel::Info }, n.text));
        }
        self.note(notice, true, now);
        let lines = lines.into_iter().map(|(level, l)| MessageLine::new(level, l));
        // The user's tab that shows, else the first of them: an MCP client's tab is about its
        // requests, and a Query Store's page has no messages.
        let takes = |t: &crate::tab::QueryTab| !t.is_mcp() && t.page().is_none();
        let active = self.tabs.active();
        let tab = if takes(active) { Some(active.id()) } else { self.tabs.iter().find(|t| takes(t)).map(|t| t.id()) };
        match tab.and_then(|t| self.tabs.get_mut(t)) {
            Some(t) => t.notes(lines),
            None => self.problems.waiting.extend(lines),
        }
        true
    }
}
