//! What `connections.toml` opens to an MCP client beyond what the user agreed to
//! ([`Agreed`]): held back in the connections the app, the engine and the MCP hub take, until
//! the user answers one question that names it. A change made in Kvero's own forms and menus is
//! the user's word already.
//!
//! What was agreed is kept in a small record in the state folder, so a change made while Kvero
//! is closed is found at the next start. Without a record (the first start of a version that
//! keeps one) the file's settings are taken as they are. Another window of Kvero may have
//! written the file and the record, so both are read again together.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;

use kvero_core::assist::check::display_name;
use kvero_core::config::azure::{self, AzConn, AzField, AzScope, AzValue};
use kvero_core::config::{Agreed, Cloud, Connection, Env, McpAccess, Opening};
use kvero_platform::paths;

use super::Connections;

/// A connection held back: what holds for it now, and what the file says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    name: String,
    /// The level that holds, and the file's.
    mcp: (McpAccess, McpAccess),
    /// The environment the file gives it in place of prod.
    unmarked: Option<Option<Env>>,
}

impl Held {
    /// Holds `c` to `agreed`, and says what that took back.
    fn hold(agreed: Opening, c: &mut Connection) -> Option<Held> {
        let (mcp, env) = (c.mcp, c.env);
        agreed.hold(c).then(|| Held {
            // The name is whatever the file says, so it is shown as a client's own name is.
            name: display_name(&c.name).unwrap_or_else(|| c.id.clone()),
            mcp: (c.mcp, mcp),
            unmarked: (c.env != env).then_some(env),
        })
    }

    /// It in a line of the question: "Shop: MCP from off to run, and dev instead of prod".
    pub fn line(&self) -> String {
        let (now, file) = self.mcp;
        let raised = (now != file).then(|| format!("MCP from {} to {}", now.key(), file.key()));
        let unmarked = self.unmarked.map(|e| format!("{} instead of prod", e.map_or("no environment", Env::key)));
        format!("{}: {}", self.name, [raised, unmarked].into_iter().flatten().collect::<Vec<_>>().join(", and "))
    }
}

impl Connections {
    /// Keeps what the user agreed to in `record`, and holds the file to it.
    pub fn remember_agreed(&mut self, record: PathBuf) {
        match std::fs::read_to_string(&record) {
            // One that is damaged agrees to nothing, so the user is asked.
            Ok(text) => self.agreed = Some(Agreed::parse(&text).unwrap_or_default()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => self.agreed = Some(Agreed::default()),
        }
        self.record = Some(record);
        // A file that could not be read says nothing to compare.
        if self.load_error.is_none() {
            self.follow_file();
        }
    }

    /// The file is about to be followed: what another window of Kvero agreed to since counts.
    pub(super) fn recall_agreed(&mut self) {
        let text = self.record.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        if let Some(a) = text.and_then(|t| Agreed::parse(&t)) {
            self.agreed = Some(a);
        }
    }

    /// The file was read or written: what it closes is taken over, what it opens is held back.
    /// A file that is not there (its synced folder is not mounted) takes nothing back.
    pub(super) fn follow_agreed(&mut self) {
        let agreed = self.agreed.get_or_insert_with(|| Agreed::of(&self.file));
        if self.path.exists() {
            agreed.follow(&self.file);
        }
        self.state = Agreed::state_of(&self.file);
        self.record_agreed();
    }

    /// Writes the record if it does not say so yet. Without it the next start asks again, or
    /// takes the file as it is, so a failure is not worth a message.
    fn record_agreed(&self) {
        let (Some(path), Some(agreed)) = (&self.record, &self.agreed) else { return };
        let text = agreed.to_toml();
        if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = paths::create_private_dir(dir);
        }
        let _ = paths::replace(path, text.as_bytes(), paths::NewFile::Private);
    }

    /// Holds the profiles at the start of `all` to what was agreed.
    pub(super) fn hold_profiles(&mut self) {
        let Some(agreed) = &self.agreed else { return };
        self.held = self.all.iter_mut().filter_map(|c| Held::hold(agreed.profile(&c.id), c)).collect();
    }

