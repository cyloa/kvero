//! The connection profiles: the switcher, the connection and SSH forms, reading
//! `connections.toml` again, and the tabs following a changed profile.

use std::time::Instant;

use kvero_core::config::{ConnField, Connection, Problem, Script, SshProfile, jump_chain};
use kvero_core::driver::{DbError, Engine as Kind, Stage};
use kvero_core::secrets::{Secret, SecretKey, SecretOp};
use kvero_core::targets::{Target, followed};
use kvero_engine::{AzureResource, AzureResources, Command, LOCAL_CONNECTION_ID, SessionInfo, TabId};
use kvero_ui::widgets::palette::{Palette, PaletteItem};
use kvero_ui::widgets::{ButtonKind, Host};

use crate::connections::{ConnForm, Connections, EditError, FormButton, ScriptForm, SshButton, SshChoice, SshForm, TargetFinder, TestView, cap};
use crate::sidebar::Row;
use crate::tab::QueryTab;

use super::modal::confirmation;
use super::{AppState, Confirm, Modal};

/// The profiles as the tabs and schemas last followed them: a change is compared with them, to
/// see where it moves each connection to.
pub(super) struct SeenProfiles {
    connections: Vec<Connection>,
    ssh: Vec<SshProfile>,
}

impl SeenProfiles {
    /// The profiles as `conns` has them now.
    pub(super) fn of(conns: &Connections) -> SeenProfiles {
        SeenProfiles { connections: conns.all().to_vec(), ssh: conns.file.ssh_profiles().to_vec() }
    }

    fn connection(&self, id: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// The SSH profiles.
    pub(super) fn ssh(&self) -> &[SshProfile] {
        &self.ssh
    }
}

/// How a tab follows a changed profile ([`AppState::follow_profile`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Follows {
    /// It connects where it did; or it is gone, or its connection is.
    Stays,
    /// It connects elsewhere once the session it works on ends its run or transaction.
    Later,
    /// It has a new session at the new place.
    Anew,
}

impl AppState {
    /// Tells the engine of every connection: the profiles and those the Azure view built.
    pub(super) fn send_config(&self) {
        self.send(Command::SetConfig {
            connections: self.conns.all().to_vec(),
            ssh: self.conns.file.ssh_profiles().to_vec(),
            scripts: self.conns.file.scripts().to_vec(),
            settings: self.settings.clone(),
            script_scopes: self.conns.script_scopes(),
        });
    }

    /// The switcher: the connections, their dots filled where a tab has a session on them, and
    /// after them a new one, which has no id among `ids` ([`Modal::Switcher`]).
    pub(super) fn open_switcher(&mut self, host: &mut dyn Host, now: Instant) {
        self.check_config(host, now);
        let (mut items, ids) = self.conns.switcher_items(&self.theme);
        let live = self.tabs.live();
        for (item, id) in items.iter_mut().zip(&ids) {
            item.hollow = !live.contains(&id.as_str());
        }
        items.push(PaletteItem { last: true, ..PaletteItem::new("New connection…", "Ctrl+N") });
        let palette = Palette::new(items, "Connect to…");
        self.push_modal(host, Modal::Switcher { palette: Box::new(palette), ids });
    }

    /// Reads `connections.toml` again if it changed on disk. Whether anything changed.
    pub(super) fn check_config(&mut self, host: &mut dyn Host, now: Instant) -> bool {
        if !self.conns.changed_on_disk() {
            return false;
        }
        // Why it could not be read is one of its problems, said below.
        if self.conns.reload().is_ok() {
            let reconnect = self.config_changed(host, now);
            self.note(format!("connections.toml was read again{}", reconnect.unwrap_or_default()), false, now);
        }
        self.tell_problems(vec![self.connection_problems()], now);
        true
    }

    /// Before a form changes the profiles: a file edited by hand meanwhile is read again (the
    /// tabs follow), and one that cannot be read refuses the change. The error says why.
    pub(super) fn prepare_config_write(&mut self, host: &mut dyn Host, now: Instant) -> Result<(), String> {
        if self.conns.prepare_write()? {
            self.config_changed(host, now);
            self.tell_problems(vec![self.connection_problems()], now);
        }
        Ok(())
    }

    /// A stage of connection test `test` passed: its form shows it.
    pub(super) fn test_step(&mut self, test: u64, passed: Stage) {
        for m in &mut self.modals {
            if let Modal::Conn(f) = m
                && let Some(t) = f.test.as_mut().filter(|t| t.id == test)
            {
                t.passed.push(passed);
                f.update_notes();
            }
        }
    }

