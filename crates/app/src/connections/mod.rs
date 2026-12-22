//! Connections (PLAN section 8): `connections.toml` loaded and saved through core's
//! [`ConnectionsFile`], reloaded when it changes on disk, the connections the Azure view builds
//! from its listings (PLAN-AZURE-VIEW section 11), and the recent list the switcher ranks by. The forms that edit the profiles are in the modules below: the connection form (engine
//! first, port prefilled, SSH profile or `~/.ssh/config` alias), the lines of its staged
//! "Test", the SSH profile form, and the list of Azure Monitor Logs targets its "Find…" opens.

mod conn_form;
mod held;
mod prod_word;
mod script_form;
mod ssh_form;
mod target_finder;
mod test_view;

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;

use kvero_core::config::azure::{self, AzAccounts, AzConn, Built, Listing, PartAnswer, Stamp};
use kvero_core::config::{Agreed, Cloud, Connection, ConnectionsFile, Problem, Reach, Severity};
use kvero_engine::{LOCAL_CONNECTION_ID, local_connection};
use kvero_ssh::SshConfig;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::palette::PaletteItem;

use crate::colors::{look, place};
use crate::files::Seen;

pub use conn_form::{ConnForm, FormButton, MCP_SETUP_NOTE, SshChoice, mcp_says};
pub use script_form::{ScriptButton, ScriptForm};
pub use ssh_form::{SshButton, SshForm};
pub use target_finder::TargetFinder;
pub use test_view::TestView;

/// How many connections the recent list keeps.
const RECENT: usize = 50;

/// `host:port` as the profile has it, the port only when it is not the engine's default; a SQL
/// Server instance as `host\INSTANCE`; an IPv6 address in brackets when anything follows it.
pub fn host_port(c: &Connection) -> String {
    let host = c.host.as_deref().unwrap_or_default();
    let port = c.port.filter(|p| Some(*p) != c.engine.default_port());
    if c.instance().is_none() && port.is_none() {
        return host.to_string();
    }
    let mut out = crate::fmt::bracketed(host).into_owned();
    if let Some(i) = c.instance() {
        out = format!("{out}\\{i}");
    }
    if let Some(p) = port {
        out = format!("{out}:{p}");
    }
    out
}

/// A connection in one line for lists: engine, where, database.
pub fn describe(c: &Connection) -> String {
    if c.id == LOCAL_CONNECTION_ID {
        return "scratch database for pinned results".to_string();
    }
    let at = location(c);
    if at.is_empty() { c.engine.key().to_string() } else { format!("{} · {at}", c.engine.key()) }
}

/// Where `c`'s database is, without its engine: the host (and port) and the database, a
/// file's name, or what Azure Monitor Logs queries. Local's is what it holds.
pub fn location(c: &Connection) -> String {
    if c.id == LOCAL_CONNECTION_ID {
        return "pinned results".to_string();
    }
    let mut parts = Vec::new();
    match c.engine.reach() {
        Reach::File => {}
        Reach::Https { .. } => parts.extend(c.azure_target().map(|t| format!("{} {}", t.label(), t.id()))),
        Reach::Server { .. } => parts.push(host_port(c)),
    }
    parts.extend(place(c, c.database.as_deref()));
    parts.join(" · ")
}

/// `s` with its first letter upper-case: a stage or a time range as a line of the form, the
/// time range's list or its box begins.
pub(crate) fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Why a change to the profiles was not made. Either way none of it is in memory or on disk.
#[derive(Debug, PartialEq)]
pub enum EditError<E> {
    /// The change itself was refused, for the reason `E`.
    Refused(E),
    /// The changed profiles could not be written; the message says why.
    Unsaved(String),
}

/// The Azure view of one cloud: its listing as the cache and the answers since have it, and the
/// connections built from it with `[azure.<cloud>]`'s settings.
pub struct AzureCloud {
    pub listing: Listing,
    pub built: Built,
}

