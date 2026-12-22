//! The profiles of `connections.toml`, the words their fields take, and the names of the fields.

use std::fmt;
use std::hash::{BuildHasher, Hasher};

use toml_edit::TableLike;

use crate::driver::{Engine, TimeRange};

use super::fields::{Fields, put, put_unless_default};
use super::{Field, Subject};

// A field written as one of a few words (the engine, the environment, the TLS mode) is read
// through `Keyword`, and its "is not one of …" message lists `Keyword::all`, so the message
// always says what is accepted.
pub use crate::words::Keyword;
use crate::words::keywords;

// Azure Monitor Logs by the names of the two services it reaches. Not `kql`: Azure Data
// Explorer reads KQL too, and would be an engine of its own.
keywords!(Engine {
    Engine::Postgres => ["postgres", "postgresql", "pg"],
    Engine::Mssql => ["mssql", "sqlserver", "sql-server", "tsql"],
    Engine::Mysql => ["mysql", "mariadb"],
    Engine::Sqlite => ["sqlite", "sqlite3"],
    Engine::AzureLogs => ["azure-logs", "azure-monitor", "azure-monitor-logs", "app-insights", "appinsights", "application-insights", "log-analytics", "loganalytics"],
});

/// How an engine reaches its data. What a profile of the engine uses follows from it
/// ([`Engine::uses`]): the reader warns about the rest, the form leaves it out
/// ([`Connection::without_unused`]), and the accessors of [`Connection`] answer by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// A database server at a host and port, directly or through SSH, with a TLS mode of the
    /// profile's choosing and logins of its own.
    Server {
        /// It has named instances (`host\INSTANCE`), whose port the SQL Server Browser gives.
        instances: bool,
        /// It can allow outdated TLS (1.0 and 1.1, old ciphers) for a server that knows nothing
        /// newer.
        outdated_tls: bool,
        /// The ways it logs in; a new profile takes the first.
        logins: &'static [DbAuth],
    },
    /// A database file opened on this computer: nothing goes over the network, so no SSH,
    /// script, server, login or TLS.
    File,
    /// A query API over HTTPS, found by a target's ID: no server of its own to name, and its
    /// certificate is always checked.
    Https {
        /// The ways it signs in; a new profile takes the first.
        logins: &'static [DbAuth],
    },
}

/// What each engine reaches and how ([`Reach`]): the one table every "does this engine use …"
/// is answered from. A new engine is a new row here.
impl Engine {
    pub fn reach(self) -> Reach {
        match self {
            Engine::Postgres | Engine::Mysql => Reach::Server { instances: false, outdated_tls: false, logins: &[DbAuth::Sql] },
            Engine::Mssql => {
                Reach::Server { instances: true, outdated_tls: true, logins: &[DbAuth::Sql, DbAuth::Windows, DbAuth::EntraCli, DbAuth::EntraToken] }
            }
            Engine::Sqlite => Reach::File,
            Engine::AzureLogs => Reach::Https { logins: &[DbAuth::EntraCli] },
        }
    }

    /// The ways a profile of the engine logs in, the one a new profile takes first. A SQLite
    /// file has no login: its profile says the server's own, which asks nothing of a file.
    pub fn logins(self) -> &'static [DbAuth] {
        match self.reach() {
            Reach::Server { logins, .. } | Reach::Https { logins } => logins,
            Reach::File => &[DbAuth::Sql],
        }
    }

    /// Whether a profile of the engine uses `field`. What it names in a field the engine does not
    /// use is warned about where the file is read, and left out where the form saves it.
    pub fn uses(self, field: ConnField) -> bool {
        let reach = self.reach();
        let server = matches!(reach, Reach::Server { .. });
        let https = matches!(reach, Reach::Https { .. });
        match field {
            // What names the connection, and what an MCP client may do with it; every engine has
            // a login, if only one.
            ConnField::Id
            | ConnField::Name
            | ConnField::Group
            | ConnField::Env
            | ConnField::Engine
            | ConnField::Auth
            | ConnField::Mcp
            | ConnField::McpSchemas
            | ConnField::McpCounts => true,
            // SSH carries a server's connection or the API's requests; a file is opened here.
            ConnField::Ssh => reach != Reach::File,
            // A script opens the way to a server: an API or a file has no network step of ours
            // to open (PLAN-CONNECT-SCRIPT). An API's certificate is always checked.
            ConnField::Before | ConnField::Host | ConnField::Port | ConnField::User | ConnField::Tls => server,
            ConnField::Instance => matches!(reach, Reach::Server { instances: true, .. }),
            ConnField::TlsLegacy => matches!(reach, Reach::Server { outdated_tls: true, .. }),
            // An API only reads, has no database to name (its target says what it reads), and its
            // tables have no DDL details to show an MCP client.
            ConnField::Database | ConnField::ReadOnly | ConnField::McpDetails => !https,
            ConnField::TlsCa => reach != Reach::File,
            ConnField::Tenant | ConnField::Account => self.logins().iter().any(|l| l.is_entra()),
            ConnField::Subscription => self.logins().contains(&DbAuth::EntraCli),
            ConnField::AppId | ConnField::Workspace | ConnField::Cloud | ConnField::Timespan | ConnField::Wait | ConnField::Endpoint => https,
        }
    }
}

// The Azure CLI's own names of the clouds too (`az cloud set --name`), and 21Vianet, who runs
// Azure in China.
keywords!(Cloud {
    Cloud::Global => ["global", "public", "azurecloud"],
    Cloud::China => ["china", "azurechinacloud", "21vianet"],
});

keywords!(SshAuth {
    SshAuth::Agent => ["agent"],
    SshAuth::Key => ["key"],
    SshAuth::Password => ["password"],
});

