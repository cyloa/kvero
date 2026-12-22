//! `connections.toml`: its shape, the ids of its connections, edits, and saving.
//!
//! The document is the one source of truth. Every edit changes only the document and then reads
//! the profiles from it again, so what the app sees is always what a save writes.

use std::io;
use std::path::{Path, PathBuf};

use kvero_platform::paths::{self, NewFile};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, TableLike};

use crate::driver::{DbError, Stage, TimeRange};

use super::azure::{self, AzField, AzScope, AzValue, CloudConfig};
use super::endpoint::endpoint_problem;
use super::fields::{put, read_connection, read_script, read_ssh, run_problem, write_script, write_ssh};
use super::model::{
    Cloud, ConnField, Connection, DbAuth, ENTRA_NEEDS_A_NAME, JumpError, LOCAL_ID, MAX_SCRIPT_TIMEOUT, MAX_WAIT, Reach, Script, ScriptField, SshField,
    SshProfile, TlsMode, generate_id, is_ip_address, jump_chain, no_script, no_ssh_profile, valid_guid, valid_id, valid_tenant,
};
use super::{ConfigError, Field, Problem, Severity, Subject, parse_doc, read_file};

/// `connections.toml`: the document, and the SSH profiles, scripts and connections read from it.
#[derive(Clone, Debug, Default)]
pub struct ConnectionsFile {
    doc: DocumentMut,
    /// What `doc` holds, read again after every edit.
    model: Model,
    /// Ids were generated for hand-written entries on reading, and a save should write them.
    dirty: bool,
}

/// The profiles `connections.toml` holds, read from its document.
#[derive(Clone, Debug, Default)]
struct Model {
    ssh: Vec<SshProfile>,
    scripts: Vec<Script>,
    connections: Vec<Connection>,
    /// Where each of `connections` is in the file's `connection` array, by the same index.
    tables: Vec<usize>,
    problems: Vec<Problem>,
    /// Why the connections can't be written back: `connection` is in the file, but not as
    /// `[[connection]]` tables or an inline array of tables (a single `[connection]`, a string,
    /// an array holding something else). Writing to it would replace what the user wrote.
    connection_shape: Option<Problem>,
    /// The same for `ssh`, which must be a table of `[ssh.<name>]` tables (not `[[ssh]]`).
    ssh_shape: Option<Problem>,
    /// The same for `script`, a table of `[script.<name>]` tables.
    script_shape: Option<Problem>,
    /// The Azure view's tables, `[azure.<cloud>]` and those under them.
    azure: Vec<CloudConfig>,
    /// The same for `azure`, a table of `[azure.<cloud>]` tables.
    azure_shape: Option<Problem>,
}

/// Tables by their names, as `[ssh.<name>]` and `[script.<name>]` hold them.
type Named<'d> = Vec<(&'d str, &'d dyn TableLike)>;

/// The tables of `connections.toml` that hold profiles, and what is wrong with its shape.
struct Shapes<'d> {
    ssh: Named<'d>,
    scripts: Named<'d>,
    /// Each connection table, with its position in the `connection` array.
    connections: Vec<(usize, &'d dyn TableLike)>,
    problems: Vec<Problem>,
    connection_shape: Option<Problem>,
    ssh_shape: Option<Problem>,
    script_shape: Option<Problem>,
    azure: Option<&'d Item>,
}

/// Named tables (`[ssh.<name>]`, `[script.<name>]`) under the entry `key` at the top of the
/// file: each with its name, a problem for each that is not a table, and the problem that
/// stops writes when the entry itself is not a table. `subject` names one of them.
fn named_tables<'d>(item: &'d Item, key: &str, what: &str, subject: fn(String) -> Subject) -> (Named<'d>, Vec<Problem>, Option<Problem>) {
    let Some(t) = item.as_table_like() else {
        let p = Problem::at(
            &Subject::File,
            Field::Other(key.into()),
            format!("expected [{key}.<name>] tables; {what} can't be saved until it is fixed"),
            Severity::Skipped,
        );
        return (Vec::new(), vec![p.clone()], Some(p));
    };
    let mut tables = Vec::new();
    let mut problems = Vec::new();
    for (name, item) in t.iter() {
        match item.as_table_like() {
            Some(pt) => tables.push((name, pt)),
            None => problems.push(Problem::new(&subject(name.to_string()), None, format!("expected a table [{key}.<name>]"), Severity::Skipped)),
        }
    }
    (tables, problems, None)
}

/// Finds the tables of SSH profiles and connections, and reports entries of a shape that holds
/// none: what the user wrote there is ignored, and refused as a place to write to.
fn read_shapes(doc: &DocumentMut) -> Shapes<'_> {
    let mut s = Shapes {
        ssh: Vec::new(),
        scripts: Vec::new(),
        connections: Vec::new(),
        problems: Vec::new(),
        connection_shape: None,
        ssh_shape: None,
        script_shape: None,
        azure: None,
    };
    for (key, item) in doc.iter() {
        match key {
            "ssh" => {
                let (tables, problems, shape) = named_tables(item, "ssh", "SSH profiles", Subject::Ssh);
                (s.ssh, s.ssh_shape) = (tables, shape);
                s.problems.extend(problems);
            }
            "script" => {
                let (tables, problems, shape) = named_tables(item, "script", "scripts", Subject::Script);
                (s.scripts, s.script_shape) = (tables, shape);
                s.problems.extend(problems);
            }
            "connection" => {}
            "azure" => s.azure = Some(item),
            other => {
                s.problems.push(Problem::at(&Subject::File, Field::Other(other.into()), "unknown entry, ignored", Severity::Warning));
            }
        }
    }

    let cannot_save = "connections can't be saved until it is fixed";
    match doc.get("connection") {
        None => {}
        Some(Item::ArrayOfTables(a)) => s.connections = a.iter().map(|t| t as &dyn TableLike).enumerate().collect(),
        Some(item) => match item.as_array() {
            // An inline array of tables only was made `[[connection]]` tables on parsing, so
            // this one is empty or holds something else as well. Its tables are read.
            Some(arr) => {
                for (i, v) in arr.iter().enumerate() {
                    match v.as_inline_table() {
                        Some(t) => s.connections.push((i, t)),
                        None => {
                            let p = Problem::new(
                                &Subject::Connection(format!("#{}", i + 1)),
                                None,
                                format!("expected a table {{ name = …, … }}; {cannot_save}"),
                                Severity::Skipped,
                            );
                            s.problems.push(p.clone());
                            s.connection_shape.get_or_insert(p);
                        }
                    }
                }
            }
            None => {
                let p =
                    Problem::at(&Subject::File, Field::Other("connection".into()), format!("expected [[connection]] tables; {cannot_save}"), Severity::Skipped);
                s.problems.push(p.clone());
                s.connection_shape = Some(p);
            }
        },
    }
    s
}