    /// Holds the listed connections to what the agreed tables give them.
    pub(super) fn hold_listed(&mut self, reserved: &[&str], used: &dyn Fn(&str) -> bool) {
        self.held_listed.clear();
        let Some(tables) = self.agreed.as_ref().and_then(|a| a.held_azure(&self.file)) else { return };
        for a in &mut self.azure {
            let before = azure::build(&a.listing, tables.azure(a.listing.cloud), self.file.connections(), reserved, used);
            // Both are built from the one listing, so the ids are the same.
            let opening = |c: &AzConn| Opening { mcp: if c.hidden { McpAccess::Off } else { c.mcp_set }, ..Opening::of(&c.conn) };
            let before: HashMap<&str, Opening> = before.conns.iter().map(|c| (c.conn.id.as_str(), opening(c))).collect();
            for c in &mut a.built.conns {
                let agreed = before.get(c.conn.id.as_str()).copied().unwrap_or_default();
                self.held_listed.extend(Held::hold(agreed, &mut c.conn));
                c.mcp_set = c.mcp_set.min(agreed.mcp);
                c.open_to_mcp = c.conn.mcp != McpAccess::Off;
            }
        }
    }

    /// What to ask the user about, a line for each connection held back, those that would no
    /// longer be production first; `None` when nothing is
    /// or the user has answered for the file as it is.
    pub fn held_back(&self) -> Option<Vec<String>> {
        let agreed = self.agreed.as_ref()?;
        if (self.held.is_empty() && self.held_listed.is_empty()) || self.opening_answered() {
            return None;
        }
        let mut held: Vec<&Held> = self.held.iter().chain(&self.held_listed).collect();
        held.sort_by_key(|h| h.unmarked.is_none());
        let mut lines: Vec<String> = held.into_iter().map(Held::line).collect();
        if self.held_listed.is_empty() && agreed.held_azure(&self.file).is_some() {
            lines.push("The Azure view: its MCP or environment settings, for what it lists later".into());
        }
        Some(lines)
    }

    /// Whether the user declined what the file, as it is, opens.
    pub(super) fn opening_answered(&self) -> bool {
        self.agreed.as_ref().is_some_and(|a| a.declined.as_ref() == Some(&self.state))
    }

    /// The file as far as it opens something, to tell whether a question is still about it.
    pub fn opening_state(&self) -> &str {
        &self.state
    }

    /// The user agrees to all that the file opens. The connections are built again by whoever
    /// follows the change.
    pub fn agree_to_file(&mut self) {
        self.agreed = Some(Agreed::of(&self.file));
        self.agreed_more();
    }

    /// The user wants it to stay as it was, also at the next start.
    pub fn decline_file(&mut self) {
        if let Some(a) = &mut self.agreed {
            a.declined = Some(self.state.clone());
        }
        self.record_agreed();
    }

    /// The profile `id` was saved from its form, which shows both settings.
    pub fn agree_to_profile(&mut self, id: &str) {
        if let (Some(a), Some(c)) = (&mut self.agreed, self.file.connection(id)) {
            a.agree(id, Opening::of(c));
        }
        self.agreed_more();
    }

    /// The profile `copy` was made from `original` in a menu: what was agreed holds for both.
    pub fn agree_to_copy(&mut self, copy: &str, original: &str) {
        if let Some(a) = &mut self.agreed {
            a.agree(copy, a.profile(original));
        }
        self.agreed_more();
    }

    /// The MCP level of the profiles `ids` was set to `level` in a menu, their environments not.
    pub fn agree_to_level(&mut self, ids: &[String], level: McpAccess) {
        if let Some(a) = &mut self.agreed {
            for id in ids {
                a.agree(id, Opening { mcp: level, ..a.profile(id) });
            }
        }
        self.agreed_more();
    }

    /// A setting of the Azure view was set in a menu.
    pub fn agree_to_azure(&mut self, cloud: Cloud, scope: &AzScope, field: AzField, value: Option<AzValue>) {
        if let Some(a) = &mut self.agreed {
            a.agree_azure(cloud, scope, field, value);
        }
        self.agreed_more();
    }

    fn agreed_more(&mut self) {
        self.record_agreed();
        self.merge();
    }
}