// `russh` is the library behind the built-in client.
keywords!(SshVia {
    SshVia::Builtin => ["builtin", "russh"],
    SshVia::System => ["system"],
});

keywords!(Env {
    Env::Prod => ["prod", "production"],
    Env::Staging => ["staging", "stage"],
    Env::Dev => ["dev", "development"],
});

keywords!(McpAccess {
    McpAccess::Off => ["off", "no", "none"],
    McpAccess::Schema => ["schema"],
    McpAccess::Run => ["run"],
});

keywords!(ScriptWhen {
    ScriptWhen::First => ["first"],
    ScriptWhen::Always => ["always"],
});

// SQL Server's own words for the Windows login too ("Integrated Security", SSPI).
keywords!(DbAuth {
    DbAuth::Sql => ["sql", "sql-login"],
    DbAuth::Windows => ["windows", "integrated", "sspi"],
    DbAuth::EntraCli => ["entra-cli", "azure-cli", "az"],
    DbAuth::EntraToken => ["entra-token"],
});

// libpq's spellings too.
keywords!(TlsMode {
    TlsMode::Off => ["off", "disable", "disabled", "no"],
    TlsMode::Prefer => ["prefer", "allow"],
    TlsMode::Require => ["require", "required"],
    TlsMode::Verify => ["verify", "verify-full", "verify_full"],
});

/// Writes a kind of table's fields once: the enum, `ALL` (every field, in order) and `key`, the
/// key in the file.
macro_rules! fields {
    ($(#[$m:meta])* $vis:vis enum $t:ident { $($v:ident => $k:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $t {
            $($v),+
        }

        impl $t {
            /// Every field, in order.
            pub const ALL: [$t; [$($k),+].len()] = [$($t::$v),+];

            /// The key in the file.
            pub fn key(self) -> &'static str {
                match self {
                    $($t::$v => $k),+
                }
            }
        }
    };
}