    /// Connection test `test` ended: its form shows how. A host key that cannot be gone past
    /// is also said in a dialog of its own.
    pub(super) fn test_done(&mut self, host: &mut dyn Host, test: u64, result: &Result<SessionInfo, DbError>) {
        let result = result.clone();
        if let Err(e) = &result {
            self.hard_error(host, e);
        }
        for m in &mut self.modals {
            if let Modal::Conn(f) = m
                && let Some(t) = f.test.as_mut().filter(|t| t.id == test)
            {
                t.result = Some(result.clone());
                f.update_notes();
            }
        }
    }

    /// The profiles or the Azure view's listing changed: the listed connections are built
    /// again, and the engine, the sidebar and the tabs follow. A tab whose connection now
    /// connects elsewhere (host, port, user, database, SSH, TLS, read only, engine) gets a new
    /// session, or keeps the old one until its run or transaction ends; its schema is loaded
    /// again. Names, groups and environments apply at once, also to a listed resource that
    /// moved to a subscription set otherwise. Returns what to add to the notice about it.
    pub(super) fn config_changed(&mut self, host: &mut dyn Host, now: Instant) -> Option<String> {
        self.rebuild_azure();
        // Before the engine knows of it: a run it has not started would connect as the profile
        // is now.
        self.mcp_end_outdated();
        let old = std::mem::replace(&mut self.seen, SeenProfiles::of(&self.conns));
        self.send_config();
        self.rebuild_sidebar();
        let ssh_new = self.seen.ssh.clone();
        // Whether connection `id` still connects where it did, as the same login.
        let stays = |id: &str| match (old.connection(id), self.seen.connection(id)) {
            (Some(a), Some(b)) => !target_changed(a, b, &old.ssh, &ssh_new),
            (None, Some(_)) => true,
            _ => false,
        };
        // Schemas of a connection that moved or went are of somewhere else now, and a login
        // the engine found can write may be another one.
        self.schemas.moved(self.conns.all(), |id| id == LOCAL_CONNECTION_ID || stays(id));
        self.dynamic_keys.keep(stays);
        self.mcp.keep_refusals(stays);
        let (mut reopened, mut kept) = (0, 0);
        let tabs: Vec<TabId> = self.tabs.iter().map(QueryTab::id).collect();
        for tab in tabs {
            match self.follow_profile(tab, Some(&old.ssh)) {
                Follows::Stays => {}
                Follows::Later => kept += 1,
                Follows::Anew => reopened += 1,
            }
        }
        // After the tabs: whether an MCP tab still works on a session opened on prod decides
        // the grants (`AppState::mcp_profile`).
        self.mcp_follow_profiles(host, now);
        match (reopened, kept) {
            (0, 0) => None,
            (_, 0) => Some("; tabs on a changed connection connect again".to_string()),
            _ => Some("; a tab with a query or transaction open keeps the old settings until it ends, then connects again".to_string()),
        }
    }

    /// Tab `tab` follows its connection's profile as it is now. `ssh_before` holds the SSH profiles
    /// from before the change, `None` when they did not change.
    pub(super) fn follow_profile(&mut self, tab: TabId, ssh_before: Option<&[SshProfile]>) -> Follows {
        let ssh_now = &self.seen.ssh;
        let Some(t) = self.tabs.get_mut(tab) else { return Follows::Stays };
        let Some(c) = self.conns.find(&t.connection().id).cloned() else { return Follows::Stays };
        // Compared with where the session connects: while a change waits, `connection`
        // still holds the session's place and `session_ssh` its SSH profiles, which the
        // changes since may have left behind.
        let ssh_then = t.session_ssh().or(ssh_before).unwrap_or(ssh_now).to_vec();
        if !target_changed(t.connection(), &c, &ssh_then, ssh_now) {
            // The profile connects where the session does (again): a change that waited
            // is taken back, and the rest applies as any change of a name or environment.
            t.profile_back();
            t.set_connection(c);
            return Follows::Stays;
        }
        if t.holds_session() {
            t.defer_profile(c, &ssh_then);
            return Follows::Later;
        }
        self.reopen_tab(tab, c);
        Follows::Anew
    }