/// Reads the profiles from their tables: each one's fields, then what needs them all (ids used
/// twice, missing SSH profiles and scripts, jump hosts in a loop).
fn read_tables(shapes: Shapes) -> Model {
    let mut problems = shapes.problems;
    let mut scripts = Vec::new();
    for (name, t) in shapes.scripts {
        let (s, probs) = read_script(name, t);
        problems.extend(probs);
        scripts.extend(s);
    }
    let mut ssh = Vec::new();
    for (name, t) in shapes.ssh {
        let (p, probs) = read_ssh(name, t);
        problems.extend(probs);
        if let Some(p) = &p
            && let Some(problem) = missing_script(&scripts, &Subject::Ssh(p.name.clone()), SshField::Before, p.before.as_deref(), Severity::Warning)
        {
            problems.push(problem);
        }
        ssh.extend(p);
    }

    let written: Vec<&str> = shapes.connections.iter().filter_map(|(_, t)| table_id(*t)).collect();
    let mut connections: Vec<Connection> = Vec::new();
    let mut tables = Vec::new();
    for (i, (at, t)) in shapes.connections.into_iter().enumerate() {
        let Some(mut c) = connection_in(i, t, &mut problems) else { continue };
        if c.id.is_empty() {
            let taken: Vec<&str> = written.iter().copied().chain(connections.iter().map(|c| c.id.as_str())).collect();
            c.id = stand_in_id(at, &taken);
        } else if connections.iter().any(|o| o.id == c.id) {
            problems.push(Problem::at(&c.subject(), ConnField::Id, format!("\"{}\" is used by another connection", c.id), Severity::Skipped));
            continue;
        }
        if let Some(s) = &c.ssh
            && !ssh.iter().any(|p: &SshProfile| &p.name == s)
        {
            problems.push(Problem::at(&c.subject(), ConnField::Ssh, no_ssh_profile(s), Severity::Warning));
        }
        // Kept, as the script may still be added; it does not connect until then.
        if let Some(problem) = missing_script(&scripts, &c.subject(), ConnField::Before, c.before.as_deref(), Severity::Warning) {
            problems.push(problem);
        }
        connections.push(c);
        tables.push(at);
    }

    let mut looping = Vec::new();
    for p in &ssh {
        if let Some(problem) = check_jump(&ssh, p) {
            if problem.severity == Severity::Skipped {
                looping.push(p.name.clone());
            }
            problems.push(problem);
        }
    }
    ssh.retain(|p| !looping.contains(&p.name));
    let azure = shapes.azure.map(azure::read_azure).unwrap_or_default();
    problems.extend(azure.problems);
    let ssh_names: Vec<&str> = ssh.iter().map(|p| p.name.as_str()).collect();
    let script_names: Vec<&str> = scripts.iter().map(|s| s.name.as_str()).collect();
    problems.extend(azure::missing_names(&azure.clouds, &ssh_names, &script_names));
    Model {
        ssh,
        scripts,
        connections,
        tables,
        problems,
        connection_shape: shapes.connection_shape,
        ssh_shape: shapes.ssh_shape,
        script_shape: shapes.script_shape,
        azure: azure.clouds,
        azure_shape: azure.shape,
    }
}

/// The problem with `before`, `field` of `subject`, when it names a script `scripts` does not
/// have.
fn missing_script(scripts: &[Script], subject: &Subject, field: impl Into<Field>, before: Option<&str>, severity: Severity) -> Option<Problem> {
    let name = before?;
    (!scripts.iter().any(|s| s.name == name)).then(|| Problem::at(subject, field, no_script(name), severity))
}

/// The connection the `index`th table holds, unless it is broken; its problems go to `problems`.
fn connection_in(index: usize, t: &dyn TableLike, problems: &mut Vec<Problem>) -> Option<Connection> {
    let (c, probs) = read_connection(index, t);
    problems.extend(probs);
    let c = c?;
    let checked = check_connection(&c);
    let skip = checked.iter().any(|p| p.severity == Severity::Skipped);
    problems.extend(checked);
    (!skip).then_some(c)
}

/// The id a connection table names, as written.
fn table_id(t: &dyn TableLike) -> Option<&str> {
    t.get(ConnField::Id.key()).and_then(Item::as_str).map(str::trim)
}