/// Writes [`Connection`] from one line per field: the struct, [`ConnField`] (through `fields!`),
/// `new`, and how each field is read, written, taken over and left out. A new field is one line
/// in its table; the one other list of the fields is [`Engine::uses`], whose match does not
/// compile until the new field is sorted in.
///
/// A line is `Part name: Type = new => Variant "key", read how;`:
/// - `Part` is the field's [`Part`].
/// - `= new` is what a new profile has, and may use `engine`. The reader leaves a field the
///   table does not name at it, and the writer writes it only when the field holds something
///   else or the table names it already: a default the user never wrote stays unwritten. A field
///   without it is an `Option` that a new profile leaves `None`, written while it is set.
/// - `read how` is the reader of [`Fields`] the field is read with, and what the reader takes
///   after the field. `read first` is for a field `read_connection` reads before the others,
///   with checks of its own; such a field is always written.
macro_rules! conn_fields {
    (@new) => { None };
    (@new $new:expr) => { $new };
    (@read [$($new:expr)?] first, $to:expr, $read:expr) => {};
    (@read [] $how:ident, $to:expr, $read:expr) => { $to = $read };
    (@read [$new:expr] $how:ident, $to:expr, $read:expr) => {
        if let Some(v) = $read {
            $to = v;
        }
    };
    (@write [$($new:expr)?] first, $t:ident, $field:expr, $value:expr, $blank:expr) => { put($t, $field, Some($value)) };
    (@write [] $how:ident, $t:ident, $field:expr, $value:expr, $blank:expr) => { put($t, $field, $value.as_ref()) };
    (@write [$new:expr] $how:ident, $t:ident, $field:expr, $value:expr, $blank:expr) => { put_unless_default($t, $field, $value, $blank) };
    (
        $(#[$sm:meta])* $svis:vis struct $S:ident;
        $(#[$em:meta])* $evis:vis enum $F:ident;
        $(#[$nm:meta])* $nvis:vis fn new($engine:ident);
        $($(#[$fm:meta])* $part:ident $f:ident: $T:ty $(= $new:expr)? => $V:ident $key:literal, read $read:ident $(($($arg:expr),*))?;)+
    ) => {
        $(#[$sm])*
        $svis struct $S {
            $($(#[$fm])* pub $f: $T,)+
        }

        fields! {
            $(#[$em])*
            $evis enum $F { $($V => $key),+ }
        }

        impl $F {
            /// The part of a profile the field is.
            fn part(self) -> Part {
                match self {
                    $($F::$V => Part::$part),+
                }
            }
        }

        impl $S {
            $(#[$nm])*
            $nvis fn new($engine: Engine) -> $S {
                $S { $($f: conn_fields!(@new $($new)?)),+ }
            }

            /// Sets `field` to what `from` has there, and says whether it held anything else.
            fn take(&mut self, field: $F, from: &$S) -> bool {
                match field {
                    $($F::$V => set(&mut self.$f, &from.$f)),+
                }
            }

            /// Reads every field but the `first` ones from `f`, in order, into the profile: one
            /// the table does not name keeps what the profile has.
            pub(super) fn read_rest(&mut self, f: &mut Fields<'_, $F>) {
                $(conn_fields!(@read [$($new)?] $read, self.$f, f.$read($F::$V $($(, $arg)*)?));)+
            }

            /// Writes every field into `t`, in order, changing only what differs from what `t`
            /// says.
            pub(super) fn write_to(&self, t: &mut dyn TableLike) {
                let blank = $S::new(self.$engine);
                $(conn_fields!(@write [$($new)?] $read, t, $F::$V, &self.$f, &blank.$f);)+
            }
        }
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SshAuth {
    #[default]
    Agent,
    Key,
    Password,
}

/// How an SSH profile connects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SshVia {
    /// In-process SSH.
    #[default]
    Builtin,
    /// The system `ssh -W`, one process per stream, for whatever OpenSSH can do and the built-in
    /// client cannot.
    System,
}

/// The environment of a connection: its tab colour, and "protect" on production.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Env {
    Prod,
    Staging,
    Dev,
}

/// How far the MCP client may use a connection through `kvero mcp` (PLAN-MCP section 9).
/// Connection and group names are often customer names, so a profile that says nothing is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpAccess {
    /// The connection is not listed to the client at all.
    #[default]
    Off,
    /// Listing, `describe`, `check_sql` and `propose`: nothing runs.
    Schema,
    /// Also `explain` and `run`, each approved in the app (or covered by a grant).
    Run,
}

/// How a connection logs in to the database server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DbAuth {
    /// The server's own login: the profile's user and a password from the keyring or asked.
    #[default]
    Sql,
    /// SQL Server only, and only where Kvero runs on Windows: the Windows user Kvero runs as
    /// ("Integrated Security"), through SSPI. No user name, no password. The SSPI package is
    /// NTLM, so a server that takes only Kerberos refuses it.
    Windows,
    /// SQL Server (Azure SQL) and Azure Monitor Logs, which has no other: a Microsoft Entra ID
    /// token from the Azure CLI, for the account `az login` signed in. No user name, no
    /// password; the profile's `account`, if any, is checked against the token's.
    EntraCli,
    /// SQL Server only (Azure SQL): an Entra ID token the user pastes. Kept in memory until it
    /// expires, never stored.
    EntraToken,
}

impl DbAuth {
    /// The login a new profile of `engine` starts with, the first of [`Engine::logins`]: Azure
    /// Monitor Logs has only the Azure CLI's token, every other engine starts with its own login.
    pub fn default_for(engine: Engine) -> DbAuth {
        engine.logins()[0]
    }

    /// Whether the login is a Microsoft Entra ID token. Such a login always checks the server's
    /// certificate: the token opens every database its account can reach, not only this one.
    pub fn is_entra(self) -> bool {
        matches!(self, DbAuth::EntraCli | DbAuth::EntraToken)
    }
}

/// The Azure cloud an Azure Monitor Logs profile's target is in. Each has its own query API
/// hosts, its own token resources, and its own sign-in, which `az` is set to with `az cloud set`
/// (PLAN-APPINSIGHTS section 8, "Other clouds").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cloud {
    /// Azure as most of the world has it (`AzureCloud` to `az`).
    #[default]
    Global,
    /// Azure in China, operated by 21Vianet (`AzureChinaCloud` to `az`).
    China,
}

impl Cloud {
    /// What the form and the messages call it.
    pub const fn label(self) -> &'static str {
        match self {
            Cloud::Global => "Global Azure",
            Cloud::China => "Azure in China (21Vianet)",
        }
    }

    /// Azure Resource Manager in this cloud: where Azure Resource Graph lists the targets an
    /// account can read (the connection form's "Find…"), and the resource `az` is asked a token
    /// for to list them. It is the Azure CLI's own `resource_manager` endpoint of the cloud, as
    /// written there (`cloud.py` in `Azure/azure-cli`, `dev` branch, read 2026-12-10): global
    /// Azure's with a `/` at its end, Azure in China's without. Its scheme and host are where the
    /// requests go ([`resource_graph_base`](super::resource_graph_base)).
    pub const fn resource_manager(self) -> &'static str {
        match self {
            Cloud::Global => "https://management.azure.com/",
            Cloud::China => "https://management.chinacloudapi.cn",
        }
    }
}

/// How a connection uses TLS to the database server. A profile that names no mode gets
/// [`Connection::default_tls`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    /// Never.
    Off,
    /// TLS when the server offers it, without checking its certificate (libpq's `prefer`): anyone
    /// in the network path can take the login. The default behind an SSH tunnel, which protects
    /// the way to the SSH host; the hop from there to the database is not protected.
    Prefer,
    /// TLS or no connection; the certificate is not checked (libpq's `require`).
    Require,
    /// TLS with the certificate checked against the trusted roots (or `tls_ca`) and the database
    /// host name as written in the profile, not the tunnel's end. The default without SSH.
    Verify,
}

/// An SSH host, defined once and used by any number of connections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshProfile {
    /// The table name in `[ssh.<name>]`; connections refer to it.
    pub name: String,
    /// A host name, address, or an alias from `~/.ssh/config`.
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub auth: SshAuth,
    /// The key file for `auth = "key"`; `~` is allowed.
    pub key: Option<String>,
    /// Another profile to jump through.
    pub jump: Option<String>,
    pub via: SshVia,
    /// The script run before a connection through this profile ([`Script`]), by name.
    pub before: Option<String>,
}

/// When a [`Script`] runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptWhen {
    /// Before the first connect that needs it in this run of the app, then again only after a
    /// connect failed the way a missing allow-list entry fails.
    #[default]
    First,
    /// Before every new database session, or for an SSH profile's script before every new SSH
    /// session.
    Always,
}

/// How long a script may run unless it names a time, in seconds, and the most it may name.
pub const DEFAULT_SCRIPT_TIMEOUT: u16 = 30;
pub const MAX_SCRIPT_TIMEOUT: u16 = 600;

/// A program Kvero runs on this machine before connecting (PLAN-CONNECT-SCRIPT), as a
/// `[script.<name>]` table: one that puts this machine's address on a server's allow list, for
/// instance. Connections and SSH profiles name it in `before`, so several behind one firewall
/// share one run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Script {
    /// The table name in `[script.<name>]`; connections and SSH profiles refer to it.
    pub name: String,
    /// The program, then its arguments, each exactly as written: the program is started
    /// directly, never through a shell. `~` at the start of the program is expanded, nothing
    /// else is.
    pub run: Vec<String>,
    /// How long it may run, in seconds, as the table names it; [`Script::timeout`] gives the one
    /// in effect.
    pub timeout: Option<u16>,
    pub when: ScriptWhen,
}

impl Script {
    /// How long the script may run: the table's time, else [`DEFAULT_SCRIPT_TIMEOUT`], never more
    /// than [`MAX_SCRIPT_TIMEOUT`].
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.timeout.unwrap_or(DEFAULT_SCRIPT_TIMEOUT).clamp(1, MAX_SCRIPT_TIMEOUT)))
    }

    /// The command line as the user reads it, and as the script form shows it to edit: the
    /// arguments apart by spaces, one that holds a space, a quote or a backslash, or nothing, in
    /// double quotes with `\` before a `"` or `\` in it. [`parse_command_line`] reads it back.
    pub fn command_line(&self) -> String {
        self.run
            .iter()
            .map(|a| {
                if a.is_empty() || a.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
                    format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The program and arguments of a command line as [`Script::command_line`] writes it: apart by
/// spaces, a double-quoted part one argument with its spaces, `\` taking the next character as it
/// is. Single quotes are characters like any other: the command never goes through a shell.
pub fn parse_command_line(line: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let (mut arg, mut started, mut quoted) = (String::new(), false, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                arg.push(chars.next().ok_or("ends with a \\ that escapes nothing")?);
                started = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut arg));
                    started = false;
                }
            }
            c => {
                arg.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err("a quote is not closed".to_string());
    }
    if started {
        args.push(arg);
    }
    Ok(args)
}