    /// Gives tab `tab` a new session on `c`, as the profile is now. A change that waited for
    /// the old session goes with it.
    fn reopen_tab(&mut self, tab: TabId, c: Connection) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        t.session_replaced();
        t.set_connection(c);
        // The results came from where the profile connected before, also those of a run that
        // kept the old profile until it ended. They stay to be read, but running their SQL again
        // would read from the new place.
        t.mark_results_from_before();
        self.open_session(tab);
    }

    /// A tab that kept an old profile for its run or transaction connects as the profile is now,
    /// once they have ended. Whether it did: a change waited, and the tab has a new session.
    pub(super) fn apply_pending_profile(&mut self, tab: TabId) -> bool {
        let Some(t) = self.tabs.get(tab).filter(|t| !t.holds_session()) else { return false };
        let Some(c) = t.pending_profile().cloned() else { return false };
        self.reopen_tab(tab, c);
        true
    }

    /// The form of a new connection, in `group` if one is given.
    pub(super) fn new_connection(&mut self, host: &mut dyn Host, group: Option<String>, now: Instant) {
        self.check_config(host, now);
        let (aliases, _) = self.conns.ssh_aliases();
        let start = Connection { group, ..Connection::new(Kind::Postgres) };
        let form = ConnForm::new(start, None, &self.conns.file, &aliases);
        self.push_modal(host, Modal::Conn(Box::new(form)));
    }

    pub(super) fn edit_connection(&mut self, host: &mut dyn Host, id: &str, focus_name: bool) {
        // As it is held to what the user agreed for MCP clients: saving the form writes what it
        // shows.
        let Some(c) = self.conns.profiles().iter().find(|c| c.id == id).cloned() else { return };
        let (aliases, _) = self.conns.ssh_aliases();
        let mut form = ConnForm::new(c, Some(id.to_string()), &self.conns.file, &aliases);
        if let Some(why) = self.mcp.refusal(id) {
            form.mcp_problem(why);
        }
        self.push_modal(host, Modal::Conn(Box::new(form)));
        if focus_name && let Some(Modal::Conn(f)) = self.modals.last_mut() {
            f.focus_name(host);
            f.is_copy();
        }
    }

    pub(super) fn duplicate_connection(&mut self, host: &mut dyn Host, id: &str, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            return self.note(e, true, now);
        }
        // The copy is open to MCP clients as far as the original is.
        let shown = self.conns.profiles().iter().find(|c| c.id == id).map(|c| (c.mcp, c.env));
        let copied = self.conns.edit(|f| -> Result<String, Vec<Problem>> {
            let new_id = f.duplicate_connection(id)?;
            let copy = f.connection(&new_id).cloned();
            if let (Some(copy), Some((mcp, env))) = (copy, shown)
                && (copy.mcp, copy.env) != (mcp, env)
            {
                // Refused, the copy says what the original says, and is held back as it is.
                let _ = f.update_connection(Connection { mcp, env, ..copy });
            }
            Ok(new_id)
        });
        let new_id = match copied {
            Ok(new_id) => new_id,
            Err(EditError::Refused(problems)) => return self.connection_refused(&problems, now),
            Err(EditError::Unsaved(e)) => return self.note(e, true, now),
        };
        self.conns.agree_to_copy(&new_id, id);
        self.follow_targets(None);
        self.config_changed(host, now);
        self.sidebar.select(&Row::Conn { id: new_id.clone(), grouped: self.conns.file.connection(&new_id).is_some_and(|c| c.group.is_some()) });
        // The copy opens with the cursor in its name: the usual change is the name and the
        // database or port.
        self.edit_connection(host, &new_id, true);
    }

    /// An SSH profile was edited: its remembered secrets follow a new name, and go when they no
    /// longer fit (the password when the host, port or user changed, the passphrase when the key
    /// file did). A name taken over from a deleted profile does not inherit that one's. The
    /// engine makes the changes in the order they are sent ([`SecretOp`]), so a second edit
    /// finds what the first one moved.
    fn follow_ssh_secrets(&self, before: &SshProfile, after: &SshProfile) {
        let renamed = before.name != after.name;
        let password_fits = before.host == after.host && before.port == after.port && before.user == after.user;
        let passphrase_fits = before.key == after.key;
        let key = |password: bool, name: &str| if password { SecretKey::ssh_password(name) } else { SecretKey::key_passphrase(name) };
        for (password, fits) in [(true, password_fits), (false, passphrase_fits)] {
            let (from, to) = (key(password, &before.name), key(password, &after.name));
            match (fits, renamed) {
                // Copied before the old entry goes, so a failing keyring loses nothing.
                (true, true) => self.send(Command::Secret(SecretOp::Rename { from, to })),
                (true, false) => {}
                (false, renamed) => {
                    self.send(Command::Secret(SecretOp::Delete(from)));
                    if renamed {
                        self.send(Command::Secret(SecretOp::Delete(to)));
                    }
                }
            }
        }
    }

    /// The user changed the profiles in one of our forms: what is kept for their logins goes
    /// where they do now, as the user said so ([`followed`]). Sent before the engine is told of
    /// the profiles, so the tabs that connect again find it. A change of the file by itself does
    /// not come here: its logins are asked about.
    fn follow_targets(&self, renamed: Option<(&str, &str)>) {
        let old = (self.seen.connections.as_slice(), self.seen.ssh.as_slice());
        let changes = followed(old, (self.conns.file.connections(), self.conns.file.ssh_profiles()), renamed);
        if !changes.is_empty() {
            self.send(Command::Secret(SecretOp::Follow(changes)));
        }
    }

    /// Sets the MCP level of every connection in `group` (PLAN-MCP section 9).
    pub(super) fn set_group_mcp(&mut self, host: &mut dyn Host, group: &str, level: kvero_core::config::McpAccess, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            return self.note(e, true, now);
        }
        // As the file has them, and those it opens further than the user agreed to yet.
        let both = self.conns.profiles().iter().zip(self.conns.file.connections());
        let changed = both.filter(|(held, c)| c.group.as_deref() == Some(group) && (c.mcp != level || held.mcp != level));
        let members: Vec<Connection> = changed.map(|(_, c)| c.clone()).collect();
        let ids: Vec<String> = members.iter().map(|c| c.id.clone()).collect();
        let opened = members.iter().any(|c| c.mcp == kvero_core::config::McpAccess::Off);
        let count = members.len();
        let set = self.conns.edit(|f| {
            members.into_iter().try_for_each(|mut c| {
                c.mcp = level;
                f.update_connection(c)
            })
        });
        match set {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => return self.note(problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "), true, now),
            Err(EditError::Unsaved(e)) => return self.note(e, true, now),
        }
        self.conns.agree_to_level(&ids, level);
        self.config_changed(host, now);
        let mut what = format!("MCP: {} for {} connection{} of {group}", level.key(), count, if count == 1 { "" } else { "s" });
        if opened && level != kvero_core::config::McpAccess::Off {
            what.push_str(". ");
            what.push_str(crate::connections::MCP_SETUP_NOTE);
        }
        self.note(what, false, now);
    }

    pub(super) fn confirm_delete(&mut self, host: &mut dyn Host, id: &str) {
        let Some(c) = self.conns.file.connection(id) else { return };
        let dialog = confirmation(
            &format!("Delete the connection \"{}\"?", c.name),
            "It goes from connections.toml, and its saved password from the keyring. Tabs open on it keep working until closed.",
            "Delete",
            ButtonKind::Destructive,
        );
        self.ask(host, dialog, Confirm::DeleteConnection(id.to_string()));
    }

    pub(super) fn delete_connection(&mut self, host: &mut dyn Host, id: &str, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            return self.note(e, true, now);
        }
        let name = self.conns.file.connection(id).map(|c| c.name.clone()).unwrap_or_default();
        match self.conns.edit(|f| f.remove_connection(id)) {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => return self.connection_refused(&problems, now),
            Err(EditError::Unsaved(e)) => return self.note(e, true, now),
        }
        self.send(Command::Secret(SecretOp::ForgetOwner(id.to_string())));
        self.conns.recent.retain(|r| r != id);
        self.config_changed(host, now);
        self.note(format!("Deleted {name}"), false, now);
    }

    /// A delete or copy of a connection was refused: a connection gone from the file meanwhile
    /// is nothing to say; connections.toml in a shape that writing back would lose is.
    fn connection_refused(&mut self, problems: &[Problem], now: Instant) {
        if problems.iter().all(|p| p.conn_field() == Some(ConnField::Id)) {
            return;
        }
        self.note(unwritable_connections(problems), true, now);
    }

    /// Keeps outdated TLS allowed for connection `id`, as the user answered "save" when its
    /// server refused the TLS handshake. A connection form whose test is running asked: its box
    /// is ticked, and saving the form keeps it (saving the file under it would be undone by
    /// that). Otherwise the profile is saved with `tls_legacy`; open tabs stay connected.
    pub(super) fn keep_legacy_tls(&mut self, host: &mut dyn Host, id: Option<&str>, now: Instant) {
        let testing = self.modals.iter_mut().rev().find_map(|m| match m {
            Modal::Conn(f) if f.test.as_ref().is_some_and(|t| t.result.is_none()) => Some(f),
            _ => None,
        });
        if let Some(f) = testing {
            f.allow_legacy_tls();
            return;
        }
        let Some(id) = id else { return };
        if let Err(e) = self.prepare_config_write(host, now) {
            self.note(e, true, now);
            return;
        }
        let saved = self.conns.edit(|file| {
            let mut c = file.connection(id).cloned().ok_or_else(|| format!("connection {id} is gone from connections.toml"))?;
            c.tls_legacy = true;
            file.update_connection(c.clone()).map_err(|p| p.first().map(ToString::to_string).unwrap_or_default())?;
            Ok::<String, String>(c.name)
        });
        match saved {
            Ok(name) => {
                self.config_changed(host, now);
                self.note(format!("Saved: {name} allows outdated TLS"), false, now);
            }
            Err(EditError::Refused(e) | EditError::Unsaved(e)) => self.note(format!("Outdated TLS not saved: {e}"), true, now),
        }
    }

    pub(super) fn conn_button(&mut self, host: &mut dyn Host, b: FormButton, now: Instant) {
        match b {
            FormButton::Cancel => {
                self.pop_modal(host);
            }
            FormButton::Test => {
                let Some(Modal::Conn(f)) = self.modals.last_mut() else { return };
                if !f.validate(&self.conns.file) {
                    return f.focus_problem(host);
                }
                let c = f.profile();
                let ssh = form_ssh_profiles(&self.conns, f);
                let id = self.next_test;
                self.next_test += 1;
                f.test = Some(TestView::new(id, &c, &ssh));
                f.update_notes();
                // The typed password (or pasted Entra ID token) goes with the test, which keeps
                // it nowhere: the password this session has for the connection stays as it is
                // whatever the test does. Saving puts a typed password under the connection's
                // id, never a token.
                let password = f.test_secret().map(Secret::new);
                let scripts = self.conns.file.scripts().to_vec();
                self.link.send(Command::Test { test: id, connection: Box::new(c), ssh, scripts, password });
            }
            FormButton::Find => {
                let Some(Modal::Conn(f)) = self.modals.last_mut() else { return };
                if !f.validate_find(&self.conns.file) {
                    return f.focus_problem(host);
                }
                let connection = Box::new(f.profile());
                let ssh = form_ssh_profiles(&self.conns, f);
                let scripts = self.conns.file.scripts().to_vec();
                let find = self.next_test;
                self.next_test += 1;
                self.link.send(Command::FindAzureTargets { find, connection, ssh, scripts });
                self.finding = Some(find);
                self.push_modal(host, Modal::FindTarget(Box::new(TargetFinder::new(find))));
            }
            FormButton::Script => {
                let Some(Modal::Conn(f)) = self.modals.last() else { return };
                let form = self.script_form(f.script_choice());
                self.push_modal(host, Modal::Script(Box::new(form)));
            }
            FormButton::Ssh => {
                let Some(Modal::Conn(f)) = self.modals.last() else { return };
                let (aliases, cfg) = self.conns.ssh_aliases();
                let (profile, editing) = match f.ssh_choice() {
                    SshChoice::Profile(n) => match self.conns.file.ssh_profile(&n) {
                        Some(p) => (p.clone(), Some(n)),
                        None => (SshProfile { name: n.clone(), host: n, ..SshProfile::default() }, None),
                    },
                    SshChoice::Alias(a) => (SshProfile { name: a.clone(), host: a, ..SshProfile::default() }, None),
                    SshChoice::Direct => (SshProfile::default(), None),
                };
                let form = SshForm::new(profile, editing, &self.conns.file, &aliases, cfg);
                self.push_modal(host, Modal::Ssh(Box::new(form)));
            }
            FormButton::Browse => self.browse(),
            FormButton::Save => self.save_connection(host, now),
        }
    }

    /// The engine's answer to find `find` ("Find…" of the connection form): the list offers what
    /// it found. When there is nothing to choose from, the list closes, and the form says under
    /// its ID field why (an error of `az` or of Resource Graph), or that nothing was found.
    /// The answer to a list closed meanwhile is dropped. Whether there is anything to draw.
    pub(super) fn targets_found(&mut self, host: &mut dyn Host, find: u64, result: &Result<AzureResources, kvero_core::driver::DbError>) -> bool {
        if self.finding != Some(find) {
            return false;
        }
        self.finding = None;
        let Some(at) = self.modals.iter().position(|m| matches!(m, Modal::FindTarget(f) if f.find == find)) else { return false };
        let said = match result {
            Ok(list) if !list.resources.is_empty() => {
                if let Some(Modal::FindTarget(f)) = self.modals.get_mut(at) {
                    f.listed(list);
                }
                return true;
            }
            Ok(list) => (nothing_found(list), false),
            Err(e) => (cap(&e.message), true),
        };
        self.remove_modal(host, at);
        let form = self.modals.iter_mut().rev().find_map(|m| match m {
            Modal::Conn(f) => Some(f),
            _ => None,
        });
        if let Some(f) = form {
            f.find_said(&said.0, said.1);
        }
        true
    }

    /// A target chosen from the list of "Find…": the form under it takes its kind, ID and, if
    /// it has none, name. Nothing is saved until the form is.
    pub(super) fn target_chosen(&mut self, host: &mut dyn Host, r: &AzureResource) {
        if let Some(Modal::Conn(f)) = self.modals.last_mut() {
            f.fill_target(host, r.kind, &r.id, &r.name);
        }
    }

    /// A list of "Find…" that is gone while the engine still works for it (Esc, a click
    /// outside it, the form closed under it) drops that work: `az` and the request end, and no
    /// answer comes.
    pub(super) fn sync_find(&mut self) {
        let Some(find) = self.finding else { return };
        if !self.modals.iter().any(|m| matches!(m, Modal::FindTarget(f) if f.find == find)) {
            self.finding = None;
            self.send(Command::CancelFindAzureTargets { find });
        }
    }

    fn save_connection(&mut self, host: &mut dyn Host, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            if let Some(Modal::Conn(f)) = self.modals.last_mut() {
                f.set_message(e);
            }
            return;
        }
        let Some(Modal::Conn(f)) = self.modals.last_mut() else { return };
        if !f.validate(&self.conns.file) {
            return f.focus_problem(host);
        }
        let c = f.to_save();
        let alias = match f.ssh_choice() {
            SshChoice::Alias(a) => Some(a),
            _ => None,
        };
        let editing = f.editing.is_some();
        let saved = self.conns.edit(|file| {
            if let Some(a) = alias
                && file.ssh_profile(&a).is_none()
            {
                // The alias becomes a profile of its own name; ~/.ssh/config fills in the rest.
                file.add_ssh(SshProfile { name: a.clone(), host: a, ..SshProfile::default() })?;
            }
            if editing { file.update_connection(c.clone()).map(|()| c.id.clone()) } else { file.add_connection(c.clone()) }
        });
        let id = match saved {
            Ok(id) => id,
            Err(EditError::Refused(problems)) => {
                f.show_problems(&problems);
                return f.focus_problem(host);
            }
            Err(EditError::Unsaved(e)) => {
                f.set_message(e);
                return;
            }
        };
        self.conns.agree_to_profile(&id);
        // The typed password goes under the connection's id.
        if let Some(pw) = f.password() {
            let target = Some(Target::of(&c, self.conns.file.ssh_profiles()));
            self.send(Command::Secret(SecretOp::Remember { key: SecretKey::database(&id), secret: Secret::new(pw), target }));
        }
        self.follow_targets(None);
        self.pop_modal(host);
        let reconnect = self.config_changed(host, now);
        let grouped = c.group.is_some();
        self.sidebar.select(&Row::Conn { id, grouped });
        // The tab stays on its connection: a new one is not opened by saving it.
        let next = if editing { "" } else { ". Ctrl+P opens it in this tab" };
        self.note(format!("Saved {}{}{next}", c.name, reconnect.unwrap_or_default()), false, now);
    }

    /// The script form for `chosen`, the script a form's "Before connecting" names: that
    /// script to edit, a new one of its name if the file has none, or a new one.
    fn script_form(&self, chosen: Option<String>) -> ScriptForm {
        match chosen {
            Some(n) => match self.conns.file.script(&n) {
                Some(s) => ScriptForm::new(s.clone(), Some(n)),
                None => ScriptForm::new(Script { name: n, ..Script::default() }, None),
            },
            None => ScriptForm::new(Script::default(), None),
        }
    }

    pub(super) fn ssh_button(&mut self, host: &mut dyn Host, b: SshButton, now: Instant) {
        match b {
            SshButton::Cancel => {
                self.pop_modal(host);
            }
            SshButton::Script => {
                let Some(Modal::Ssh(f)) = self.modals.last() else { return };
                let form = self.script_form(f.script_choice());
                self.push_modal(host, Modal::Script(Box::new(form)));
            }
            SshButton::Browse => self.browse(),
            SshButton::Save => self.save_ssh(host, now),
        }
    }

    /// Saves the script form's script into `connections.toml`, and chooses it in the form it
    /// was opened from.
    pub(super) fn save_script(&mut self, host: &mut dyn Host, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            if let Some(Modal::Script(f)) = self.modals.last_mut() {
                f.set_message(e);
            }
            return;
        }
        let Some(Modal::Script(f)) = self.modals.last_mut() else { return };
        let s = f.read();
        let problems = self.conns.file.validate_script(&s, f.editing.as_deref());
        if f.show_problems(&problems) {
            return f.focus_problem(host);
        }
        let editing = f.editing.clone();
        let saved = self.conns.edit(|file| match editing.as_deref() {
            Some(old) => file.update_script(old, s.clone()),
            None => file.add_script(s.clone()),
        });
        match saved {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => {
                f.show_problems(&problems);
                return f.focus_problem(host);
            }
            Err(EditError::Unsaved(e)) => {
                f.set_message(e);
                return;
            }
        }
        self.pop_modal(host);
        self.config_changed(host, now);
        // Every form open offers the scripts as saved: the one the script form was opened from
        // chooses this one, and one that chose it under its old name follows the rename, so its
        // own save does not name a script that is gone.
        let renamed = editing.filter(|old| *old != s.name);
        let top = self.modals.len().checked_sub(1);
        let file = &self.conns.file;
        for (i, m) in self.modals.iter_mut().enumerate() {
            let chosen = |was: Option<String>| (Some(i) == top || (was.is_some() && was == renamed)).then(|| s.name.clone());
            match m {
                Modal::Conn(f) => f.set_scripts(file, chosen(f.script_choice())),
                Modal::Ssh(f) => f.set_scripts(file, chosen(f.script_choice())),
                _ => {}
            }
        }
        // Laid out again, the form under it is told again that it has the keyboard.
        self.focus_new_modal(host);
        self.note(format!("Saved script {}", s.name), false, now);
    }

    pub(super) fn save_ssh(&mut self, host: &mut dyn Host, now: Instant) {
        if let Err(e) = self.prepare_config_write(host, now) {
            if let Some(Modal::Ssh(f)) = self.modals.last_mut() {
                f.set_message(e);
            }
            return;
        }
        let Some(Modal::Ssh(f)) = self.modals.last_mut() else { return };
        let p = f.read();
        let problems = self.conns.file.validate_ssh(&p, f.editing.as_deref());
        if f.show_problems(&problems) {
            return f.focus_problem(host);
        }
        let before = f.editing.as_deref().and_then(|old| self.conns.file.ssh_profile(old)).cloned();
        let editing = f.editing.clone();
        let saved = self.conns.edit(|file| match editing.as_deref() {
            Some(old) => file.update_ssh(old, p.clone()),
            None => file.add_ssh(p.clone()),
        });
        match saved {
            Ok(()) => {}
            Err(EditError::Refused(problems)) => {
                f.show_problems(&problems);
                return f.focus_problem(host);
            }
            Err(EditError::Unsaved(e)) => {
                f.set_message(e);
                return;
            }
        }
        if let Some(before) = before {
            self.follow_ssh_secrets(&before, &p);
            self.follow_targets(Some((&before.name, &p.name)));
        }
        self.pop_modal(host);
        self.config_changed(host, now);
        let (aliases, _) = self.conns.ssh_aliases();
        if let Some(Modal::Conn(cf)) = self.modals.last_mut() {
            cf.set_ssh_profiles(&self.conns.file, &aliases, Some(p.name.clone()));
            // Laid out again, it is told again that it has the keyboard.
            self.focus_new_modal(host);
        }
        self.note(format!("Saved SSH profile {}", p.name), false, now);
    }
}