/// The connection profiles, their file, the connections the Azure view built, and the recent
/// list.
pub struct Connections {
    pub file: ConnectionsFile,
    pub path: PathBuf,
    /// The file as it was last read or written here. Its hash tells an edit that kept the size
    /// and came within the file system's timestamp resolution.
    seen: Seen,
    /// Why the file could not be read, the last time it was tried.
    pub load_error: Option<String>,
    /// Connection ids, most recently opened first.
    pub recent: Vec<String>,
    recent_path: Option<PathBuf>,
    /// `~/.ssh/config`, for the aliases the forms offer.
    pub ssh_config: Option<PathBuf>,
    /// The Azure view of each cloud `connections.toml` sets one up for.
    azure: Vec<AzureCloud>,
    /// Where each cloud's listing is kept (`azure/<cloud>.json` of the state folder); None keeps
    /// none.
    azure_dir: Option<PathBuf>,
    /// The profiles and the built connections, in that order: what the engine gets. Neither is
    /// open to an MCP client further than the user agreed to (`held`).
    all: Vec<Connection>,
    /// Each id's place in `all`.
    index: HashMap<String, usize>,
    /// Where each listed connection is, built or not, by its id; and by the profile that names
    /// its resource ([`AzConn::saved_as`]): its cloud's place in `azure` and its own there.
    listed: HashMap<String, (usize, usize)>,
    saved: HashMap<String, (usize, usize)>,
    /// What the user agreed an MCP client may do; `None` until the file was read once.
    agreed: Option<Agreed>,
    /// Where that is kept; None keeps it for this session only.
    record: Option<PathBuf>,
    /// What the file opens beyond it, in the profiles and in the listed connections.
    held: Vec<held::Held>,
    held_listed: Vec<held::Held>,
    /// The file as far as it opens something ([`Agreed::state_of`]).
    state: String,
    /// A test's fake Azure Monitor Logs server and its CA, which the built connections of that
    /// engine reach instead of Azure. Only a test sets it ([`Connections::reach_azure_at`]); no
    /// file can.
    #[cfg(feature = "testing")]
    test_endpoint: Option<(String, String)>,
}