/// Why the jump hosts of an SSH profile cannot be followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JumpError {
    /// No SSH profile has this name, which a connection or a jump names.
    Missing(String),
    /// The chain comes back to this profile, which it already went through: a profile that
    /// jumps through itself, or a ring of them.
    Loop(String),
}

/// What is said of the SSH profile `name`, which is not there. What looks like a login (`user:password@host`)
/// is not repeated: it may hold a password.
pub fn no_ssh_profile(name: &str) -> String {
    if name.contains(['@', ':']) { "no SSH profile of that name: a login goes into a profile of its own".into() } else { format!("no SSH profile \"{name}\"") }
}

/// The name of a script that is not there, where a message may repeat it: only a single plain
/// word. Anything else may be a command written in the place of the name, with a password in it.
pub fn repeatable_script_name(name: &str) -> Option<&str> {
    name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.')).then_some(name)
}

/// What is said of the script `name`, which is not there ([`repeatable_script_name`]).
pub fn no_script(name: &str) -> String {
    match repeatable_script_name(name) {
        Some(name) => format!("no script \"{name}\""),
        None => "no script of that name: a command goes into a script of its own".into(),
    }
}

impl fmt::Display for JumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JumpError::Missing(n) => f.write_str(&no_ssh_profile(n)),
            JumpError::Loop(n) => write!(f, "jump hosts loop through \"{n}\""),
        }
    }
}

impl std::error::Error for JumpError {}

/// The SSH profile `name` and the profiles it jumps through, in that order: `name` first, the
/// host that is reached first last. The chain ends at a profile without a jump. Reading the
/// file, connecting and telling whether a connection now goes elsewhere all follow jumps
/// through this, so they agree on where a chain leads and on when it is broken.
///
/// It needs no limit on its length: a profile that comes round again is a [`JumpError::Loop`],
/// so the chain is never longer than `profiles`. How many hops a connection may take is the SSH
/// layer's to say, as ssh_config's `ProxyJump` can add more.
pub fn jump_chain<'p>(profiles: &'p [SshProfile], name: &str) -> Result<Vec<&'p SshProfile>, JumpError> {
    let mut chain: Vec<&SshProfile> = Vec::new();
    let mut next = Some(name);
    while let Some(n) = next {
        if chain.iter().any(|p| p.name == n) {
            return Err(JumpError::Loop(n.to_string()));
        }
        let p = profiles.iter().find(|p| p.name == n).ok_or_else(|| JumpError::Missing(n.to_string()))?;
        chain.push(p);
        next = p.jump.as_deref();
    }
    Ok(chain)
}

/// A script that a connect runs before it connects, and whose it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptUse<'a> {
    pub name: &'a str,
    /// The SSH profile that names it, or `None` for the connection's own `before`.
    pub ssh: Option<&'a SshProfile>,
}

/// The scripts a connect of `conn` through `profiles` runs before it connects, in the order they
/// run (PLAN-CONNECT-SCRIPT section 3): those of its SSH chain, the outermost jump host's first,
/// then its own; a script named twice runs once, at its first place. SQLite is opened locally,
/// so its SSH chain names none; a chain that cannot be followed names none either, as the SSH
/// stage reports it. The engine runs these and the app shows them, so the two agree.
pub fn scripts_before<'a>(conn: &'a Connection, profiles: &'a [SshProfile]) -> Vec<ScriptUse<'a>> {
    let chain = match &conn.ssh {
        Some(ssh) if conn.engine.uses(ConnField::Ssh) => jump_chain(profiles, ssh).unwrap_or_default(),
        _ => Vec::new(),
    };
    let of_chain = chain.into_iter().rev().filter_map(|p| Some(ScriptUse { name: p.before.as_deref()?, ssh: Some(p) }));
    let own = conn.before.as_deref().map(|name| ScriptUse { name, ssh: None });
    let mut uses: Vec<ScriptUse<'a>> = Vec::new();
    for u in of_chain.chain(own) {
        if !uses.iter().any(|seen| seen.name == u.name) {
            uses.push(u);
        }
    }
    uses
}