/// Whether profile `b` connects somewhere else than `a` did ([`Connection::place`]), or through
/// an SSH profile that changed (`ssh_a` before, `ssh_b` now).
pub(super) fn target_changed(a: &Connection, b: &Connection, ssh_a: &[SshProfile], ssh_b: &[SshProfile]) -> bool {
    // Every hop counts, but for its script before connecting, which only runs before the next
    // connect. A chain broken the same way as before is no change: it still connects nowhere,
    // and the next run says why again.
    let hops = |c: &Connection, profiles: &[SshProfile]| {
        c.ssh.as_deref().map(|n| jump_chain(profiles, n).map(|chain| chain.into_iter().map(|p| SshProfile { before: None, ..p.clone() }).collect::<Vec<_>>()))
    };
    a.place() != b.place() || hops(a, ssh_a) != hops(b, ssh_b)
}

/// Why connections can't be deleted or copied: connections.toml holds them in a shape that
/// writing back would lose.
fn unwritable_connections(problems: &[Problem]) -> String {
    let why = problems.first().map(ToString::to_string).unwrap_or_default();
    format!("connections.toml is left as it is until its connections can be read: {why}")
}

/// The SSH profiles a test or "Find…" of the form `f` goes through: the file's, and a
/// `~/.ssh/config` alias chosen in the form as a profile of its own name, which saving would
/// make.
fn form_ssh_profiles(conns: &Connections, f: &ConnForm) -> Vec<SshProfile> {
    let mut ssh = conns.file.ssh_profiles().to_vec();
    if let SshChoice::Alias(a) = f.ssh_choice() {
        ssh.push(SshProfile { name: a.clone(), host: a, ..SshProfile::default() });
    }
    ssh
}