impl Connections {
    /// Reads `path` (a missing file is an empty list). Ids generated for hand-written entries
    /// are written back at once, so they stay what the keyring and history use.
    pub fn load(path: PathBuf, recent_path: Option<PathBuf>, ssh_config: Option<PathBuf>) -> Connections {
        let mut c = Connections {
            file: ConnectionsFile::default(),
            path,
            seen: Seen::default(),
            load_error: None,
            recent: Vec::new(),
            recent_path,
            ssh_config,
            azure: Vec::new(),
            azure_dir: None,
            all: Vec::new(),
            index: HashMap::new(),
            listed: HashMap::new(),
            saved: HashMap::new(),
            agreed: None,
            record: None,
            held: Vec::new(),
            held_listed: Vec::new(),
            state: String::new(),
            #[cfg(feature = "testing")]
            test_endpoint: None,
        };
        let _ = c.reload();
        if let Some(p) = &c.recent_path
            && let Ok(text) = std::fs::read_to_string(p)
        {
            c.recent = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).take(RECENT).collect();
        }
        c
    }

    /// Reads the file again. On failure the profiles stay as they were.
    pub fn reload(&mut self) -> Result<(), String> {
        // Taken before the file is loaded: an edit in between makes it differ from the file, so
        // the next check reads it again.
        self.seen = Seen::read(&self.path);
        match ConnectionsFile::load(&self.path) {
            Ok(f) => {
                self.file = f;
                self.load_error = None;
                self.recall_agreed();
                self.follow_file();
                if self.file.needs_save() {
                    let _ = self.save();
                }
                Ok(())
            }
            Err(e) => {
                let e = e.reason();
                self.load_error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Whether the file changed on disk since it was read or written here ([`Seen::changed`]).
    /// One that could not be read then has changed too once it can be, also when its stamp
    /// stayed (its mode was fixed): it is read again then, as the error asked for.
    pub fn changed_on_disk(&self) -> bool {
        self.seen.changed(&self.path) || (self.seen.digest.is_none() && std::fs::read(&self.path).is_ok())
    }

    /// Makes the profiles in memory the file's before they are changed and saved: a file edited
    /// by hand since it was read is read again, so saving keeps the edit. Whether it was read
    /// again; an error when it cannot be read, and then nothing may be saved over it.
    pub fn prepare_write(&mut self) -> Result<bool, String> {
        let reloaded = self.changed_on_disk();
        if reloaded {
            let _ = self.reload();
        }
        match &self.load_error {
            Some(e) => Err(self.unreadable(e)),
            None => Ok(reloaded),
        }
    }

    /// Why nothing is saved while the file cannot be read.
    fn unreadable(&self, e: &str) -> String {
        format!("{} cannot be read ({e}), so nothing is saved over it: fix it by hand or move it away, then come back to the window", self.path.display())
    }

    /// Writes the profiles to the file. Refused while the file cannot be read (saving would
    /// replace every profile in it with the few in memory) and when it changed on disk since it
    /// was read (saving would undo the change): [`Connections::prepare_write`] first.
    pub fn save(&mut self) -> Result<(), String> {
        let mut file = std::mem::take(&mut self.file);
        let saved = self.write(&mut file);
        self.file = file;
        self.follow_file();
        saved
    }

    /// Makes a change to the profiles and saves it, all or nothing. `change` works on a copy,
    /// which becomes the profiles in memory only once it is saved: a refused change or a failed
    /// save leaves them as they were, so a later save cannot write half of this one.
    pub fn edit<T, E>(&mut self, change: impl FnOnce(&mut ConnectionsFile) -> Result<T, E>) -> Result<T, EditError<E>> {
        let mut draft = self.file.clone();
        let out = change(&mut draft).map_err(EditError::Refused)?;
        self.write(&mut draft).map_err(EditError::Unsaved)?;
        let answered = self.opening_answered();
        self.file = draft;
        self.follow_file();
        // What the file still opens is what the user has declined, less what this set.
        if answered {
            self.decline_file();
        }
        Ok(out)
    }

    /// Writes `file` to the profiles' path, on the terms [`Connections::save`] gives.
    fn write(&mut self, file: &mut ConnectionsFile) -> Result<(), String> {
        if let Some(e) = &self.load_error {
            return Err(self.unreadable(e));
        }
        if self.changed_on_disk() {
            return Err(format!("{} changed on disk since it was read: it is read again when the window gets the focus, then save again", self.path.display()));
        }
        if let Some(dir) = self.path.parent() {
            kvero_platform::paths::create_private_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        file.save(&self.path).map_err(|e| format!("cannot save {}: {e}", self.path.display()))?;
        self.seen = Seen::of(&self.path, file.to_toml().as_bytes());
        Ok(())
    }

    /// The file's profiles, held to what the user agreed an MCP client may do: what the
    /// Connections view, the forms, a group's MCP menu and the upload's targets take.
    pub fn profiles(&self) -> &[Connection] {
        &self.all[..self.file.connections().len()]
    }

    /// The profiles and the connections the Azure view built, Local not among them: what the
    /// engine, the MCP hub and the tabs following a change take.
    pub fn all(&self) -> &[Connection] {
        &self.all
    }

    /// A connection by id: a profile, a built one, or Local.
    pub fn get(&self, id: &str) -> Option<Connection> {
        if id == LOCAL_CONNECTION_ID {
            return Some(local_connection());
        }
        self.find(id).cloned()
    }

    /// The connection that stands for `id` now, for what was kept by it (a closed tab, a line of
    /// the history): itself, or the profile a listed resource was saved as since, when its
    /// listed connection is no longer built.
    pub fn standing_for(&self, id: &str) -> Option<Connection> {
        self.get(id).or_else(|| self.get(self.built(id)?.saved_as.as_deref()?))
    }

    /// A profile or built connection by id, Local not.
    pub fn find(&self, id: &str) -> Option<&Connection> {
        self.index.get(id).map(|&i| &self.all[i])
    }

    /// Where the Azure view set its built connections' scripts, for the engine to keep the
    /// user's word by (`Command::SetConfig`).
    pub fn script_scopes(&self) -> Vec<(String, azure::ScriptScope)> {
        let built = self.azure.iter().flat_map(|a| &a.built.conns).filter(|c| c.built);
        built.filter_map(|c| Some((c.conn.id.clone(), c.before_scope.clone()?))).collect()
    }

    /// The built connection `id` with what the Azure view knows of it.
    pub fn built(&self, id: &str) -> Option<&AzConn> {
        self.at(*self.listed.get(id)?).map(|(_, c)| c)
    }

    /// The listed connection at a place of `listed` or `saved`, with its cloud.
    fn at(&self, (cloud, conn): (usize, usize)) -> Option<(&AzureCloud, &AzConn)> {
        let a = self.azure.get(cloud)?;
        Some((a, a.built.conns.get(conn)?))
    }

    /// What the Azure view knows of the resource whose row opens `id`: the listed connection
    /// `id`, or the one the profile `id` names.
    pub fn listed(&self, id: &str) -> Option<&AzConn> {
        self.built(id).or_else(|| self.at(*self.saved.get(id)?).map(|(_, c)| c))
    }

    /// Where the Azure view shows the built connection `id`: its tenant, subscription, resource
    /// group and server, by name.
    pub fn azure_path(&self, id: &str) -> Option<String> {
        let (a, c) = self.at(*self.listed.get(id)?)?;
        let item = &a.listing.entries.get(c.entry)?.item;
        let sub = a.listing.subscription(&item.subscription);
        let tenant = sub.and_then(|s| a.listing.tenant(&s.sub.tenant)).map(|t| t.label());
        let words = [tenant, sub.map(|s| s.sub.name.as_str()), Some(item.resource_group.as_str()), item.server.as_deref()];
        Some(words.into_iter().flatten().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "))
    }

    /// The Azure view of `cloud`, if `connections.toml` sets it up.
    pub fn azure(&self, cloud: Cloud) -> Option<&AzureCloud> {
        self.azure.iter().find(|a| a.listing.cloud == cloud)
    }

    /// Reads the listing each set-up cloud keeps in `dir` (a damaged or missing one is an empty
    /// listing), to build their connections before the first `SetConfig` and the restore.
    pub fn read_azure(&mut self, dir: Option<PathBuf>) {
        self.azure_dir = dir;
        self.azure.clear();
        self.follow_file();
    }

    /// The clouds set up in the file are those with a view: one set up since is read from its
    /// cache, one no longer set up goes with its connections. The built ones are not built
    /// again here: [`Connections::build_azure`] follows, when the tabs say which ids they use.
    fn follow_file(&mut self) {
        self.follow_agreed();
        let clouds: Vec<Cloud> = self.file.azure_clouds().iter().map(|c| c.cloud).collect();
        self.azure.retain(|a| clouds.contains(&a.listing.cloud));
        for cloud in clouds {
            if self.azure(cloud).is_none() {
                let listing =
                    self.azure_file(cloud).and_then(|p| std::fs::read_to_string(p).ok()).map_or_else(|| Listing::new(cloud), |t| Listing::decode(&t, cloud));
                self.azure.push(AzureCloud { listing, built: Built::default() });
            }
        }
        self.merge();
    }

    /// Where `cloud`'s listing is kept.
    fn azure_file(&self, cloud: Cloud) -> Option<PathBuf> {
        self.azure_dir.as_ref().map(|d| d.join(format!("{}.json", azure::cloud_key(cloud))))
    }

    /// Builds every cloud's connections again from its listing and `[azure.<cloud>]`. `used`
    /// says which ids a tab or pin uses: those stay built when a profile names their resource.
    pub fn build_azure(&mut self, used: &dyn Fn(&str) -> bool) {
        let reserved = [kvero_engine::local_connection().name];
        let reserved: Vec<&str> = reserved.iter().map(String::as_str).collect();
        for a in &mut self.azure {
            a.built = azure::build(&a.listing, self.file.azure(a.listing.cloud), self.file.connections(), &reserved, used);
            #[cfg(feature = "testing")]
            if let Some((url, ca)) = &self.test_endpoint {
                for c in a.built.conns.iter_mut().filter(|c| c.conn.engine == kvero_core::driver::Engine::AzureLogs) {
                    c.conn.endpoint = Some(url.clone());
                    c.conn.tls_ca = Some(ca.clone());
                }
            }
        }
        self.hold_listed(&reserved, used);
        self.merge();
    }

    /// The built Azure Monitor Logs connections reach `url`, checked against the CA in `ca`:
    /// a test's fake server.
    #[cfg(feature = "testing")]
    pub fn reach_azure_at(&mut self, url: String, ca: String) {
        self.test_endpoint = Some((url, ca));
    }

    /// `all` and the indexes from the profiles and the built connections as they are.
    fn merge(&mut self) {
        self.all.clear();
        self.all.extend(self.file.connections().iter().cloned());
        self.hold_profiles();
        for a in &self.azure {
            self.all.extend(a.built.conns.iter().filter(|c| c.built).map(|c| c.conn.clone()));
        }
        self.index = self.all.iter().enumerate().map(|(i, c)| (c.id.clone(), i)).collect();
        (self.listed, self.saved) = (HashMap::new(), HashMap::new());
        for (a, cloud) in self.azure.iter().enumerate() {
            for (i, c) in cloud.built.conns.iter().enumerate() {
                // The first of a profile that names two, as the tree has them in order.
                self.listed.entry(c.conn.id.clone()).or_insert((a, i));
                if let Some(p) = &c.saved_as {
                    self.saved.entry(p.clone()).or_insert((a, i));
                }
            }
        }
    }

    /// What `az account list` gave for `cloud`'s view. Nothing is built again here.
    pub fn azure_accounts(&mut self, cloud: Cloud, accounts: AzAccounts, now: Stamp) {
        if let Some(a) = self.azure.iter_mut().find(|a| a.listing.cloud == cloud) {
            a.listing.apply_accounts(accounts, now);
        }
    }

    /// A part of `cloud`'s listing answered. Nothing is built again here.
    pub fn azure_part(&mut self, cloud: Cloud, part: PartAnswer, now: Stamp) {
        if let Some(a) = self.azure.iter_mut().find(|a| a.listing.cloud == cloud) {
            a.listing.apply(part, now);
        }
    }

    /// A listing of `cloud` is over: what is gone for good is dropped (unless `used`), and the
    /// listing is kept for the next start. The error says why it could not be written.
    pub fn azure_done(&mut self, cloud: Cloud, now: Stamp, used: &dyn Fn(&str) -> bool) -> Result<(), String> {
        let path = self.azure_file(cloud);
        let Some(a) = self.azure.iter_mut().find(|a| a.listing.cloud == cloud) else { return Ok(()) };
        let kept: HashSet<&str> = a.built.conns.iter().filter(|c| c.saved_as.is_some() && c.built).map(|c| c.conn.id.as_str()).collect();
        let cloud_of = a.listing.cloud;
        a.listing.drop_gone(now, |e| azure::item_id(cloud_of, &e.item).is_some_and(|id| used(&id) || kept.contains(id.as_str())));
        let Some(path) = path else { return Ok(()) };
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent() {
            kvero_platform::paths::create_private_dir(dir).map_err(fail)?;
        }
        kvero_platform::paths::replace(&path, a.listing.encode().as_bytes(), kvero_platform::paths::NewFile::Private).map_err(fail)
    }

    /// `id` was opened: first in the recent list, which is saved (ids only, nothing else).
    pub fn touch(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(RECENT);
        if let Some(p) = &self.recent_path {
            if let Some(dir) = p.parent() {
                let _ = kvero_platform::paths::create_private_dir(dir);
            }
            if let Ok(mut f) = kvero_platform::paths::open_private_file(p, true) {
                let _ = f.write_all(self.recent.join("\n").as_bytes());
            }
        }
    }

    /// The switcher's items, most recent first, then the others in file order, and the id of
    /// each. An item shows the connection's name, its environment, its engine and where its
    /// database is, each in a column; the group is matched but not shown, as the sidebar shows
    /// it and it often only repeats the environment.
    pub fn switcher_items(&self, theme: &Theme) -> (Vec<PaletteItem>, Vec<String>) {
        // A hidden subscription's or resource's connection is built but not offered, nor one a
        // profile names, which is offered as that profile.
        let mut all: Vec<Connection> = self.all.iter().filter(|c| self.built(&c.id).is_none_or(|b| !b.hidden && b.saved_as.is_none())).cloned().collect();
        all.push(local_connection());
        let recent: HashMap<&str, usize> = self.recent.iter().enumerate().rev().map(|(i, id)| (id.as_str(), i)).collect();
        let rank = |c: &Connection| recent.get(c.id.as_str()).copied().unwrap_or(usize::MAX);
        // A stable sort keeps the file order among those never opened.
        all.sort_by_key(rank);
        let items = all
            .iter()
            .map(|c| {
                // Azure Monitor Logs has no host or database: it is found by its target's kind and ID.
                let target = c.azure_target();
                // A listed resource is matched by where the Azure view shows it, as a profile by
                // its group.
                let path = self.azure_path(&c.id);
                let extra = [
                    c.group.as_deref(),
                    path.as_deref(),
                    c.host.as_deref(),
                    c.database.as_deref(),
                    target.as_ref().map(|t| t.label()),
                    target.as_ref().map(|t| t.id()),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
                // The environment as a word on its tint, not only as the dot's colour.
                let look = look(theme, c);
                let tag = look.word.zip(look.colors).map(|(w, e)| (w.to_string(), e.tinted()));
                PaletteItem { color: Some(look.dot(theme.fg_faint)), extra, tag, kind: look.engine.to_string(), ..PaletteItem::new(&c.name, &location(c)) }
            })
            .collect();
        (items, all.into_iter().map(|c| c.id).collect())
    }

    /// The host aliases of `~/.ssh/config`, read as a connection reads it: as this machine's
    /// user, with its home folder and environment variables.
    pub fn ssh_aliases(&self) -> (Vec<String>, SshConfig) {
        let cfg = self.ssh_config.as_deref().and_then(|p| SshConfig::load(p, &kvero_ssh::SshEnv::from_system()).ok()).unwrap_or_default();
        (cfg.aliases(), cfg)
    }
}

/// The problem of a port field's text, if it is no port: the profile read from the form leaves
/// such a port out, and would then connect to the default without a word.
fn port_problem<B: Copy>(form: &Form<B>, i: usize) -> Option<&'static str> {
    let v = form.value(i);
    if v.trim().is_empty() {
        return None;
    }
    match v.trim().parse::<u32>() {
        Ok(1..=65535) => None,
        _ => Some("a port is a number from 1 to 65535"),
    }
}

/// Shows `problems` at the fields `at` places them (errors where they stop saving, notes
/// where not) and a port that is no port, after clearing the messages of `cleared`. What fits
/// no field is the form's message; with nothing such, the message is `intro` again. Whether
/// any problem stops saving.
fn show_problems<B: Copy>(
    dialog: &mut FormDialog<B>,
    intro: &str,
    cleared: &[usize],
    port: Option<usize>,
    problems: &[Problem],
    at: impl Fn(&Problem) -> Option<usize>,
) -> bool {
    for &i in cleared {
        dialog.form.set_message(i, None, false);
    }
    let mut blocking = false;
    if let Some(i) = port
        && let Some(m) = port_problem(&dialog.form, i)
    {
        dialog.form.set_message(i, Some(m), true);
        blocking = true;
    }
    let mut loose = Vec::new();
    for p in problems {
        blocking |= p.severity == Severity::Skipped;
        match at(p) {
            Some(i) => dialog.form.set_message(i, Some(&p.message), p.severity == Severity::Skipped),
            None => loose.push(p.to_string()),
        }
    }
    dialog.message = if loose.is_empty() { intro.to_string() } else { loose.join("\n") };
    blocking
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::config::SshProfile;
    use kvero_core::driver::Engine;

    /// Two connection profiles and an SSH profile, for the forms' tests too.
    pub(super) fn file() -> ConnectionsFile {
        ConnectionsFile::parse(
            "[ssh.acme-jump]\nhost = \"jump.acme.example\"\n\n[[connection]]\nid = \"k3f9q2\"\nname = \"ACME ERP prod\"\ngroup = \"ACME\"\nenv = \"prod\"\nengine = \"mssql\"\nssh = \"acme-jump\"\nhost = \"10.0.4.12\"\nport = 1435\ndatabase = \"erp\"\n\n[[connection]]\nid = \"shop01\"\nname = \"shop-pg\"\nengine = \"postgres\"\nhost = \"db.shop\"\ndatabase = \"shop\"\n",
        )
        .unwrap()
    }

    /// The port shows when it is not the engine's default, after an IPv6 address in brackets;
    /// a host alone stays as written.
    #[test]
    fn host_and_port_of_a_profile() {
        let mut c = Connection::new(Engine::Postgres);
        c.host = Some("fd00::7".into());
        assert_eq!(host_port(&c), "fd00::7");
        c.port = Some(5432);
        assert_eq!(host_port(&c), "fd00::7");
        c.port = Some(6543);
        assert_eq!(host_port(&c), "[fd00::7]:6543");
        let mut c = Connection::new(Engine::Mssql);
        c.host = Some("fd00::7".into());
        c.instance = Some("SALES".into());
        assert_eq!(host_port(&c), "[fd00::7]\\SALES");
        c.host = Some("db.example".into());
        c.port = Some(1435);
        assert_eq!(host_port(&c), "db.example\\SALES:1435");
    }

    /// An Azure Monitor Logs connection is said by its target, having no host.
    #[test]
    fn azure_monitor_logs_by_its_target() {
        let f = ConnectionsFile::parse(
            "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n",
        )
        .unwrap();
        let c = &f.connections()[0];
        assert_eq!(describe(c), "azure-logs · Log Analytics aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        std::fs::write(&path, f.to_toml()).unwrap();
        let conns = Connections::load(path, None, None);
        let (items, _) = conns.switcher_items(&Theme::default());
        assert_eq!(items[0].extra, "Log Analytics aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
    }

    /// `local` is Local's id: a profile that has it is left out, as everything on that id runs on
    /// the scratch database.
    #[test]
    fn a_profile_cannot_take_locals_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        std::fs::write(&path, "[[connection]]\nid = \"local\"\nname = \"Shop\"\nengine = \"sqlite\"\ndatabase = \"/tmp/shop.db\"\n").unwrap();
        let conns = Connections::load(path, None, None);
        assert_eq!(conns.get(LOCAL_CONNECTION_ID).map(|c| c.name), Some("Local".to_string()));
        assert!(conns.profiles().is_empty() && conns.all().is_empty());
        assert_eq!(conns.switcher_items(&Theme::default()).1, [LOCAL_CONNECTION_ID]);
        let said: Vec<String> = conns.file.problems().iter().map(|p| p.to_string()).collect();
        assert!(matches!(said.as_slice(), [p] if p.contains("Kvero's own Local connection")), "{said:?}");
    }

    /// Recent first, then file order; the extra words carry group, host and database.
    #[test]
    fn switcher_by_recency() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        std::fs::write(&path, file().to_toml()).unwrap();
        let mut c = Connections::load(path.clone(), Some(dir.path().join("recent")), None);
        let (_, ids) = c.switcher_items(&Theme::default());
        assert_eq!(ids, ["k3f9q2", "shop01", "local"]);
        c.touch("shop01");
        let (items, ids) = c.switcher_items(&Theme::default());
        assert_eq!(ids, ["shop01", "k3f9q2", "local"]);
        assert_eq!(items[1].extra, "ACME 10.0.4.12 erp");
        assert_eq!(items[1].color, Some(Theme::default().red));
        // The engine in a column of its own; the detail is where the database is, without the
        // group, which is matched only.
        assert_eq!((items[1].kind.as_str(), items[1].secondary.as_str()), ("mssql", "10.0.4.12:1435 · erp"), "{:?}", items[1]);
        assert_eq!((items[2].kind.as_str(), items[2].secondary.as_str()), ("scratch", "pinned results"));
        // The recent list survives.
        let again = Connections::load(path.clone(), Some(dir.path().join("recent")), None);
        assert_eq!(again.recent, ["shop01"]);
        // Changed on disk, noticed and read again.
        assert!(!c.changed_on_disk());
        std::fs::write(&path, format!("{}\n[[connection]]\nid = \"new1\"\nname = \"new\"\nengine = \"sqlite\"\ndatabase = \"/tmp/x.db\"\n", file().to_toml()))
            .unwrap();
        assert!(c.changed_on_disk());
        c.reload().unwrap();
        assert_eq!(c.profiles().len(), 3);
    }

    /// B42: an edit by hand that keeps the file's size, made within the file system's timestamp
    /// resolution so that the modification time stays too, is seen, after a read and after a
    /// save of the app's own.
    #[test]
    fn an_edit_that_keeps_size_and_time_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        std::fs::write(&path, file().to_toml()).unwrap();
        let mut c = Connections::load(path.clone(), None, None);
        // Writes `from` replaced by `to`, of the same length, and puts the time back.
        let edit = |from: &str, to: &str| {
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(from.len(), to.len());
            std::fs::write(&path, text.replace(from, to)).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        };
        edit("shop-pg", "shop-PG");
        assert!(c.changed_on_disk(), "the same size and time, other bytes");
        c.reload().unwrap();
        assert_eq!(c.profiles()[1].name, "shop-PG");
        assert!(!c.changed_on_disk());

        c.edit(|f| f.update_connection(Connection { name: "shop-pq".into(), ..f.connection("shop01").unwrap().clone() })).unwrap();
        edit("shop-pq", "shop-pX");
        assert!(c.changed_on_disk(), "after a save");
        assert!(c.save().is_err(), "the hand edit is not undone");
    }

    /// A file that could not be read is read again once it can be, also when its stamp stayed
    /// (as when its mode is fixed): here a folder in its place, then a file of the same size and
    /// time.
    #[test]
    fn a_file_that_could_not_be_read_is_read_once_it_can_be() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.toml");
        std::fs::create_dir(&path).unwrap();
        let mut c = Connections::load(path.clone(), None, None);
        assert!(c.load_error.is_some());
        assert!(!c.changed_on_disk(), "nothing new to read");
        let before = std::fs::metadata(&path).unwrap();
        std::fs::remove_dir(&path).unwrap();
        // A comment as long as the folder's size: the same stamp, and a file that loads.
        std::fs::write(&path, "#".repeat(before.len() as usize)).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(before.modified().unwrap()).unwrap();
        assert_eq!(crate::files::stamp(&path), Some((before.modified().unwrap(), before.len())));
        assert!(c.changed_on_disk(), "readable now");
        c.reload().unwrap();
        assert!(c.load_error.is_none() && !c.changed_on_disk());
    }

    /// A change is made all or nothing: one refused part way, or one whose save fails, leaves
    /// the profiles in memory as they were, so the next save writes none of it.
    #[test]
    fn edits_are_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg").join("connections.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, file().to_toml()).unwrap();
        let mut c = Connections::load(path.clone(), None, None);
        let before = c.profiles().to_vec();
        let mut fresh = Connection::new(Engine::Sqlite);
        fresh.name = "Fresh".into();
        fresh.database = Some("/tmp/fresh.db".into());

        // Refused after a first part was made: the SSH profile added first is gone too.
        let refused = c.edit(|f| {
            f.add_ssh(SshProfile { name: "half".into(), host: "half".into(), ..SshProfile::default() })?;
            f.update_connection(Connection { id: "nope".into(), ..fresh.clone() })
        });
        assert!(matches!(refused, Err(EditError::Refused(_))), "{refused:?}");
        assert!(c.file.ssh_profile("half").is_none());

        // The save fails, as the file changed on disk: the new profile is not kept in memory. The
        // file is written again with the same bytes, so only a new modification time tells it.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, file().to_toml()).unwrap();
        let unsaved = c.edit(|f| f.add_connection(fresh.clone()));
        assert!(matches!(unsaved, Err(EditError::Unsaved(_))), "{unsaved:?}");
        assert_eq!(c.profiles(), before);

        // Read again, the next save writes only what is in the file.
        assert_eq!(c.prepare_write(), Ok(true));
        c.save().unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("Fresh") && !saved.contains("half"), "{saved}");
        c.edit(|f| f.add_connection(fresh.clone())).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("Fresh"));
        assert_eq!(c.profiles().len(), before.len() + 1);
    }

    /// A file that does not parse is never saved over, nor is one edited by hand since it was
    /// read: it is read again first, and the save keeps the edit.
    #[test]
    fn saving_never_replaces_what_it_did_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg").join("connections.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let broken = format!("{}\n[[connection]\nid = \"oops", file().to_toml());
        std::fs::write(&path, &broken).unwrap();
        let mut c = Connections::load(path.clone(), None, None);
        assert!(c.load_error.is_some() && c.profiles().is_empty());
        let mut new = Connection::new(Engine::Sqlite);
        new.name = "Fresh".into();
        new.database = Some("/tmp/fresh.db".into());
        assert!(c.prepare_write().is_err());
        c.file.add_connection(new.clone()).unwrap();
        let e = c.save().unwrap_err();
        assert!(e.contains("cannot be read"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken, "the file is as the user left it");

        // Fixed by hand: read again, and saving adds to it.
        std::fs::write(&path, file().to_toml()).unwrap();
        assert_eq!(c.prepare_write(), Ok(true));
        assert_eq!(c.profiles().len(), 2);
        c.file.add_connection(new.clone()).unwrap();
        c.save().unwrap();
        assert!(c.all().iter().any(|c| c.name == "Fresh"), "what the engine and the switcher take follows the file");
        // Edited by hand again: a save without reading it first is refused, one after keeps it.
        let edited = std::fs::read_to_string(&path).unwrap().replace("shop-pg", "shop-pg renamed");
        std::fs::write(&path, &edited).unwrap();
        assert!(c.save().is_err(), "the hand edit is not undone");
        assert_eq!(c.prepare_write(), Ok(true));
        c.save().unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("shop-pg renamed") && saved.contains("Fresh"), "{saved}");
        if let Some(m) = kvero_platform::paths::mode(path.parent().unwrap()) {
            assert_eq!(m, 0o700, "the config folder is the user's alone");
        }
    }
}