/// Which part of a connection profile a field is, which says what a change of it does to a tab
/// whose session is open.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// What names the connection, what an MCP client may do with it, and what acts only before a
    /// new session: a change applies to an open session as it is ([`Connection::relabel`]).
    Label,
    /// The profile itself, where it connects and as whom: a change needs a new session
    /// ([`Connection::place`]).
    Place,
    /// Neither a label a tab takes over at once nor part of the place: allowing outdated TLS
    /// changes no session that is open, which got through as it is.
    Neither,
}

// One line per field: its part, its name and type, what a new profile has (none for an `Option`
// it leaves `None`), its `ConnField` and key, and how it is read (`conn_fields!`).
conn_fields! {
    /// A database connection profile.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Connection;

    /// A field of a `[[connection]]` table. Problems name the field with it, so the connection
    /// form can show each problem at its field. Any other key in such a table is warned about.
    pub enum ConnField;

    /// A blank form for `engine`, without an id yet.
    pub fn new(engine);

    /// Stable: keyring entries and history hang on it, so renaming is safe.
    Place   id: String = String::new()                  => Id "id",                  read first;
    Label   name: String = String::new()                => Name "name",              read first;
    Label   group: Option<String>                       => Group "group",            read string;
    Label   env: Option<Env>                            => Env "env",                read keyword;
    Place   engine: Engine = engine                     => Engine "engine",          read first;
    /// The SSH profile to go through, if any.
    Place   ssh: Option<String>                         => Ssh "ssh",                read string;
    // A label: it runs before a new session, and changes none that is open, which got through
    // as it is.
    /// The script run before connecting ([`Script`]), by name.
    Label   before: Option<String>                      => Before "before",          read string;
    /// The database host as seen from the SSH host (or from here without SSH).
    Place   host: Option<String>                        => Host "host",              read string;
    /// `None` uses the engine's default port, or for a SQL Server instance the port the SQL
    /// Server Browser gives for it.
    Place   port: Option<u16>                           => Port "port",              read port;
    /// SQL Server only: the named instance (`host\INSTANCE` in a connection string). Without a
    /// port, the SQL Server Browser on the host (UDP 1434) is asked for the instance's port;
    /// either way the server is asked to confirm that it is this instance.
    Place   instance: Option<String>                    => Instance "instance",      read string;
    /// The database; for SQLite the file path.
    Place   database: Option<String>                    => Database "database",      read string;
    /// For a Windows login ([`DbAuth::Windows`]) not used, but kept: going back to a SQL login
    /// finds it again.
    Place   user: Option<String>                        => User "user",              read string;
    /// How the connection logs in; only SQL Server has more than its own login.
    Place   auth: DbAuth = DbAuth::default_for(engine)  => Auth "auth",              read keyword;
    /// Entra logins: the tenant (a domain or a GUID) the token is asked for. `None` lets `az`
    /// take its default subscription's tenant.
    Place   tenant: Option<String>                      => Tenant "tenant",          read string;
    /// Entra logins: the account the token has to be for, compared without case. `None` takes
    /// whichever account `az` is signed in as.
    Place   account: Option<String>                     => Account "account",        read string;
    /// Entra logins through the Azure CLI: the subscription `az` is asked the token with
    /// (`--subscription`), which brings the account `az` keeps for it and its tenant: two
    /// accounts in one tenant are told apart so (PLAN-AZURE-VIEW section 4). A GUID; `None`
    /// asks by the tenant.
    Place   subscription: Option<String>                => Subscription "subscription", read string;
    /// Azure Monitor Logs: the Application ID of an App Insights resource, whose classic tables
    /// (`requests`, `traces`) the queries read. A profile names this or `workspace`
    /// ([`Connection::azure_target`]).
    Place   app_id: Option<String>                      => AppId "app_id",           read string;
    /// Azure Monitor Logs: the ID of a Log Analytics workspace, whose tables (`AppRequests`, and
    /// every other one in it) the queries read.
    Place   workspace: Option<String>                   => Workspace "workspace",    read string;
    /// Azure Monitor Logs: the Azure cloud the target is in, which picks the API's hosts and the
    /// token's resource ([`AzureTarget::base_url`], [`AzureTarget::resource`]).
    Place   cloud: Cloud = Cloud::Global                => Cloud "cloud",            read keyword;
    // A label: it changes no session, and tabs keep their own.
    /// Azure Monitor Logs: the time range of new query tabs, as the profile names it;
    /// [`Connection::timespan`] gives the one in effect.
    Label   timespan: Option<TimeRange>                 => Timespan "timespan",      read time_range;
    /// Azure Monitor Logs: how long the server may work on a query, in seconds, as the profile
    /// names it; [`Connection::wait`] gives the one in effect.
    Place   wait: Option<u16>                           => Wait "wait",              read seconds(MAX_WAIT);
    /// Azure Monitor Logs: an `https://` URL that takes the place of the API's scheme and host
    /// ([`AzureTarget::base_url`]): another name of the query API of the profile's `cloud`, or a
    /// fake server on this computer in tests; no other host, as the token goes with every request
    /// ([`endpoint_problem`](super::endpoint_problem)).
    Place   endpoint: Option<String>                    => Endpoint "endpoint",      read string;
    /// Opens sessions read-only on the server where the engine has it.
    Place   read_only: bool = false                     => ReadOnly "read_only",     read bool;
    // The place has the mode in effect: naming the default connects as naming none does.
    /// The TLS mode the profile names. `None` names none, and the mode in effect
    /// ([`Connection::tls`]) then follows the SSH setting; it stays `None` through an edit, so
    /// the file keeps naming none.
    Place   tls: Option<TlsMode>                        => Tls "tls",                read keyword;
    /// A PEM file of CA certificates to trust for `tls = "verify"` instead of the system's; `~`
    /// is allowed.
    Place   tls_ca: Option<String>                      => TlsCa "tls_ca",           read string;
    /// SQL Server only: the TLS handshake also offers TLS 1.0 and 1.1 and the old ciphers and
    /// signatures (OpenSSL instead of rustls), for servers that know nothing newer. The
    /// certificate is checked as `tls` says. Set when the user allows it for a server that
    /// refused the current handshake.
    Neither tls_legacy: bool = false                    => TlsLegacy "tls_legacy",   read bool;
    /// What the MCP client may do with the connection.
    Label   mcp: McpAccess = McpAccess::Off             => Mcp "mcp",                read keyword;
    /// The only schemas (MySQL: databases) the client sees, if set: in a schema-per-customer setup
    /// the other names are customer names.
    Label   mcp_schemas: Option<Vec<String>>            => McpSchemas "mcp_schemas", read strings;
    /// Column defaults, check constraints, enum values, comments, view bodies and index
    /// predicates go into `describe`. They are code, but can hold hard-coded customer values.
    Label   mcp_details: bool = false                   => McpDetails "mcp_details", read bool;
    /// Row counts and the more-rows flag go into `run` results.
    Label   mcp_counts: bool = true                     => McpCounts "mcp_counts",   read bool;
}