/// Gives each `[[connection]]` table that reads as a connection but has no id (a hand-written
/// entry) a new one, first in the table where a person reading the file expects it. Whether it
/// gave any: a save should then write them, so they stay what the keyring and history use.
fn backfill_ids(doc: &mut DocumentMut) -> bool {
    let Some(arr) = doc.get_mut("connection").and_then(Item::as_array_of_tables_mut) else { return false };
    let mut taken: Vec<String> = arr.iter().filter_map(|t| table_id(t)).map(str::to_string).collect();
    let mut gave = false;
    for (i, t) in arr.iter_mut().enumerate() {
        if !connection_in(i, &*t, &mut Vec::new()).is_some_and(|c| c.id.is_empty()) {
            continue;
        }
        let id = generate_id(&taken.iter().map(String::as_str).collect::<Vec<_>>());
        t.insert(ConnField::Id.key(), toml_edit::value(id.as_str()));
        let rank = |k: &toml_edit::Key| if k.get() == ConnField::Id.key() { 0 } else { 1 };
        t.sort_values_by(|a, _, b, _| rank(a).cmp(&rank(b)));
        taken.push(id);
        gave = true;
    }
    gave
}

/// The id of a connection in a place no id can be written to (an inline array that also holds
/// something else): made from its position `at`, so it is the same on every read, and unlike
/// every id in `taken`.
fn stand_in_id(at: usize, taken: &[&str]) -> String {
    let base = format!("entry-{}", at + 1);
    let mut id = base.clone();
    let mut n = 1;
    while taken.contains(&id.as_str()) {
        n += 1;
        id = format!("{base}-{n}");
    }
    id
}

/// Field checks that need nothing but the connection itself.
fn check_connection(c: &Connection) -> Vec<Problem> {
    let s = c.subject();
    let mut problems = Vec::new();
    if c.id == LOCAL_ID {
        problems.push(Problem::at(
            &s,
            ConnField::Id,
            format!("\"{LOCAL_ID}\" is Kvero's own Local connection; give the profile another id"),
            Severity::Skipped,
        ));
    }
    if c.name.trim().is_empty() {
        problems.push(Problem::at(&s, ConnField::Name, "missing", Severity::Skipped));
    }
    if c.port == Some(0) {
        problems.push(Problem::at(&s, ConnField::Port, "must be a port between 1 and 65535", Severity::Skipped));
    }
    if let Some(w) = c.wait
        && !(1..=MAX_WAIT).contains(&w)
    {
        problems.push(Problem::at(&s, ConnField::Wait, format!("must be between 1 and {MAX_WAIT} seconds"), Severity::Skipped));
    }
    if let Some(t) = c.timespan
        && TimeRange::parse(&t.key()) != Some(t)
    {
        problems.push(Problem::at(&s, ConnField::Timespan, "not a valid time range", Severity::Skipped));
    }
    // What the profile names that its engine has no use for is warned about. A script before
    // connecting stops the entry: one that was meant to open the way would be skipped without a
    // word.
    let mut rest = c.clone();
    for field in ConnField::ALL {
        if !c.engine.uses(field) && rest.leave_out(field) {
            if field == ConnField::Tls && matches!(c.engine.reach(), Reach::Https { .. }) {
                if c.tls != Some(TlsMode::Verify) {
                    problems.push(Problem::at(
                        &s,
                        field,
                        format!("{} always checks the certificate (against tls_ca, if set); it is not used", c.engine.label()),
                        Severity::Warning,
                    ));
                }
                continue;
            }
            let problem = if field == ConnField::Before {
                Problem::at(&s, field, format!("{} has no network step to run a script before; leave before out", c.engine.label()), Severity::Skipped)
            } else {
                Problem::at(&s, field, format!("not used by {}", c.engine.label()), Severity::Warning)
            };
            problems.push(problem);
        }
    }
    match c.engine.reach() {
        Reach::File if c.database.is_none() => {
            problems.push(Problem::at(&s, ConnField::Database, "missing; the path of the SQLite file", Severity::Skipped));
        }
        Reach::Server { .. } if c.host.as_deref().is_none_or(|h| h.trim().is_empty()) => {
            problems.push(Problem::at(&s, ConnField::Host, "missing; the database host as seen from the SSH host", Severity::Skipped));
        }
        _ => {}
    }
    // The Browser answers over UDP, and SSH forwards only TCP.
    if c.instance().is_some() && c.ssh.is_some() && c.port.is_none() {
        problems.push(Problem::at(
            &s,
            ConnField::Port,
            "missing; behind SSH the SQL Server Browser cannot be asked for the instance's port",
            Severity::Skipped,
        ));
    }
    if !c.engine.logins().contains(&c.auth) {
        let (message, severity) = match c.engine.reach() {
            Reach::Https { .. } => ("Azure Monitor Logs signs in through the Azure CLI only: auth = \"entra-cli\"", Severity::Skipped),
            _ if c.auth == DbAuth::Windows => ("only SQL Server has a Windows login; the server's own login is used", Severity::Warning),
            _ => ("only SQL Server and Azure Monitor Logs have an Entra ID login; the server's own login is used", Severity::Warning),
        };
        problems.push(Problem::at(&s, ConnField::Auth, message, severity));
    }
    problems.extend(unusable(c).into_iter().map(|u| Problem::at(&s, u.field, u.message, u.severity)));
    if c.auth().is_entra() && c.tenant.as_deref().is_some_and(|t| !valid_tenant(t)) {
        problems.push(Problem::at(&s, ConnField::Tenant, "a domain or a GUID: letters, digits, '.' and '-' only", Severity::Warning));
    }
    if c.auth() == DbAuth::EntraCli && c.subscription.as_deref().is_some_and(|t| !valid_guid(t.trim())) {
        problems.push(Problem::at(&s, ConnField::Subscription, "a subscription's ID, a GUID; the login is refused until it is fixed", Severity::Warning));
    }
    problems
}

/// What stops a profile from connecting at all, found from the profile alone ([`unusable`]).
struct Unusable {
    field: ConnField,
    /// The stage of a connect that refuses it.
    stage: Stage,
    message: String,
    /// What the reader does with the profile: an Entra ID login's TLS mode is only warned
    /// about, as the form sets it to `verify` when the profile is edited (PLAN-ENTRA section 5).
    severity: Severity,
}