/// What the form says under its ID field when Resource Graph listed no target: whom it asked
/// for, what it lists, and that the ID can still be typed.
fn nothing_found(list: &AzureResources) -> String {
    let who = list.signed_in.account.as_deref().unwrap_or("the account the Azure CLI signs in as");
    let tenant = list.signed_in.tenant.as_deref().map(|t| format!(" in tenant {t}")).unwrap_or_default();
    format!(
        "Azure Resource Graph lists no App Insights resource or Log Analytics workspace for {who}{tenant}: it lists only those the account \
         has at least Reader on. The ID can still be typed here."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::config::TlsMode;

    /// Naming no TLS mode and naming the mode that is the default connect alike, so a switch
    /// between them leaves the session as it is; naming another mode does not.
    #[test]
    fn naming_the_default_tls_mode_is_no_new_target() {
        let mut none = Connection::new(Kind::Postgres);
        none.host = Some("db".into());
        none.tls = None;
        let named = Connection { tls: Some(none.default_tls()), ..none.clone() };
        assert!(!target_changed(&none, &named, &[], &[]));
        assert!(!target_changed(&named, &none, &[], &[]));
        let other = if none.default_tls() == TlsMode::Require { TlsMode::Verify } else { TlsMode::Require };
        assert!(target_changed(&none, &Connection { tls: Some(other), ..none.clone() }, &[], &[]));
        // Behind SSH the default is another one; it still compares as the mode in effect.
        let behind = Connection { ssh: Some("jump".into()), ..none.clone() };
        let jump = [SshProfile { name: "jump".into(), host: "jump.example".into(), ..SshProfile::default() }];
        let named = Connection { tls: Some(behind.default_tls()), ..behind.clone() };
        assert!(!target_changed(&behind, &named, &jump, &jump));
    }

    /// Q13: a connection behind a chain of jump hosts connects elsewhere when any hop of it
    /// changes, however far down. A chain broken the same way before and after is no change;
    /// one that is mended is.
    #[test]
    fn every_hop_of_a_jump_chain_counts() {
        let mut c = Connection::new(Kind::Postgres);
        c.host = Some("db".into());
        c.ssh = Some("p1".into());
        let hops = |n: usize| -> Vec<SshProfile> {
            (1..=n)
                .map(|i| SshProfile { name: format!("p{i}"), host: format!("h{i}"), jump: (i < n).then(|| format!("p{}", i + 1)), ..SshProfile::default() })
                .collect()
        };
        let before = hops(12);
        let mut after = before.clone();
        after[11].host = "elsewhere".into();
        assert!(target_changed(&c, &c, &before, &after), "the twelfth hop moved");
        assert!(!target_changed(&c, &c, &before, &hops(12)));

        let mut broken = hops(3);
        broken.pop();
        assert!(!target_changed(&c, &c, &broken, &broken), "p2 still jumps to a profile that is not there");
        assert!(target_changed(&c, &c, &broken, &hops(3)), "p3 is there now");
    }

    /// A script before connecting, chosen or changed for the connection or a hop, runs before
    /// the next connect: the sessions that are open stay.
    #[test]
    fn a_script_before_connecting_is_no_new_target() {
        let mut c = Connection::new(Kind::Postgres);
        (c.host, c.ssh) = (Some("db".into()), Some("jump".into()));
        let jump = [SshProfile { name: "jump".into(), host: "jump.example".into(), ..SshProfile::default() }];
        let scripted = [SshProfile { before: Some("fw".into()), ..jump[0].clone() }];
        assert!(!target_changed(&c, &Connection { before: Some("fw".into()), ..c.clone() }, &jump, &jump));
        assert!(!target_changed(&c, &c, &jump, &scripted));
    }
}