/// What an Azure Monitor Logs profile queries (PLAN-APPINSIGHTS section 1): an App Insights
/// resource by its Application ID, or a Log Analytics workspace by its ID. The same data, but
/// another API, token resource and table names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AzureTarget {
    App(String),
    Workspace(String),
}

/// What kind of target an Azure Monitor Logs profile queries, without its ID: what the form's
/// "Target" choice offers, which stays chosen while no ID is typed for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AzureTargetKind {
    App,
    Workspace,
}

impl AzureTargetKind {
    /// The kind of target `c` names, as [`Connection::azure_target`] reads it: an App Insights
    /// resource when it names one or neither, else a workspace.
    pub fn of(c: &Connection) -> AzureTargetKind {
        AzureTargetKind::named(c).map_or(AzureTargetKind::App, |(kind, _)| kind)
    }

    /// The scheme and host of the query API for this kind of target in `cloud`. Global Azure's
    /// are Microsoft's documented names (`endpoint_problem` has the sources), and A1 queried
    /// both. Azure in China's App Insights API is `api.applicationinsights.azure.cn` (checked
    /// 2026-12-08:
    /// [Override default endpoints](https://learn.microsoft.com/en-us/azure/azure-monitor/app/custom-endpoints),
    /// "Azure China | REST API"). Its Log Analytics API is taken to answer at the name of its
    /// token resource, as Azure Government's does: Microsoft's Python SDK readme points a
    /// `LogsQueryClient` for Azure Government at `https://api.loganalytics.us`, that cloud's
    /// resource **(assumption**: no Microsoft page names China's host, and nothing has been run
    /// against Azure in China).
    pub const fn api_host(self, cloud: Cloud) -> &'static str {
        match (self, cloud) {
            (AzureTargetKind::App, Cloud::Global) => "https://api.applicationinsights.io",
            (AzureTargetKind::Workspace, Cloud::Global) => "https://api.loganalytics.azure.com",
            (AzureTargetKind::App, Cloud::China) => "https://api.applicationinsights.azure.cn",
            (AzureTargetKind::Workspace, Cloud::China) => "https://api.loganalytics.azure.cn",
        }
    }

    /// The resource `az account get-access-token --resource` is asked a token for, for this
    /// kind of target in `cloud`: the Azure CLI's own `log_analytics_resource_id` and
    /// `app_insights_resource_id` of the cloud (its `cloud.py`, read 2026-12-08). Global Azure's
    /// workspace API's is not its own host's name.
    pub const fn resource(self, cloud: Cloud) -> &'static str {
        match (self, cloud) {
            (AzureTargetKind::App, Cloud::Global) => "https://api.applicationinsights.io",
            (AzureTargetKind::Workspace, Cloud::Global) => "https://api.loganalytics.io",
            (AzureTargetKind::App, Cloud::China) => "https://api.applicationinsights.azure.cn",
            (AzureTargetKind::Workspace, Cloud::China) => "https://api.loganalytics.azure.cn",
        }
    }

    /// The ID the profile names for this kind of target, as written.
    pub fn id(self, c: &Connection) -> Option<&str> {
        match self {
            AzureTargetKind::App => c.app_id.as_deref(),
            AzureTargetKind::Workspace => c.workspace.as_deref(),
        }
    }

    /// The target `c` names and its ID: the App Insights resource its `app_id` names, else the
    /// workspace its `workspace` names (the reader refuses a profile that names both).
    fn named(c: &Connection) -> Option<(AzureTargetKind, &str)> {
        fn id(s: &Option<String>) -> Option<&str> {
            s.as_deref().map(str::trim).filter(|s| !s.is_empty())
        }
        id(&c.app_id).map(|i| (AzureTargetKind::App, i)).or_else(|| id(&c.workspace).map(|i| (AzureTargetKind::Workspace, i)))
    }
}

impl AzureTarget {
    /// The ID, as the profile has it.
    pub fn id(&self) -> &str {
        match self {
            AzureTarget::App(id) | AzureTarget::Workspace(id) => id,
        }
    }

    pub fn kind(&self) -> AzureTargetKind {
        match self {
            AzureTarget::App(_) => AzureTargetKind::App,
            AzureTarget::Workspace(_) => AzureTargetKind::Workspace,
        }
    }