/// What stops `c` from connecting at all, in the order a connect meets it: an Entra ID login
/// that would not check the server's certificate, or names it by an address the certificate
/// and Azure's gateway do not go by; an Azure Monitor Logs profile without exactly one target,
/// by a GUID (PLAN-APPINSIGHTS section 8), or whose endpoint the token must not go to
/// ([`endpoint_problem`]). The reader and the form refuse these; [`connect_check`] refuses them
/// again where a connect starts.
fn unusable(c: &Connection) -> Vec<Unusable> {
    let mut found = Vec::new();
    let mut refuse = |field: ConnField, stage: Stage, message: String| found.push(Unusable { field, stage, message, severity: Severity::Skipped });
    match c.engine.reach() {
        // A token opens every database its account can reach, so it only goes to a server whose
        // certificate was checked.
        Reach::Server { .. } if c.auth().is_entra() => {
            if c.tls() != TlsMode::Verify {
                let message = "an Entra ID login always checks the certificate; set tls = \"verify\" or the login is refused".to_string();
                found.push(Unusable { field: ConnField::Tls, stage: Stage::Tls, message, severity: Severity::Warning });
            }
            if c.host.as_deref().is_some_and(is_ip_address) {
                found.push(Unusable { field: ConnField::Host, stage: Stage::Tls, message: ENTRA_NEEDS_A_NAME.to_string(), severity: Severity::Skipped });
            }
        }
        Reach::Https { .. } => {
            fn named(s: &Option<String>) -> Option<&str> {
                s.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
            let (app, ws) = (named(&c.app_id), named(&c.workspace));
            if app.is_none() && ws.is_none() {
                let missing = "missing; an App Insights resource's Application ID (app_id), or a Log Analytics workspace ID (workspace)";
                refuse(ConnField::AppId, Stage::Driver, missing.to_string());
            } else if app.is_some() && ws.is_some() {
                refuse(ConnField::Workspace, Stage::Driver, "app_id names the target already; give app_id or workspace, not both".to_string());
            }
            for (field, id) in [(ConnField::AppId, app), (ConnField::Workspace, ws)] {
                if id.is_some_and(|id| !valid_guid(id)) {
                    refuse(field, Stage::Driver, "not an ID: a GUID such as aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".to_string());
                }
            }
            if let Some(why) = c.endpoint.as_deref().and_then(|e| endpoint_problem(e, c.cloud, c.ssh.as_deref())) {
                refuse(ConnField::Endpoint, Stage::Tcp, why);
            }
        }
        Reach::Server { .. } | Reach::File => {}
    }
    found
}

/// Refuses a connect of `c` that could never work, or whose token could go where it must not,
/// before anything is sent: the first of what the reader and the form refuse such a profile
/// for (an Entra ID login that would not check the certificate or names no host; an Azure
/// Monitor Logs profile without exactly one target by a GUID, or whose endpoint the token must
/// not go to), at the stage that would refuse it. The drivers ask it where they start, as a
/// connection reaches them by other ways too: a connection test sends the form as it is, and
/// the reader keeps an Entra ID login whose TLS mode it only warns about.
pub fn connect_check(c: &Connection) -> Result<(), DbError> {
    match unusable(c).into_iter().next() {
        Some(u) => {
            let message = match u.field {
                ConnField::AppId | ConnField::Workspace if u.message.starts_with("missing;") || u.message.starts_with("not an ID") => {
                    format!("{}: {}", u.field.key(), u.message)
                }
                ConnField::Endpoint => format!("the endpoint cannot be used: {}", u.message),
                _ => u.message,
            };
            Err(DbError::new(u.stage, message))
        }
        None => Ok(()),
    }
}

/// What is wrong with the jump hosts of `p`, one of `all`, if anything. A loop skips the
/// profile, as nothing can connect through it; a jump to a profile that is missing is reported
/// and the profile kept, as that profile may still be added.
fn check_jump(all: &[SshProfile], p: &SshProfile) -> Option<Problem> {
    let e = jump_chain(all, &p.name).err()?;
    let severity = if matches!(e, JumpError::Loop(_)) { Severity::Skipped } else { Severity::Warning };
    Some(Problem::at(&Subject::Ssh(p.name.clone()), SshField::Jump, e.to_string(), severity))
}

/// The problems that stop a change, if any.
fn refuse(problems: Vec<Problem>) -> Result<(), Vec<Problem>> {
    let stopping: Vec<Problem> = problems.into_iter().filter(|p| p.severity == Severity::Skipped).collect();
    if stopping.is_empty() { Ok(()) } else { Err(stopping) }
}

impl ConnectionsFile {
    /// `~/.config/kvero/connections.toml`.
    pub fn default_path() -> PathBuf {
        kvero_platform::paths::config_dir().join("connections.toml")
    }

    /// Reads the file; a missing file is an empty configuration.
    pub fn load(path: &Path) -> Result<ConnectionsFile, ConfigError> {
        match read_file(path)? {
            Some(text) => ConnectionsFile::parse_at(&text, Some(path)),
            None => Ok(ConnectionsFile::default()),
        }
    }

    pub fn parse(text: &str) -> Result<ConnectionsFile, ConfigError> {
        ConnectionsFile::parse_at(text, None)
    }

    fn parse_at(text: &str, path: Option<&Path>) -> Result<ConnectionsFile, ConfigError> {
        let mut doc = parse_doc(text, path)?;
        // Connections written as an inline array (`connection = [{ … }, …]`) become
        // `[[connection]]` tables, the form that edits, removals and generated ids are written to.
        if let Some(item) = doc.get_mut("connection")
            && item.is_array()
        {
            let old = std::mem::take(item);
            *item = old.into_array_of_tables().map_or_else(|old| old, Item::ArrayOfTables);
            if let Some(mut key) = doc.as_table_mut().key_mut("connection") {
                // The spacing of `connection = ` does not belong in `[[connection]]`.
                key.fmt();
            }
        }
        let dirty = backfill_ids(&mut doc);
        let model = read_tables(read_shapes(&doc));
        Ok(ConnectionsFile { doc, model, dirty })
    }

    /// Reads the profiles from the document again, after an edit of it.
    fn reread(&mut self) {
        self.model = read_tables(read_shapes(&self.doc));
    }

    /// Every id in use: those in the file, and those the connections were given on reading.
    fn taken_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.model.connections.iter().map(|c| c.id.clone()).collect();
        if let Some(a) = self.doc.get("connection").and_then(Item::as_array_of_tables) {
            ids.extend(a.iter().filter_map(|t| table_id(t)).map(str::to_string));
        }
        ids
    }

    fn new_id(&self) -> String {
        let taken = self.taken_ids();
        generate_id(&taken.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// The position in the `connection` array of the connection loaded as `id`. A table skipped
    /// as broken (`port = 70000`) may carry the same id, and is neither changed nor removed in its
    /// place.
    fn table_of(&self, id: &str) -> Option<usize> {
        let i = self.model.connections.iter().position(|c| c.id == id)?;
        self.model.tables.get(i).copied()
    }

    /// Edits of connections are refused while `connection` has a shape they can't be written to.
    fn connections_writable(&self) -> Result<(), Vec<Problem>> {
        self.model.connection_shape.as_ref().map_or(Ok(()), |p| Err(vec![p.clone()]))
    }

    /// Edits of SSH profiles are refused while `ssh` has a shape they can't be written to.
    fn ssh_writable(&self) -> Result<(), Vec<Problem>> {
        self.model.ssh_shape.as_ref().map_or(Ok(()), |p| Err(vec![p.clone()]))
    }

    /// The `[[connection]]` array, made one if it is missing or an empty inline array. Any other
    /// shape is left as the user wrote it, and refused.
    fn doc_connections(&mut self) -> Result<&mut ArrayOfTables, Vec<Problem>> {
        self.connections_writable()?;
        let root = self.doc.as_table_mut();
        let item = root.entry("connection").or_insert(Item::ArrayOfTables(ArrayOfTables::new()));
        if item.as_array().is_some_and(|a| a.is_empty()) {
            *item = Item::ArrayOfTables(ArrayOfTables::new());
        }
        item.as_array_of_tables_mut()
            .ok_or_else(|| vec![Problem::at(&Subject::File, Field::Other("connection".into()), "expected [[connection]] tables", Severity::Skipped)])
    }

    /// The `[ssh]` table, made (implicit, so no empty header) if missing, and made a table if it
    /// was written inline. Any other shape is left as the user wrote it, and refused.
    fn doc_ssh(&mut self) -> Result<&mut Table, Vec<Problem>> {
        self.ssh_writable()?;
        let root = self.doc.as_table_mut();
        let item = root.entry("ssh").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        if item.is_inline_table() {
            let old = std::mem::take(item);
            *item = old.into_table().map_or_else(|old| old, Item::Table);
        }
        item.as_table_mut().ok_or_else(|| vec![Problem::at(&Subject::File, Field::Other("ssh".into()), "expected [ssh.<name>] tables", Severity::Skipped)])
    }

    /// The `[script]` table, made (implicit) if missing, as [`ConnectionsFile::doc_ssh`] makes
    /// `[ssh]`. Any other shape is left as the user wrote it, and refused.
    fn doc_scripts(&mut self) -> Result<&mut Table, Vec<Problem>> {
        if let Some(p) = &self.model.script_shape {
            return Err(vec![p.clone()]);
        }
        let root = self.doc.as_table_mut();
        let item = root.entry("script").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        });
        if item.is_inline_table() {
            let old = std::mem::take(item);
            *item = old.into_table().map_or_else(|old| old, Item::Table);
        }
        item.as_table_mut()
            .ok_or_else(|| vec![Problem::at(&Subject::File, Field::Other("script".into()), "expected [script.<name>] tables", Severity::Skipped)])
    }

    pub fn connections(&self) -> &[Connection] {
        &self.model.connections
    }

    pub fn ssh_profiles(&self) -> &[SshProfile] {
        &self.model.ssh
    }

    pub fn connection(&self, id: &str) -> Option<&Connection> {
        self.model.connections.iter().find(|c| c.id == id)
    }

    pub fn ssh_profile(&self, name: &str) -> Option<&SshProfile> {
        self.model.ssh.iter().find(|p| p.name == name)
    }

    pub fn scripts(&self) -> &[Script] {
        &self.model.scripts
    }

    pub fn script(&self, name: &str) -> Option<&Script> {
        self.model.scripts.iter().find(|s| s.name == name)
    }

    /// The Azure view's tables of every cloud the file names.
    pub fn azure_clouds(&self) -> &[CloudConfig] {
        &self.model.azure
    }

    /// The `[azure.<cloud>]` table: the view of `cloud` is set up when the file has one.
    pub fn azure(&self, cloud: Cloud) -> Option<&CloudConfig> {
        self.model.azure.iter().find(|c| c.cloud == cloud)
    }

    /// A file of the `[azure.*]` tables alone, with nothing in them but the keys that decide what
    /// is open to an MCP client ([`AzField::OPENS`]).
    pub(super) fn azure_openings(&self) -> ConnectionsFile {
        let mut only = ConnectionsFile::default();
        if let Some(item) = self.doc.get("azure") {
            let mut item = item.clone();
            if let Some(t) = item.as_table_like_mut() {
                azure::keep_openings(t);
            }
            only.doc.insert("azure", item);
            only.reread();
        }
        only
    }

    pub(super) fn document(&self) -> &DocumentMut {
        &self.doc
    }

    /// Sets up the Azure view of `cloud` ("Use the Azure CLI"): writes `[azure.<cloud>]`, which
    /// says nothing else, so everything listed starts closed to MCP.
    pub fn enable_azure(&mut self, cloud: Cloud) -> Result<(), Vec<Problem>> {
        if self.azure(cloud).is_some() {
            return Ok(());
        }
        self.azure_writable()?;
        self.azure_shows(cloud)?;
        azure::make_view(self.doc.as_table_mut(), cloud).map_err(|p| vec![p])?;
        self.reread();
        Ok(())
    }

    /// Writes one setting of the Azure view at `scope` (a menu's choice), or removes it for
    /// `None`, so that what is under the scope inherits it. An SSH profile or a script it names
    /// must be in the file; tenants are GUIDs.
    pub fn set_azure(&mut self, cloud: Cloud, scope: &AzScope, field: AzField, value: Option<AzValue>) -> Result<(), Vec<Problem>> {
        self.azure_writable()?;
        self.azure_shows(cloud)?;
        let subject = Subject::Azure(format!("azure.{}", azure::cloud_key(cloud)));
        let wrong = |m: String| Err(vec![Problem::at(&subject, field, m, Severity::Skipped)]);
        let ids = match scope {
            AzScope::View => vec![],
            AzScope::Tenant(t) | AzScope::Subscription(t) | AzScope::Target { id: t, .. } => vec![t.as_str()],
            AzScope::Server { tenant, .. } | AzScope::Database { tenant, .. } => vec![tenant.as_str()],
        };
        if let Some(bad) = ids.iter().find(|i| !valid_guid(i)) {
            return wrong(format!("\"{bad}\" is not a GUID"));
        }
        match (field, &value) {
            (AzField::Ssh, Some(AzValue::Text(n))) if self.ssh_profile(n).is_none() => return wrong(no_ssh_profile(n)),
            (AzField::Before, Some(AzValue::Text(n))) if self.script(n).is_none() => return wrong(no_script(n)),
            (AzField::McpTenants, Some(AzValue::List(ts))) if ts.iter().any(|t| !valid_guid(t)) => return wrong("a list of tenant IDs (GUIDs)".into()),
            _ => {}
        }
        azure::write_azure(self.doc.as_table_mut(), cloud, scope, field, value.as_ref()).map_err(|p| vec![p])?;
        self.reread();
        Ok(())
    }

    /// Writes to `[azure.*]` are refused while `azure` has a shape they can't be written to.
    fn azure_writable(&self) -> Result<(), Vec<Problem>> {
        self.model.azure_shape.as_ref().map_or(Ok(()), |p| Err(vec![p.clone()]))
    }

    /// Writes for a cloud the Azure view does not show are refused: its table in the file is not
    /// read, so one made here could take its place.
    fn azure_shows(&self, cloud: Cloud) -> Result<(), Vec<Problem>> {
        match cloud {
            Cloud::Global => Ok(()),
            Cloud::China => {
                let subject = Subject::Azure(format!("azure.{}", azure::cloud_key(cloud)));
                Err(vec![Problem::new(&subject, None, "the Azure view does not show Azure China yet", Severity::Skipped)])
            }
        }
    }

    /// What is wrong in the file: skipped entries and warnings.
    pub fn problems(&self) -> &[Problem] {
        &self.model.problems
    }

    /// Something was added while reading (generated ids) that a save should write.
    pub fn needs_save(&self) -> bool {
        self.dirty
    }

    /// The file as it would be saved.
    pub fn to_toml(&self) -> String {
        self.doc.to_string()
    }

    /// Writes the file to `path` through a temporary file and a rename, so a crash never leaves
    /// half a file; it is private to the user, and a folder made for it too. A `path` that is a
    /// symbolic link (dotfiles kept with stow) stays one, and the file it points to is written
    /// (see [`paths::replace`]). Each save has a temporary file of its own
    /// (`.connections.toml.<process>-<n>.kvero-tmp`): two windows saving at once never write into
    /// one file, and none follows a link someone left at a fixed name.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
            && !dir.exists()
        {
            paths::create_private_dir(dir)?;
        }
        paths::replace(path, self.to_toml().as_bytes(), NewFile::Private)?;
        self.dirty = false;
        Ok(())
    }

    /// Everything wrong with `c` as the connection form would submit it, against this file.
    pub fn validate_connection(&self, c: &Connection) -> Vec<Problem> {
        let mut problems = check_connection(c);
        if let Some(s) = &c.ssh
            && self.ssh_profile(s).is_none()
        {
            problems.push(Problem::at(&c.subject(), ConnField::Ssh, no_ssh_profile(s), Severity::Skipped));
        }
        if !c.id.is_empty() && !valid_id(&c.id) {
            problems.push(Problem::at(&c.subject(), ConnField::Id, "may only hold letters, digits, '-' and '_'", Severity::Skipped));
        }
        problems.extend(missing_script(&self.model.scripts, &c.subject(), ConnField::Before, c.before.as_deref(), Severity::Skipped));
        problems
    }

    /// Adds a connection at the end, giving it an id when it has none; returns the id.
    pub fn add_connection(&mut self, mut c: Connection) -> Result<String, Vec<Problem>> {
        if c.id.is_empty() || self.connection(&c.id).is_some() {
            c.id = self.new_id();
        }
        refuse(self.validate_connection(&c))?;
        let mut t = Table::new();
        c.write_to(&mut t);
        self.doc_connections()?.push(t);
        self.reread();
        Ok(c.id)
    }

    /// Replaces the connection with the same id, writing only the fields that changed.
    pub fn update_connection(&mut self, c: Connection) -> Result<(), Vec<Problem>> {
        refuse(self.validate_connection(&c))?;
        let missing = || vec![Problem::at(&c.subject(), ConnField::Id, format!("no connection with id \"{}\"", c.id), Severity::Skipped)];
        let i = self.table_of(&c.id).ok_or_else(missing)?;
        let t = self.doc_connections()?.get_mut(i).ok_or_else(missing)?;
        c.write_to(t);
        self.reread();
        Ok(())
    }

    /// The table of the connection `id`. Refused while the connections can't be written back
    /// (that problem first, so the caller can say why), and for an id no connection has (a
    /// problem at [`ConnField::Id`]).
    fn writable_table_of(&self, id: &str) -> Result<usize, Vec<Problem>> {
        self.connections_writable()?;
        self.table_of(id).ok_or_else(|| vec![Problem::at(&Subject::File, ConnField::Id, format!("no connection with id \"{id}\""), Severity::Skipped)])
    }

    /// Copies a connection under a new id, right after the original, and returns the new id. The
    /// name gets " (copy)" so the two can be told apart until renamed. Nothing is copied while
    /// the connections can't be written back (see [`ConnectionsFile::problems`]).
    pub fn duplicate_connection(&mut self, id: &str) -> Result<String, Vec<Problem>> {
        let i = self.writable_table_of(id)?;
        let mut copy = self.connection(id).cloned().expect("the connection its table is of");
        copy.id = self.new_id();
        copy.name = format!("{} (copy)", copy.name);
        let mut t = Table::new();
        copy.write_to(&mut t);
        self.doc_connections()?.insert(i + 1, t);
        self.reread();
        Ok(copy.id)
    }

    /// Removes a connection. Its keyring entries are the caller's to remove
    /// ([`crate::secrets::Secrets::forget_owner`]). Nothing is removed while the connections
    /// can't be written back (see [`ConnectionsFile::problems`]): the entry would come back on
    /// the next start, its secrets gone.
    pub fn remove_connection(&mut self, id: &str) -> Result<(), Vec<Problem>> {
        let i = self.writable_table_of(id)?;
        self.doc_connections()?.remove(i);
        self.reread();
        Ok(())
    }

    /// Everything wrong with an SSH profile as the form would submit it.
    pub fn validate_ssh(&self, p: &SshProfile, replacing: Option<&str>) -> Vec<Problem> {
        let subject = Subject::Ssh(p.name.clone());
        let mut problems = Vec::new();
        if p.name.trim().is_empty() {
            problems.push(Problem::at(&subject, SshField::Name, "missing", Severity::Skipped));
        } else if p.name.contains(['.', '"', '\'']) || p.name.trim() != p.name {
            problems.push(Problem::at(&subject, SshField::Name, "may not hold dots, quotes or outer spaces", Severity::Skipped));
        }
        if replacing != Some(p.name.as_str()) && self.ssh_profile(&p.name).is_some() {
            problems.push(Problem::at(&subject, SshField::Name, "is used by another SSH profile", Severity::Skipped));
        } else if replacing != Some(p.name.as_str()) && self.doc.get("ssh").and_then(Item::as_table_like).is_some_and(|t| t.contains_key(&p.name)) {
            // A profile skipped as broken: saving would write over what the user wrote there.
            problems.push(Problem::at(&subject, SshField::Name, "is used by an SSH profile in the file that has problems", Severity::Skipped));
        }
        if p.host.trim().is_empty() {
            problems.push(Problem::at(&subject, SshField::Host, "missing", Severity::Skipped));
        }
        // A jump through itself is a loop, which the chain below finds.
        let missing = p.jump.as_deref().filter(|j| *j != p.name && self.ssh_profile(j).is_none() && replacing != Some(*j));
        if let Some(j) = missing {
            problems.push(Problem::at(&subject, SshField::Jump, no_ssh_profile(j), Severity::Skipped));
        }
        // The profile as the form has it comes first: its name means it, not the profile it
        // replaces or another that has its name. A first hop that is missing was said above, as
        // stopping the save; the chain would say it again, as the note it is for a profile
        // missing further down, and the form would show that one.
        let others: Vec<SshProfile> = std::iter::once(p.clone()).chain(self.model.ssh.iter().filter(|o| Some(o.name.as_str()) != replacing).cloned()).collect();
        if missing.is_none()
            && let Some(problem) = check_jump(&others, p)
        {
            problems.push(problem);
        }
        problems.extend(missing_script(&self.model.scripts, &subject, SshField::Before, p.before.as_deref(), Severity::Skipped));
        problems
    }

    /// Everything wrong with a script as the form would submit it: a new one, or the one named
    /// `editing`, whose name it may keep.
    pub fn validate_script(&self, s: &Script, editing: Option<&str>) -> Vec<Problem> {
        let subject = Subject::Script(s.name.clone());
        let mut problems = Vec::new();
        if s.name.trim().is_empty() {
            problems.push(Problem::at(&subject, ScriptField::Name, "missing", Severity::Skipped));
        } else if s.name.contains(['.', '"', '\'']) || s.name.trim() != s.name {
            problems.push(Problem::at(&subject, ScriptField::Name, "may not hold dots, quotes or outer spaces", Severity::Skipped));
        } else if editing != Some(s.name.as_str()) && self.doc.get("script").and_then(Item::as_table_like).is_some_and(|t| t.contains_key(&s.name)) {
            problems.push(Problem::at(&subject, ScriptField::Name, "is used by another script", Severity::Skipped));
        }
        if let Some(why) = run_problem(&s.run) {
            problems.push(Problem::at(&subject, ScriptField::Run, why, Severity::Skipped));
        }
        if s.timeout.is_some_and(|t| !(1..=MAX_SCRIPT_TIMEOUT).contains(&t)) {
            problems.push(Problem::at(&subject, ScriptField::Timeout, format!("must be between 1 and {MAX_SCRIPT_TIMEOUT} seconds"), Severity::Skipped));
        }
        problems
    }

    /// Adds a script, a table `[script.<name>]` at the end of the file's scripts.
    pub fn add_script(&mut self, s: Script) -> Result<(), Vec<Problem>> {
        refuse(self.validate_script(&s, None))?;
        let mut t = Table::new();
        write_script(&mut t, &s);
        self.doc_scripts()?.insert(&s.name, Item::Table(t));
        self.reread();
        Ok(())
    }

    /// Replaces the script named `old_name`. A rename keeps the table's place in the file and
    /// follows into every connection, SSH profile and `[azure.*]` table that names the old name in
    /// `before`.
    pub fn update_script(&mut self, old_name: &str, s: Script) -> Result<(), Vec<Problem>> {
        if self.script(old_name).is_none() {
            return Err(vec![Problem::new(&Subject::Script(old_name.to_string()), None, "no such script", Severity::Skipped)]);
        }
        refuse(self.validate_script(&s, Some(old_name)))?;
        let renamed = old_name != s.name;
        let (users, profiles) = if renamed {
            let m = &self.model;
            let users: Vec<usize> = m.connections.iter().zip(&m.tables).filter(|(c, _)| c.before.as_deref() == Some(old_name)).map(|(_, &i)| i).collect();
            let profiles: Vec<String> = m.ssh.iter().filter(|p| p.before.as_deref() == Some(old_name)).map(|p| p.name.clone()).collect();
            (users, profiles)
        } else {
            (Vec::new(), Vec::new())
        };
        if !users.is_empty() {
            self.connections_writable()?;
        }
        if !profiles.is_empty() {
            self.doc_ssh()?;
        }
        let scripts = self.doc_scripts()?;
        if renamed {
            // The table keeps its position in the file, so it stays where it was.
            let mut item = scripts.remove(old_name).unwrap_or_else(|| Item::Table(Table::new()));
            if let Some(t) = item.as_table_like_mut() {
                write_script(t, &s);
            }
            scripts.insert(&s.name, item);
        } else if let Some(t) = scripts.entry(old_name).or_insert(Item::Table(Table::new())).as_table_like_mut() {
            write_script(t, &s);
        }
        if !profiles.is_empty() {
            let ssh = self.doc_ssh()?;
            for name in &profiles {
                if let Some(t) = ssh.get_mut(name).and_then(Item::as_table_like_mut) {
                    put(t, SshField::Before, Some(&s.name));
                }
            }
        }
        if !users.is_empty() {
            let arr = self.doc_connections()?;
            for i in users {
                if let Some(t) = arr.get_mut(i) {
                    put(t, ConnField::Before, Some(&s.name));
                }
            }
        }
        if renamed {
            azure::rename_azure(self.doc.as_table_mut(), AzField::Before, old_name, &s.name);
        }
        self.reread();
        Ok(())
    }

    pub fn add_ssh(&mut self, p: SshProfile) -> Result<(), Vec<Problem>> {
        refuse(self.validate_ssh(&p, None))?;
        let mut t = Table::new();
        write_ssh(&mut t, &p);
        self.doc_ssh()?.insert(&p.name, Item::Table(t));
        self.reread();
        Ok(())
    }

    /// Replaces the profile named `old_name`. A rename keeps the table's place in the file and
    /// follows into every connection, jump and `[azure.*]` table that used the old name.
    pub fn update_ssh(&mut self, old_name: &str, p: SshProfile) -> Result<(), Vec<Problem>> {
        if self.ssh_profile(old_name).is_none() {
            return Err(vec![Problem::new(&Subject::Ssh(old_name.to_string()), None, "no such SSH profile", Severity::Skipped)]);
        }
        refuse(self.validate_ssh(&p, Some(old_name)))?;
        let renamed = old_name != p.name;
        let (users, jumpers) = if renamed {
            let m = &self.model;
            let users: Vec<usize> = m.connections.iter().zip(&m.tables).filter(|(c, _)| c.ssh.as_deref() == Some(old_name)).map(|(_, &i)| i).collect();
            let jumpers: Vec<String> = m.ssh.iter().filter(|o| o.jump.as_deref() == Some(old_name)).map(|o| o.name.clone()).collect();
            (users, jumpers)
        } else {
            (Vec::new(), Vec::new())
        };
        // A rename is written into the connections that use the profile, too.
        if !users.is_empty() {
            self.connections_writable()?;
        }
        let ssh = self.doc_ssh()?;
        if renamed {
            // The table keeps its position in the file, so it stays where it was.
            let mut item = ssh.remove(old_name).unwrap_or_else(|| Item::Table(Table::new()));
            if let Some(t) = item.as_table_like_mut() {
                write_ssh(t, &p);
            }
            ssh.insert(&p.name, item);
        } else if let Some(t) = ssh.entry(old_name).or_insert(Item::Table(Table::new())).as_table_like_mut() {
            write_ssh(t, &p);
        }
        for name in &jumpers {
            if let Some(t) = ssh.get_mut(name).and_then(Item::as_table_like_mut) {
                put(t, SshField::Jump, Some(&p.name));
            }
        }
        if !users.is_empty() {
            let arr = self.doc_connections()?;
            for i in users {
                if let Some(t) = arr.get_mut(i) {
                    put(t, ConnField::Ssh, Some(&p.name));
                }
            }
        }
        if renamed {
            azure::rename_azure(self.doc.as_table_mut(), AzField::Ssh, old_name, &p.name);
        }
        self.reread();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
