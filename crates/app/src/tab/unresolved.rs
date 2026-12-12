//! A KQL semantic error, which names no place (PLAN-APPINSIGHTS section 6, "Errors in place"):
//! the name it quotes is marked in the editor where it stands in the block that ran, the
//! messages say where that is and what may have been meant, and a block written in App
//! Insights' other naming can be rewritten in the target's names, in one edit Ctrl+Z undoes.
//! What the name may have been meant as needs the schema, which the state reads
//! ([`QueryTab::explain_unresolved`]); the tab keeps where things are.

use std::ops::Range;

use kvero_core::config::AzureTargetKind;
use kvero_core::driver::{DbError, Language, MessageLevel, SqlPosition};
use kvero_core::kql::classic::Naming;
use kvero_core::kql::unresolved::{Help, Hint, unresolved};

use super::{QueryTab, TabKind, error_message};
use crate::results::MessageLine;

/// A semantic error of the tab's last run that names no place but quotes a name.
pub(super) struct Unresolved {
    error: DbError,
    /// The block that ran, by its bytes in the run's text.
    block: Range<usize>,
    /// Its message in the messages pane; the hint, once there is one, comes right after it.
    line: usize,
    hinted: bool,
    rewrite: Option<Rewrite>,
    /// Levels of the schema were asked for to say more ([`QueryTab::waits_to_explain`]).
    waiting: bool,
}

/// The block that ran, written in this target's names.
struct Rewrite {
    /// The bytes of the editor's text it replaces, while the text is `version`.
    range: Range<usize>,
    version: u64,
    text: String,
    naming: Naming,
}

/// What [`QueryTab::rewrite_names`] did, for the status bar.
pub enum Rewritten {
    /// Into `.0`'s names.
    Done(Naming),
    /// The text changed since the run, or there is nothing to rewrite.
    Stale,
}

/// The words for a target of `naming`, after "this" or "the".
pub fn target_words(naming: Naming) -> &'static str {
    match naming {
        Naming::Workspace => "workspace",
        Naming::Classic => "App Insights resource",
    }
}

impl QueryTab {
    /// Which names the tab's target has: App Insights' classic names or a workspace's; none on
    /// another engine.
    pub fn naming(&self) -> Option<Naming> {
        (self.engine().language() == Language::Kql).then(|| match AzureTargetKind::of(&self.connection) {
            AzureTargetKind::App => Naming::Classic,
            AzureTargetKind::Workspace => Naming::Workspace,
        })
    }

    /// The run ended with `e`, said in the messages at `line`: a semantic error of KQL with no
    /// place that quotes a name is kept, to be placed and explained. The client's runs on an
    /// MCP tab keep the server's error as it was.
    pub(super) fn keep_unresolved(&mut self, e: &DbError, line: usize) {
        let kql = self.engine().language() == Language::Kql;
        if !kql || e.position.is_some() || self.kind == TabKind::Mcp || unresolved(&e.message).is_none() {
            return;
        }
        let Some(cur) = &self.run.text else { return };
        let block = self.run.statement.clone().filter(|r| cur.sql.get(r.clone()).is_some()).unwrap_or(0..cur.sql.len());
        self.run.unresolved = Some(Unresolved { error: e.clone(), block, line, hinted: false, rewrite: None, waiting: false });
    }

    /// The block and the message of the semantic error to explain, while the editor's text is
    /// still the one that ran.
    pub fn unresolved_error(&self) -> Option<(&str, &str)> {
        let u = self.run.unresolved.as_ref()?;
        let cur = self.run.text.as_ref()?;
        (cur.version == Some(self.editor.field().version())).then(|| (&cur.sql[u.block.clone()], u.error.message.as_str()))
    }

    /// Whether the error waits for levels of the schema to say more.
    pub fn waits_to_explain(&self) -> bool {
        self.run.unresolved.as_ref().is_some_and(|u| u.waiting)
    }

    /// Places and explains the semantic error with what `help` says of its block
    /// ([`kvero_core::schema::kql_error_help`]): the name is marked in the editor, its message
    /// says the line and the column and shows them, a line after it says what was meant, and
    /// a block in the other naming can be rewritten. `waiting`: levels of the schema it needs
    /// are on their way, and it is explained again when they come. Explaining again replaces
    /// what was said before. Nothing while the text is not the one that ran.
    pub fn explain_unresolved(&mut self, help: Option<&Help>, waiting: bool) {
        let version = self.editor.field().version();
        let engine = self.engine();
        let (Some(u), Some(cur)) = (self.run.unresolved.as_mut(), &self.run.text) else { return };
        if cur.version != Some(version) {
            return;
        }
        u.waiting = waiting;
        let messages = &mut self.output.messages;
        let Some(help) = help else {
            // Nothing to say (any more): what was said before goes.
            u.rewrite = None;
            if std::mem::take(&mut u.hinted) {
                messages.remove(u.line + 1);
            }
            return;
        };
        if let Some(place) = &help.place {
            let at = u.block.start + place.start..u.block.start + place.end;
            self.editor.set_error(cur.offset + at.start..cur.offset + at.end, &u.error.message);
            let located = u.error.clone().with_position(SqlPosition::Offset(at.start));
            messages.replace(u.line, error_message(&located, &cur.sql, engine));
        }
        u.rewrite = match (&help.hint, &help.rewrite) {
            (Some(Hint::Called { naming, .. }), Some((r, text))) => {
                let start = cur.offset + u.block.start;
                Some(Rewrite { range: start + r.start..start + r.end, version, text: text.clone(), naming: *naming })
            }
            _ => None,
        };
        let Some(hint) = &help.hint else {
            if std::mem::take(&mut u.hinted) {
                messages.remove(u.line + 1);
            }
            return;
        };
        let mut said = hint.line(&help.name);
        if let Some(r) = &u.rewrite {
            let target = target_words(r.naming);
            said.push_str(&format!("\nThe tab's menu (Shift+F10), or a right click here, rewrites the block in this {target}'s names."));
        }
        let line = MessageLine::new(MessageLevel::Info, said);
        if u.hinted {
            messages.replace(u.line + 1, line);
        } else {
            messages.insert(u.line + 1, line);
            u.hinted = true;
        }
    }

    /// The names the block that ran can be rewritten into, while the text is still the one
    /// that ran.
    pub fn rewrite_offered(&self) -> Option<Naming> {
        let r = self.run.unresolved.as_ref()?.rewrite.as_ref()?;
        (r.version == self.editor.field().version()).then_some(r.naming)
    }

    /// Rewrites the block that ran in the target's names, as one edit Ctrl+Z undoes. It does
    /// not run.
    pub fn rewrite_names(&mut self) -> Rewritten {
        let Some(naming) = self.rewrite_offered() else { return Rewritten::Stale };
        let Some(r) = self.run.unresolved.as_mut().and_then(|u| u.rewrite.take()) else { return Rewritten::Stale };
        let f = self.editor.field_mut();
        let (a, b) = (f.pos_of(r.range.start), f.pos_of(r.range.end));
        f.replace(a, b, &r.text);
        Rewritten::Done(naming)
    }
}