    /// What the tab and the switcher call it.
    pub fn label(&self) -> &'static str {
        match self {
            AzureTarget::App(_) => "App Insights",
            AzureTarget::Workspace(_) => "Log Analytics",
        }
    }

    /// The resource a token for the target in `cloud` is asked for
    /// ([`AzureTargetKind::resource`]).
    pub fn resource(&self, cloud: Cloud) -> &'static str {
        self.kind().resource(cloud)
    }

    /// The URL the target's requests go under, without a trailing `/`: `…/query` and
    /// `…/metadata` follow it. `endpoint` (the profile's) takes the place of the scheme and host
    /// of `cloud`'s API, a path of its own kept in front of `/v1`.
    pub fn base_url(&self, cloud: Cloud, endpoint: Option<&str>) -> String {
        let host = endpoint.map(|e| e.trim().trim_end_matches('/')).unwrap_or(self.kind().api_host(cloud));
        match self {
            AzureTarget::App(id) => format!("{host}/v1/apps/{id}"),
            AzureTarget::Workspace(id) => format!("{host}/v1/workspaces/{id}"),
        }
    }
}

/// The server-side timeout of an Azure Monitor Logs query unless the profile names one, in
/// seconds, and the most it may name (PLAN-APPINSIGHTS section 3).
pub const DEFAULT_WAIT: u16 = 180;
pub const MAX_WAIT: u16 = 600;

/// The port a connect to a server goes to ([`Connection::effective_port`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port<'a> {
    /// The profile's port, or else the engine's default.
    Known(u16),
    /// A SQL Server instance, named without a port: the SQL Server Browser on the host (UDP
    /// 1434, so not behind SSH) gives the instance's port.
    FromBrowser(&'a str),
}

impl Port<'_> {
    /// The port, unless the SQL Server Browser is still to give it.
    pub fn known(self) -> Option<u16> {
        match self {
            Port::Known(port) => Some(port),
            Port::FromBrowser(_) => None,
        }
    }
}

/// Sets `value` to `new` and says whether it held anything else.
fn set<T: Clone + PartialEq>(value: &mut T, new: &T) -> bool {
    let named = *value != *new;
    value.clone_from(new);
    named
}

impl Connection {
    /// The TLS mode in effect: the one the profile names, else [`Connection::default_tls`].
    /// A query API over HTTPS (Azure Monitor Logs) always checks the certificate: its token is
    /// good for every workspace the account can read, and the API is on the internet.
    pub fn tls(&self) -> TlsMode {
        if let Reach::Https { .. } = self.engine.reach() {
            return TlsMode::Verify;
        }
        self.tls.unwrap_or_else(|| self.default_tls())
    }

    /// The TLS mode of a profile that names none: `verify` for a direct connection, where anyone
    /// in the network path could otherwise take the login, and `prefer` behind SSH, as before:
    /// the tunnel protects the way to the SSH host, and database servers in private networks
    /// seldom have a certificate for the name the profile uses.
    /// An Entra login always checks, as its token is good for more than this server.
    pub fn default_tls(&self) -> TlsMode {
        if self.ssh.is_some() && !self.auth().is_entra() { TlsMode::Prefer } else { TlsMode::Verify }
    }

    /// The port to connect to: the configured one or the engine's default, or for a SQL Server
    /// instance without a port the SQL Server Browser's. `None` for an engine that reaches no
    /// server ([`Reach`]): a file has no port, an API's URL names its own.
    pub fn effective_port(&self) -> Option<Port<'_>> {
        if !self.engine.uses(ConnField::Port) {
            return None;
        }
        match (self.port, self.instance()) {
            (Some(port), _) => Some(Port::Known(port)),
            (None, Some(instance)) => Some(Port::FromBrowser(instance)),
            (None, None) => self.engine.default_port().map(Port::Known),
        }
    }

    /// The SQL Server instance named, if any (only SQL Server has them).
    pub fn instance(&self) -> Option<&str> {
        self.instance.as_deref().map(str::trim).filter(|i| !i.is_empty() && self.engine.uses(ConnField::Instance))
    }

    /// How the connection logs in, as far as its engine has that way ([`Engine::logins`]): a
    /// Windows login is SQL Server's only, so another engine's profile that names one logs in
    /// with its own login. Azure Monitor Logs has no login of its own: the Azure CLI's token is
    /// its only way.
    pub fn auth(&self) -> DbAuth {
        let logins = self.engine.logins();
        if logins.contains(&self.auth) { self.auth } else { logins[0] }
    }

    /// The MCP level in effect: the profile's, but never `run` on a SQL Server connection that
    /// signs in with Entra ID. What such a login may do through its groups cannot be established
    /// (docs/mcp.md), so the engine refuses its runs whatever the server answers.
    pub fn mcp_level(&self) -> McpAccess {
        match self.mcp {
            McpAccess::Run if self.engine == Engine::Mssql && self.auth().is_entra() => McpAccess::Schema,
            level => level,
        }
    }

    /// What an Azure Monitor Logs profile queries: the App Insights resource its `app_id`
    /// names, else the workspace its `workspace` names. `None` for other engines, and for a
    /// profile that names neither (the reader refuses one that names both).
    pub fn azure_target(&self) -> Option<AzureTarget> {
        if !self.engine.uses(ConnField::AppId) {
            return None;
        }
        let (kind, id) = AzureTargetKind::named(self)?;
        Some(match kind {
            AzureTargetKind::App => AzureTarget::App(id.to_string()),
            AzureTargetKind::Workspace => AzureTarget::Workspace(id.to_string()),
        })
    }

    /// Leaves out what the engine has no use for ([`Engine::uses`]), and a login it does not
    /// have: the profile as the form saves, checks and tests it. The form keeps the rest while it
    /// is open, so another engine chosen and then this one again finds it.
    pub fn without_unused(&mut self) {
        for field in ConnField::ALL {
            if !self.engine.uses(field) {
                // HTTPS APIs always check the certificate, so `tls = "verify"` agrees with what
                // they do and is kept as written.
                if field == ConnField::Tls && matches!(self.engine.reach(), Reach::Https { .. }) && self.tls == Some(TlsMode::Verify) {
                    continue;
                }
                self.leave_out(field);
            }
        }
        self.auth = self.auth();
    }

    /// Sets `field` back to what a new profile of the engine has, and says whether the profile
    /// named anything else there.
    pub(super) fn leave_out(&mut self, field: ConnField) -> bool {
        self.take(field, &Connection::new(self.engine))
    }

    /// The time range new query tabs of the connection start with: the profile's, else the
    /// last day.
    pub fn timespan(&self) -> TimeRange {
        self.timespan.unwrap_or_default()
    }

    /// How long the server may work on a query, in seconds: the profile's, else
    /// [`DEFAULT_WAIT`], never more than [`MAX_WAIT`].
    pub fn wait(&self) -> u16 {
        self.wait.unwrap_or(DEFAULT_WAIT).clamp(1, MAX_WAIT)
    }

    /// Whether the login takes a password: the user's own login does, a Windows login does not
    /// (Windows signs it), so it has none stored, asked or typed.
    pub fn uses_password(&self) -> bool {
        self.auth() == DbAuth::Sql
    }

    /// Statements other than plain reads ask for confirmation here.
    pub fn is_protected(&self) -> bool {
        self.env == Some(Env::Prod)
    }

    /// Takes over what of `other` only labels the connection: its name, group and environment,
    /// and what an MCP client is let see and do; and what only acts before a new session, as
    /// the script before connecting. Where it connects, and as whom, stays. A change of these
    /// alone never needs a new session ([`Connection::place`]).
    pub fn relabel(&mut self, other: &Connection) {
        for field in ConnField::ALL.into_iter().filter(|f| f.part() == Part::Label) {
            self.take(field, other);
        }
    }

    /// Where the connection goes: the profile without its labels ([`Connection::relabel`]) and
    /// what else changes no session that is open. Two profiles whose places are equal connect to
    /// the same place as the same login, with the TLS mode in effect (naming the default
    /// connects as naming none does). The SSH profiles it goes through are the caller's to
    /// compare.
    pub fn place(&self) -> Connection {
        let (mut place, blank) = (self.clone(), Connection::new(self.engine));
        for field in ConnField::ALL.into_iter().filter(|f| f.part() != Part::Place) {
            place.take(field, &blank);
        }
        place.tls = Some(self.tls());
        place
    }

    /// What problems with this connection are about: its name, or its id while it has none.
    pub(super) fn subject(&self) -> Subject {
        Subject::Connection(if self.name.is_empty() { self.id.clone() } else { self.name.clone() })
    }
}

