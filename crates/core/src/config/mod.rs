//! `connections.toml` and `settings.toml` (PLAN section 8).
//!
//! Both files are hand-editable. `connections.toml` is read field by field from a `toml_edit`
//! document that is kept: an edit changes the document and the profiles are read from it again,
//! so saving writes back only what changed, and the user's comments, ordering and layout survive.
//! A broken entry does not make the file unusable: it is reported as a [`Problem`] naming the
//! profile and the field, skipped, and left in the file untouched. `settings.toml` is written by
//! the settings form in the same way ([`Settings::change`]).
//!
//! - `model`: the profiles and scripts, the words their fields take ([`Keyword`]), the names of
//!   the fields ([`ConnField`], [`SshField`], [`ScriptField`]), and which fields each engine
//!   uses ([`Reach`]).
//! - `fields`: reading and writing the fields of one table.
//! - `connections`: [`ConnectionsFile`]: the file's shape, ids, edits and saving; the checks of
//!   a profile, and the one a connect makes ([`connect_check`]).
//! - `endpoint`: where an HTTPS API is ([`HttpsEndpoint`]), read the same for a profile's
//!   `endpoint` and the engine's HTTPS client, and the hosts an endpoint may name.
//! - `settings`: [`Settings`].
//! - `agreed`: what the user agreed an MCP client may do ([`Agreed`]), beside what the file says.
//! - `azure`: the Azure view's `[azure.<cloud>]` tables, the listing of what the Azure CLI is
//!   signed in to, and the connections built from it.

mod agreed;
pub mod azure;
mod connections;
mod endpoint;
mod fields;
mod model;
mod settings;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use toml_edit::DocumentMut;

pub use agreed::{Agreed, Opening};
pub use connections::{ConnectionsFile, connect_check};
pub use endpoint::{Authority, AuthorityError, EndpointError, HttpsEndpoint, azure_monitor_hosts, endpoint_problem, resource_graph_base, valid_endpoint};
pub use model::{
    AzureTarget, AzureTargetKind, Cloud, ConnField, Connection, DEFAULT_SCRIPT_TIMEOUT, DEFAULT_WAIT, DbAuth, ENTRA_NEEDS_A_NAME, Env, JumpError, Keyword,
    LOCAL_ID, MAX_SCRIPT_TIMEOUT, MAX_WAIT, McpAccess, Port, Reach, Script, ScriptField, ScriptUse, ScriptWhen, SshAuth, SshField, SshProfile, SshVia, TlsMode,
    generate_id, is_ip_address, jump_chain, no_script, no_ssh_profile, parse_command_line, repeatable_script_name, scripts_before, valid_guid, valid_tenant,
};
pub use settings::Settings;

/// A file that could not be read at all.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        error: io::Error,
    },
    /// TOML syntax; the message carries the line and column. Or, for a write, a section of the
    /// file that is something else, which the message names.
    Syntax {
        path: Option<PathBuf>,
        message: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { path, error } => write!(f, "{}: {error}", path.display()),
            ConfigError::Syntax { path: Some(p), message } => write!(f, "{}: {message}", p.display()),
            ConfigError::Syntax { path: None, message } => f.write_str(message),
        }
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    /// What went wrong, for a sentence that names the file itself.
    pub fn reason(&self) -> String {
        match self {
            ConfigError::Io { error, .. } => error.to_string(),
            ConfigError::Syntax { message, .. } => message.clone(),
        }
    }
}

/// What a [`Problem`] is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    File,
    /// An SSH profile, by name.
    Ssh(String),
    /// A connection, by name (or by id or position when it has none).
    Connection(String),
    /// A script run before connecting, by name.
    Script(String),
    /// A section of `settings.toml`.
    Settings(String),
    /// A table of the Azure view's settings, by its path (`azure.global.subscription.…`).
    Azure(String),
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Subject::File => f.write_str("file"),
            Subject::Ssh(n) => write!(f, "SSH profile \"{n}\""),
            Subject::Connection(n) => write!(f, "connection \"{n}\""),
            Subject::Script(n) => write!(f, "script \"{n}\""),
            Subject::Settings(s) | Subject::Azure(s) => write!(f, "[{s}]"),
        }
    }
}

/// The field a [`Problem`] is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Connection(ConnField),
    Ssh(SshField),
    Script(ScriptField),
    Azure(azure::AzField),
    /// A key no typed field stands for, as written: an unknown field, an entry at the top of the
    /// file, or a setting.
    Other(String),
}

impl Field {
    /// The key as the file writes it.
    pub fn key(&self) -> &str {
        match self {
            Field::Connection(f) => f.key(),
            Field::Ssh(f) => f.key(),
            Field::Script(f) => f.key(),
            Field::Azure(f) => f.key(),
            Field::Other(k) => k,
        }
    }
}

/// Something wrong in a config file or a connection form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub subject: Subject,
    /// Set only here, so it always fits the subject: a connection's field for a connection, an
    /// SSH profile's for a profile.
    field: Option<Field>,
    pub message: String,
    pub severity: Severity,
}

/// What a [`Problem`] does to its entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The entry is used all the same: the field is ignored or keeps its default.
    Warning,
    /// The entry is left out because of it, and a form that has it cannot be saved.
    Skipped,
}

impl Problem {
    fn new(subject: &Subject, field: Option<Field>, message: impl Into<String>, severity: Severity) -> Problem {
        Problem { subject: subject.clone(), field, message: message.into(), severity }
    }

    /// A problem with one field of `subject`.
    fn at(subject: &Subject, field: impl Into<Field>, message: impl Into<String>, severity: Severity) -> Problem {
        Problem::new(subject, Some(field.into()), message, severity)
    }

    /// The key of the field the problem is about, as the file writes it.
    pub fn field(&self) -> Option<&str> {
        self.field.as_ref().map(Field::key)
    }

    /// The connection field the problem is about, so a form can show it there.
    pub fn conn_field(&self) -> Option<ConnField> {
        match self.field {
            Some(Field::Connection(f)) => Some(f),
            _ => None,
        }
    }

    /// The SSH profile field the problem is about, so a form can show it there.
    pub fn ssh_field(&self) -> Option<SshField> {
        match self.field {
            Some(Field::Ssh(f)) => Some(f),
            _ => None,
        }
    }

    /// The script field the problem is about, so a form can show it there.
    pub fn script_field(&self) -> Option<ScriptField> {
        match self.field {
            Some(Field::Script(f)) => Some(f),
            _ => None,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.subject)?;
        if let Some(field) = self.field() {
            write!(f, ", field \"{field}\"")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// The file's text, or `None` when there is no file.
fn read_file(path: &Path) -> Result<Option<String>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ConfigError::Io { path: path.to_path_buf(), error }),
    }
}

/// `text` as TOML. The error says where it goes wrong and why, but does not quote the line, as
/// the parser's own text does: it can hold a password someone wrote into the file.
fn parse_doc(text: &str, path: Option<&Path>) -> Result<DocumentMut, ConfigError> {
    text.parse::<DocumentMut>().map_err(|e| {
        let what = e.message().trim_end();
        let message = match e.span().and_then(|s| text.get(..s.start)) {
            Some(before) => {
                let line = before.matches('\n').count() + 1;
                let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
                format!("line {line}, column {column}: {what}")
            }
            None => what.to_string(),
        };
        ConfigError::Syntax { path: path.map(Path::to_path_buf), message }
    })
}