fields! {
    /// A field of an SSH profile: its name, which is the table's own (`[ssh.<name>]`) and so
    /// named `name`, and the keys of its table.
    pub enum SshField {
        Name => "name",
        Host => "host",
        User => "user",
        Port => "port",
        Auth => "auth",
        Key => "key",
        Jump => "jump",
        Via => "via",
        Before => "before",
    }
}

fields! {
    /// A field of a script: its name, which is the table's own (`[script.<name>]`), and the keys
    /// of its table.
    pub enum ScriptField {
        Name => "name",
        Run => "run",
        Timeout => "timeout",
        When => "when",
    }
}

impl From<ScriptField> for Field {
    fn from(f: ScriptField) -> Field {
        Field::Script(f)
    }
}

impl From<ConnField> for Field {
    fn from(f: ConnField) -> Field {
        Field::Connection(f)
    }
}

impl From<SshField> for Field {
    fn from(f: SshField) -> Field {
        Field::Ssh(f)
    }
}

/// The id of the built-in Local connection, which no profile can have: a tab, a history line or a
/// run on it means Local.
pub const LOCAL_ID: &str = "local";

/// Whether `id` can be a connection id: keyring entries and history are keyed by it, so it holds
/// only plain characters.
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `t` can be an Entra tenant: a domain or a GUID, so letters, digits, `.` and `-`.
/// It goes into the arguments of `az`, which on Windows runs through `cmd.exe`, so nothing else
/// may reach it.
pub fn valid_tenant(t: &str) -> bool {
    !t.is_empty() && t.len() <= 253 && t.as_bytes()[0].is_ascii_alphanumeric() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Whether `s` is a GUID as Azure writes its IDs: 32 hex digits in groups of 8, 4, 4, 4 and 12
/// with `-` between them, in either case.
pub fn valid_guid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether `host` is an IP address (IPv6 with or without brackets) rather than a name.
pub fn is_ip_address(host: &str) -> bool {
    let h = host.trim();
    let h = h.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(h);
    h.parse::<std::net::IpAddr>().is_ok()
}

/// What is said of an Entra ID login to an IP address: TLS checks the certificate against the
/// name, and Azure's gateway finds the server by it, so the profile needs the server's name.
pub const ENTRA_NEEDS_A_NAME: &str =
    "an Entra ID login needs the server's name (….database.windows.net), not an IP address: the certificate and Azure's gateway go by the name";

/// A new random connection id of six lower-case letters and digits, not in `taken`.
pub fn generate_id(taken: &[&str]) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut counter = 0u64;
    loop {
        // RandomState is seeded randomly per process; the time and a counter vary it per call.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.write_u64(counter);
        let mut bits = h.finish();
        let id: String = (0..6)
            .map(|_| {
                let c = ALPHABET[(bits % ALPHABET.len() as u64) as usize] as char;
                bits /= ALPHABET.len() as u64;
                c
            })
            .collect();
        if !taken.contains(&id.as_str()) {
            return id;
        }
        counter += 1;
    }
}
