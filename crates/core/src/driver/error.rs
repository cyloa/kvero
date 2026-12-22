//! What failed and where: the [`DbError`] a driver reports, the [`Stage`] it failed at, and
//! the server's code and position for it.

use std::fmt;
use std::path::PathBuf;

use super::Engine;
use crate::config::Connection;

/// The step a connection or query failed at. Naming it is the most useful thing a tunnel-first
/// tool can do (PLAN section 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// A script run on this machine before connecting (PLAN-CONNECT-SCRIPT): before anything
    /// else, as it may be what opens the way.
    Script,
    /// Getting the login's token (Entra ID): before anything goes over the network, so a
    /// missing or signed-out Azure CLI fails at once.
    Token,
    /// Resolving the SSH host's or the database host's name.
    Dns,
    /// TCP to the SSH host.
    SshTcp,
    /// The SSH host key: unknown or changed.
    HostKey,
    SshAuth,
    /// The `direct-tcpip` channel from the SSH host to the database `host:port`.
    Channel,
    /// TCP straight to the database, without SSH.
    Tcp,
    /// Opening a SQLite file.
    File,
    Tls,
    /// The database login.
    Login,
    /// A statement the server rejected or that failed while running.
    Query,
    /// Loading the schema tree.
    Schema,
    /// The connection dropped.
    Disconnected,
    /// The driver itself: an unexpected protocol message or a value it could not decode.
    Driver,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Script => "script before connecting",
            Stage::Token => "sign-in token",
            Stage::Dns => "name lookup",
            Stage::SshTcp => "connection to the SSH host",
            Stage::HostKey => "SSH host key",
            Stage::SshAuth => "SSH authentication",
            Stage::Channel => "SSH channel to the database",
            Stage::Tcp => "connection to the database",
            Stage::File => "database file",
            Stage::Tls => "TLS",
            Stage::Login => "database login",
            Stage::Query => "query",
            Stage::Schema => "schema",
            Stage::Disconnected => "connection lost",
            Stage::Driver => "driver",
        }
    }

    /// Whether a failure at this stage means the session could not be opened, or was lost,
    /// rather than that what was asked of an open session failed: the steps of connecting from
    /// the script before connecting and the sign-in token to the database login, and a
    /// connection that dropped. The schema tree tells the two apart: after a failure to connect
    /// it asks nothing more by itself for a while, as each request would dial the server again
    /// (running the script again, with its password and host key questions), while after any
    /// other failure only the level that failed waits. The match names every stage, so a new
    /// one has to be placed on one side.
    pub fn is_connect(self) -> bool {
        match self {
            Stage::Script
            | Stage::Token
            | Stage::Dns
            | Stage::SshTcp
            | Stage::HostKey
            | Stage::SshAuth
            | Stage::Channel
            | Stage::Tcp
            | Stage::File
            | Stage::Tls
            | Stage::Login
            | Stage::Disconnected => true,
            Stage::Query | Stage::Schema | Stage::Driver => false,
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Where in the SQL text an error points, as precisely as the server says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlPosition {
    /// A byte offset into the text of the run. PostgreSQL reports a 1-based character position;
    /// [`SqlPosition::from_char_position`] converts it.
    Offset(usize),
    /// A 1-based line in that text (MSSQL, MySQL).
    Line(u32),
}

impl SqlPosition {
    /// Converts PostgreSQL's 1-based character position in `sql` to a byte offset.
    pub fn from_char_position(sql: &str, position: usize) -> SqlPosition {
        let idx = position.saturating_sub(1);
        let off = sql.char_indices().nth(idx).map(|(i, _)| i).unwrap_or(sql.len());
        SqlPosition::Offset(off)
    }

    /// The position in the whole editor text, when the statement started at byte `offset`,
    /// which is on 1-based line `line` there.
    pub fn shifted(self, offset: usize, line: u32) -> SqlPosition {
        match self {
            SqlPosition::Offset(o) => SqlPosition::Offset(o + offset),
            SqlPosition::Line(l) => SqlPosition::Line(l + line.saturating_sub(1)),
        }
    }
}

/// A SQLSTATE: five upper-case letters or digits, nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SqlState([u8; 5]);

impl SqlState {
    pub fn parse(s: &str) -> Option<SqlState> {
        let b = s.as_bytes();
        if b.len() != 5 || !b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return None;
        }
        Some(SqlState([b[0], b[1], b[2], b[3], b[4]]))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("")
    }

    /// The first two characters: the class (`42` syntax or access rule, `22` data, …).
    pub fn class(&self) -> &str {
        &self.as_str()[..2]
    }
}

impl fmt::Display for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A KQL error code, as Azure Monitor Logs sends it in the innermost error of a 400: an
/// upper-case letter, then up to eleven more upper-case letters and digits, such as `SYN0002`
/// (the query could not be parsed) or `SEM0100` (a name it could not resolve).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KqlCode {
    bytes: [u8; KqlCode::MAX],
    len: u8,
}

impl KqlCode {
    const MAX: usize = 12;

    pub fn parse(s: &str) -> Option<KqlCode> {
        let b = s.as_bytes();
        if b.is_empty() || b.len() > KqlCode::MAX || !b[0].is_ascii_uppercase() || !b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return None;
        }
        let mut bytes = [0; KqlCode::MAX];
        bytes[..b.len()].copy_from_slice(b);
        Some(KqlCode { bytes, len: b.len() as u8 })
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    /// A syntax error (`SYN…`): the server gives its line and position.
    pub fn is_syntax(&self) -> bool {
        self.as_str().starts_with("SYN")
    }

    /// A semantic error (`SEM…`): a name or type the server could not resolve, without a
    /// position.
    pub fn is_semantic(&self) -> bool {
        self.as_str().starts_with("SEM")
    }
}

impl fmt::Display for KqlCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The server's code for an error: PostgreSQL's SQLSTATE, a number (MySQL's errno, SQL
/// Server's message number, SQLite's extended result code), or a KQL code (Azure Monitor Logs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    SqlState(SqlState),
    Number(i64),
    Kql(KqlCode),
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ErrorCode::SqlState(s) => s.fmt(f),
            ErrorCode::Number(n) => n.fmt(f),
            ErrorCode::Kql(k) => k.fmt(f),
        }
    }
}

/// A failure from a driver. The message is the server's or the network's, never one that holds a
/// password: drivers build it from error texts only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbError {
    pub stage: Stage,
    pub message: String,
    /// The server's code: PostgreSQL's SQLSTATE, MySQL's error number, SQL Server's message
    /// number, SQLite's extended result code, KQL's code. It is typed where the driver reads it, so nothing
    /// has to tell a number from a SQLSTATE in a text later.
    pub code: Option<ErrorCode>,
    /// The SQLSTATE MySQL sends besides its error number. It is coarse (`HY000` covers many
    /// errors), which is why the number is the code, but it gives the class of a number that
    /// nothing here knows. The number is otherwise only inside the message, which must not be
    /// read back for it.
    pub state: Option<SqlState>,
    pub position: Option<SqlPosition>,
    /// The server refused the statement while preparing it, before anything ran: what it says
    /// then comes from the statement's text and the catalog, not from rows. An error raised
    /// while running can quote, or depend on, the data it met.
    pub at_prepare: bool,
    /// Why the SSH host key was not trusted, as the SSH layer found it, for a
    /// [`Stage::HostKey`] error of the built-in client. The app's host key dialog is laid out
    /// from it, since the message must not be read back. `None` for the system ssh, which
    /// says what failed only in its own words. Boxed: it is rare, and every error carries it.
    pub host_key: Option<Box<HostKeyFailure>>,
    /// What the script printed, for a [`Stage::Script`] error of one that ran and failed.
    /// Boxed for the same reason as `host_key`.
    pub script_output: Option<Box<ScriptOutput>>,
    /// Where the connect was stopped in a way an allow list on the way would stop it, so that
    /// the scripts run before connecting run again (PLAN-CONNECT-SCRIPT section 4). Set where
    /// the failure is read, never from a message. Boxed for the same reason as `host_key`.
    pub blocked: Option<Box<Blocked>>,
    /// What stopped the connect, where the driver can tell it from the kind of an error:
    /// [`DbError::advice`] says what to check from it. Set where the failure is read, never from
    /// a server's message, which may be in the server's own language.
    pub obstacle: Option<Obstacle>,
}

/// What a connect ran into, as the network and the TLS library tell it apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Obstacle {
    /// The address answered that nothing listens on the port.
    Refused,
    /// No answer came in time, or no way leads there.
    NoAnswer,
    /// No address is known for the host's name.
    UnknownName,
    /// The server's certificate was not accepted.
    Certificate(CertificateProblem),
    /// The password or login kept for the connection was given for another server than it goes
    /// to now, and only the user can say that it may go there: this connect asks nothing (an MCP
    /// tab's).
    GivenElsewhere,
}

/// Why a server's certificate was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateProblem {
    /// None of the trusted certificates signed it.
    Untrusted,
    /// It was issued for other names than the profile's host.
    OtherName,
    /// It has run out.
    Expired,
    /// It is valid from a later time on.
    NotYetValid,
}

/// Where a connect was stopped in a way an allow list (a firewall, a server's own list of
/// addresses) on the way would stop it. Never a configuration, DNS, TLS or ordinary login
/// failure: running a script again cannot help those.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The SSH host of this SSH profile could not be reached: its TCP connection, or a jump
    /// host's channel to it, was refused, reset or not answered.
    Ssh(String),
    /// The database's address could not be reached, from here or from the last SSH host.
    Database,
    /// The database server refused this machine's address at the login: SQL Server's 40615
    /// (Azure SQL's firewall), MySQL's 1130, PostgreSQL's missing `pg_hba.conf` entry.
    Login {
        /// The address the server says it refused, when it names one. Behind NAT or a VPN that
        /// is the address to allow, which a lookup from here can get wrong.
        seen: Option<String>,
    },
}

impl Blocked {
    /// The word `KVERO_FAILED_STAGE` holds: `ssh`, `database` or `login`.
    pub fn key(&self) -> &'static str {
        match self {
            Blocked::Ssh(_) => "ssh",
            Blocked::Database => "database",
            Blocked::Login { .. } => "login",
        }
    }
}

/// What a script before connecting printed, stdout and stderr as they came, its last part. It
/// is the user's own program's, but can hold a token (`az` prints them) or a customer's
/// address: it is shown on the screen only, never logged, kept in the history or sent to an
/// MCP client. So it is apart from the error's message, and `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ScriptOutput(String);

impl ScriptOutput {
    pub fn new(text: String) -> ScriptOutput {
        ScriptOutput(text)
    }

    pub fn text(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// The last `n` lines, as the error dialog shows them.
    pub fn last_lines(&self, n: usize) -> &str {
        let text = self.0.trim_end();
        let start = text.char_indices().rev().filter(|(_, c)| *c == '\n').nth(n.saturating_sub(1)).map_or(0, |(i, _)| i + 1);
        if n == 0 { "" } else { &text[start..] }
    }
}

impl fmt::Debug for ScriptOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ScriptOutput({} bytes)", self.0.len())
    }
}

/// Why an SSH host key was not trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyFailure {
    /// The host has a different key of the same type on record: there is no going past it
    /// until the old entry is removed.
    Changed {
        /// `host` or `[host]:port`, as in known_hosts.
        host: String,
        key_type: String,
        /// The key the server presents now.
        fingerprint: String,
        /// The key on record, so the two can be compared; `None` when it could not be read.
        trusted: Option<String>,
        /// When Kvero trusted the key on record, in seconds since 1970 (UTC), from its own
        /// record; `None` for a key trusted outside it, as known_hosts keeps no date.
        trusted_added: Option<u64>,
        known_hosts: PathBuf,
        line: usize,
    },
    /// The key the host presents is marked as revoked.
    Revoked { host: String, fingerprint: String, known_hosts: PathBuf, line: usize },
    /// The user declined an unknown key.
    Rejected { host: String, fingerprint: String },
    /// known_hosts could not be read or written.
    File { known_hosts: PathBuf, reason: String },
}

impl DbError {
    pub fn new(stage: Stage, message: impl Into<String>) -> DbError {
        DbError {
            stage,
            message: message.into(),
            code: None,
            state: None,
            position: None,
            at_prepare: false,
            host_key: None,
            script_output: None,
            blocked: None,
            obstacle: None,
        }
    }

    /// What the connect ran into, if it is known.
    pub fn with_obstacle(mut self, obstacle: Option<Obstacle>) -> DbError {
        self.obstacle = obstacle;
        self
    }

    /// What stopped the connect, where an allow list would stop it.
    pub fn with_blocked(mut self, blocked: Blocked) -> DbError {
        self.blocked = Some(Box::new(blocked));
        self
    }

    /// What the failed script printed, behind a [`Stage::Script`] error.
    pub fn with_script_output(mut self, output: ScriptOutput) -> DbError {
        self.script_output = (!output.is_empty()).then(|| Box::new(output));
        self
    }

    /// The host key failure behind a [`Stage::HostKey`] error.
    pub fn with_host_key(mut self, failure: HostKeyFailure) -> DbError {
        self.host_key = Some(Box::new(failure));
        self
    }

    /// The SQLSTATE `state` as the code (PostgreSQL). A text that is not one leaves the error
    /// without a code: nothing could look it up.
    pub fn with_sqlstate(mut self, state: &str) -> DbError {
        self.code = SqlState::parse(state).map(ErrorCode::SqlState);
        self
    }

    /// A number as the code: SQL Server's message number, SQLite's extended result code.
    pub fn with_number(mut self, number: i64) -> DbError {
        self.code = Some(ErrorCode::Number(number));
        self
    }

    /// KQL's code (`SYN0002`) as the code. A text that is not one leaves the error without a
    /// code.
    pub fn with_kql_code(mut self, code: &str) -> DbError {
        self.code = KqlCode::parse(code).map(ErrorCode::Kql);
        self
    }

    /// MySQL's error number as the code, with the SQLSTATE it came with.
    pub fn with_errno(mut self, errno: u32, state: &str) -> DbError {
        self.code = Some(ErrorCode::Number(i64::from(errno)));
        self.state = SqlState::parse(state);
        self
    }

    /// Marks the error as raised while the statement was prepared.
    pub fn at_prepare(mut self) -> DbError {
        self.at_prepare = true;
        self
    }

    pub fn with_position(mut self, position: SqlPosition) -> DbError {
        self.position = Some(position);
        self
    }

    /// The error's SQLSTATE: its code where that is one, else the one MySQL sent besides its
    /// number.
    pub fn sqlstate(&self) -> Option<SqlState> {
        match self.code {
            Some(ErrorCode::SqlState(s)) => Some(s),
            _ => self.state,
        }
    }

    /// The code as the server names it: the SQLSTATE where there is one (PostgreSQL, MySQL),
    /// else the number (SQL Server, SQLite) or KQL's code.
    pub fn server_code(&self) -> Option<String> {
        self.sqlstate().map(|s| s.to_string()).or_else(|| self.code.map(|c| c.to_string()))
    }
}

impl DbError {
    /// The error as the user reads it, from a server of `engine`: the stage first where it
    /// tells where to look (the SSH host, TLS, the login), but not for a statement the server
    /// rejected, then the message, then the server's code where it is something to look up:
    /// SQL Server's message number, PostgreSQL's SQLSTATE, KQL's code. MySQL's error number is
    /// in its message already, so its SQLSTATE is left out, as are SQLite's bare result codes.
    pub fn describe(&self, engine: Engine) -> String {
        let code = match (engine, self.code) {
            (Engine::Mssql, Some(ErrorCode::Number(n))) => Some(format!("Msg {n}")),
            (Engine::Postgres, Some(ErrorCode::SqlState(s))) => Some(format!("SQLSTATE {s}")),
            (Engine::AzureLogs, Some(ErrorCode::Kql(k))) => Some(k.to_string()),
            _ => None,
        };
        self.text(code.as_deref())
    }

    /// What to check after a connect of `c` that failed so, in one sentence, for the usual
    /// causes; `None` for every other failure. It stands under the error's own text, which stays
    /// as it is. Read from the stage, the kind of the failure and the server's code, not from a
    /// message. Behind an SSH host the network's failures come from its side, so the sentence
    /// says to look from there. For the user alone: an MCP client gets
    /// [`crate::assist::errors::safe_error`]'s fields.
    pub fn advice(&self, c: &Connection) -> Option<&'static str> {
        use CertificateProblem as P;
        use Obstacle as O;
        Some(match (self.stage, self.obstacle) {
            (Stage::Tcp, Some(O::Refused)) => "Nothing listens on that port: check the port, and that the server runs.",
            (Stage::Tcp, Some(O::NoAnswer)) => "Nothing answered there: a firewall may be in the way, or the connection needs an SSH host.",
            // Behind SSH the only name looked up here is the SSH host's.
            (Stage::Dns, Some(O::UnknownName)) if c.ssh.is_some() => "Check the SSH host's name in the SSH profile.",
            (Stage::Dns, Some(O::UnknownName)) => "Check the host. If only an SSH host knows this name, the connection has to go through that SSH host.",
            (Stage::SshTcp, Some(O::Refused)) => {
                "Nothing listens on that port of the SSH host: check the port in the SSH profile, and that its SSH server runs."
            }
            (Stage::SshTcp, Some(O::NoAnswer)) => "The SSH host did not answer: check its name in the SSH profile, and whether a firewall is in the way.",
            (Stage::Channel, obstacle) => match (self.blocked.as_deref()?, obstacle) {
                (Blocked::Ssh(_), _) => "The jump host could not reach the next SSH host: check that host and its port as the jump host sees them.",
                (_, Some(O::Refused)) => {
                    "The refusal came from the SSH host's side: nothing listens on that port there. Check the host and the port as the SSH host sees them."
                }
                (_, Some(O::NoAnswer)) => {
                    "The SSH host got no answer: check the host and the port as the SSH host sees them, and whether a firewall is between the two."
                }
                (_, Some(O::UnknownName)) => "The SSH host does not know this name: check the host as the SSH host sees it.",
                _ => "The SSH host could not connect there: check the host and the port as the SSH host sees them.",
            },
            (Stage::Tls, Some(O::Certificate(p))) => match p {
                P::Untrusted if c.tls_ca.is_some() => "The CA certificates of the connection did not sign the server's certificate: check that file.",
                P::Untrusted => {
                    "This computer does not know who signed the server's certificate: if you trust the signer, name its certificate file as tls_ca in connections.toml."
                }
                P::OtherName => "The server's certificate is for another name: use the host name it was issued for.",
                P::Expired => "The server's certificate has run out: the server needs a new one, or this computer's clock is wrong.",
                P::NotYetValid => "The server's certificate is not valid yet: check this computer's clock.",
            },
            (Stage::Login, _) => self.login_advice(c)?,
            _ => return None,
        })
    }

    /// [`DbError::advice`] on a login the server refused, by the server's code: a wrong user or
    /// password, or a database it does not have. A Windows or Entra ID login has no password in
    /// the profile, and its error says what the refusal means there.
    fn login_advice(&self, c: &Connection) -> Option<&'static str> {
        let code = self.code?;
        let sqlstate = |s: &str| matches!(code, ErrorCode::SqlState(c) if c.as_str() == s);
        let number = |n: &[i64]| matches!(code, ErrorCode::Number(c) if n.contains(&c));
        let (login, database) = match c.engine {
            Engine::Postgres => (sqlstate("28P01"), sqlstate("3D000")),
            // 1698 is what MariaDB, and MySQL with a socket login, say for 1045.
            Engine::Mysql => (number(&[1045, 1698]), number(&[1044, 1049])),
            Engine::Mssql => (number(&[18456]) && c.uses_password(), number(&[4060])),
            Engine::Sqlite | Engine::AzureLogs => (false, false),
        };
        if login {
            return Some("Check the user and the password.");
        }
        // SQL Server's 4060 and MySQL's 1044 are the same for a database the server does not have
        // and one this login may not open; MySQL says 1049 only to a login that may open any.
        let either = c.engine == Engine::Mssql || number(&[1044]);
        database.then_some(if either {
            "Check the database: the server has none of that name, or this user may not open it."
        } else {
            "Check the database: the server has none of that name."
        })
    }

    /// The stage (unless it is the query), the message and `code` in parentheses.
    fn text(&self, code: Option<&str>) -> String {
        let mut s = if self.stage == Stage::Query { self.message.clone() } else { format!("{}: {}", self.stage, self.message) };
        if let Some(code) = code {
            s.push_str(&format!(" ({code})"));
        }
        s
    }
}

/// Without the server's dialect at hand (logs), the code shows as the server names it, since it
/// cannot be told whether it means something; [`DbError::describe`] is what the user reads.
impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text(self.server_code().as_deref()))
    }
}

impl std::error::Error for DbError {}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_positions_shift_and_convert() {
        let sql = "SELECT 'ä', x";
        assert_eq!(SqlPosition::from_char_position(sql, 13), SqlPosition::Offset(13));
        assert_eq!(SqlPosition::from_char_position(sql, 1), SqlPosition::Offset(0));
        assert_eq!(SqlPosition::Offset(3).shifted(100, 5), SqlPosition::Offset(103));
        assert_eq!(SqlPosition::Line(2).shifted(100, 5), SqlPosition::Line(6));
        let e = DbError::new(Stage::Channel, "connection refused").with_number(2);
        assert_eq!(e.to_string(), "SSH channel to the database: connection refused (2)");
    }

    /// The steps of opening a session, the script before connecting among them, and a lost
    /// connection are failures to connect; a statement, a schema level and the driver are not.
    #[test]
    fn connect_stages() {
        use Stage::*;
        let connect = [Script, Token, Dns, SshTcp, HostKey, SshAuth, Channel, Tcp, File, Tls, Login, Disconnected];
        let other = [Query, Schema, Driver];
        for s in connect {
            assert!(s.is_connect(), "{s:?}");
        }
        for s in other {
            assert!(!s.is_connect(), "{s:?}");
        }
    }

    /// What the user reads: no stage before a rejected statement, and a code only where it is
    /// worth looking up.
    #[test]
    fn errors_as_the_user_reads_them() {
        let e = DbError::new(Stage::Query, "no such column: totl").with_number(1);
        assert_eq!(e.describe(Engine::Sqlite), "no such column: totl");
        let e = DbError::new(Stage::Query, "Invalid object name 'ordrs'.").with_number(208);
        assert_eq!(e.describe(Engine::Mssql), "Invalid object name 'ordrs'. (Msg 208)");
        let e = DbError::new(Stage::Query, "column \"nope\" does not exist").with_sqlstate("42703");
        assert_eq!(e.describe(Engine::Postgres), "column \"nope\" does not exist (SQLSTATE 42703)");
        let e = DbError::new(Stage::Query, "Unknown column 'x' in 'field list' (error 1054)").with_errno(1054, "42S22");
        assert_eq!(e.describe(Engine::Mysql), "Unknown column 'x' in 'field list' (error 1054)");
        // A stage that says where to look stays.
        let e = DbError::new(Stage::Login, "password authentication failed for user \"report\"").with_sqlstate("28P01");
        assert_eq!(e.describe(Engine::Postgres), "database login: password authentication failed for user \"report\" (SQLSTATE 28P01)");
        let e = DbError::new(Stage::Tls, "certificate has expired");
        assert_eq!(e.describe(Engine::Mssql), "TLS: certificate has expired");
        assert_eq!(DbError::new(Stage::Query, "x").with_number(1).to_string(), "x (1)");
        let e = DbError::new(Stage::Query, "Query could not be parsed at 'by' on line [3,22]").with_kql_code("SYN0002");
        assert_eq!(e.describe(Engine::AzureLogs), "Query could not be parsed at 'by' on line [3,22] (SYN0002)");
        assert_eq!(e.server_code().as_deref(), Some("SYN0002"));
    }

    /// What to check after a failed connect, from the stage, the kind of the failure and the
    /// server's code: never from the message, which is another language's here. Behind an SSH
    /// host the same failure of the network is one of its side.
    #[test]
    fn what_to_check_after_a_failed_connect() {
        use crate::config::DbAuth;
        let direct = Connection::new(Engine::Postgres);
        let behind = Connection { ssh: Some("jump".into()), ..direct.clone() };
        let e = |stage, obstacle| DbError::new(stage, "Verbindungsaufbau abgelehnt").with_obstacle(obstacle);
        let says = |e: &DbError, c: &Connection, words: &[&str]| {
            let a = e.advice(c).unwrap_or_else(|| panic!("nothing for {e:?}"));
            assert!(words.iter().all(|w| a.contains(w)), "{a:?} without {words:?}");
        };
        says(&e(Stage::Tcp, Some(Obstacle::Refused)), &direct, &["check the port", "the server runs"]);
        says(&e(Stage::Tcp, Some(Obstacle::NoAnswer)), &direct, &["firewall", "SSH host"]);
        says(&e(Stage::Dns, Some(Obstacle::UnknownName)), &direct, &["Check the host", "only an SSH host knows"]);
        says(&e(Stage::Dns, Some(Obstacle::UnknownName)), &behind, &["the SSH host's name"]);
        says(&e(Stage::SshTcp, Some(Obstacle::Refused)), &behind, &["port of the SSH host", "SSH profile"]);
        says(&e(Stage::SshTcp, Some(Obstacle::NoAnswer)), &behind, &["SSH host did not answer"]);
        let channel = |obstacle| e(Stage::Channel, obstacle).with_blocked(Blocked::Database);
        for (obstacle, words) in [
            (Some(Obstacle::Refused), "nothing listens on that port there"),
            (Some(Obstacle::NoAnswer), "got no answer"),
            (Some(Obstacle::UnknownName), "does not know this name"),
            (None, "could not connect there"),
        ] {
            says(&channel(obstacle), &behind, &[words, "the SSH host sees"]);
        }
        says(&e(Stage::Channel, Some(Obstacle::Refused)).with_blocked(Blocked::Ssh("inner".into())), &behind, &["jump host", "next SSH host"]);
        // A channel the SSH server does not allow says so itself, as does any other failure.
        for quiet in [e(Stage::Channel, None), e(Stage::Tcp, None), e(Stage::Query, None), e(Stage::SshAuth, None), e(Stage::Disconnected, None)] {
            assert_eq!(quiet.advice(&behind), None, "{quiet:?}");
        }

        use CertificateProblem as P;
        let tls = |p| e(Stage::Tls, Some(Obstacle::Certificate(p)));
        says(&tls(P::Untrusted), &direct, &["does not know who signed", "tls_ca in connections.toml"]);
        says(&tls(P::Untrusted), &Connection { tls_ca: Some("~/ca.pem".into()), ..direct.clone() }, &["did not sign", "that file"]);
        says(&tls(P::OtherName), &direct, &["another name"]);
        says(&tls(P::Expired), &direct, &["run out"]);
        says(&tls(P::NotYetValid), &direct, &["clock"]);

        let refused = |n| DbError::new(Stage::Login, "Anmeldung fehlgeschlagen").with_number(n);
        for (engine, e, words) in [
            (Engine::Postgres, DbError::new(Stage::Login, "x").with_sqlstate("28P01"), "the password"),
            (Engine::Postgres, DbError::new(Stage::Login, "x").with_sqlstate("3D000"), "none of that name"),
            (Engine::Mysql, DbError::new(Stage::Login, "x").with_errno(1045, "28000"), "the password"),
            (Engine::Mysql, DbError::new(Stage::Login, "x").with_errno(1049, "42000"), "none of that name."),
            (Engine::Mysql, DbError::new(Stage::Login, "x").with_errno(1044, "42000"), "may not open it"),
            (Engine::Mssql, refused(18456), "the password"),
            (Engine::Mssql, refused(4060), "may not open it"),
        ] {
            says(&e, &Connection::new(engine), &[words]);
        }
        // An address the server does not let in is no wrong password, though PostgreSQL has one
        // code for it and other refusals; and a token or a Windows login has no password.
        let hba = DbError::new(Stage::Login, "no pg_hba.conf entry").with_sqlstate("28000").with_blocked(Blocked::Login { seen: None });
        assert_eq!(hba.advice(&direct), None);
        let entra = Connection { auth: DbAuth::EntraCli, ..Connection::new(Engine::Mssql) };
        assert_eq!(refused(18456).advice(&entra), None);
        // The same number from another server means something else.
        assert_eq!(refused(4060).advice(&Connection::new(Engine::Mysql)), None);
    }

    /// A script's output is the screen's only: its last lines for the dialog, and neither the
    /// error's text nor its `Debug` holds it.
    #[test]
    fn a_scripts_output_stays_out_of_texts() {
        let out = ScriptOutput::new("one\ntwo\nthree token=abc\n\n".into());
        assert_eq!(out.last_lines(2), "two\nthree token=abc");
        assert_eq!(out.last_lines(9), "one\ntwo\nthree token=abc");
        assert_eq!(out.last_lines(0), "");
        let e = DbError::new(Stage::Script, "script fw: ~/bin/fw ended with exit code 3 after 1.2 s").with_script_output(out);
        for shown in [e.to_string(), format!("{e:?}"), e.describe(Engine::Mssql)] {
            assert!(!shown.contains("token=abc"), "{shown}");
        }
        assert!(e.script_output.is_some());
        assert_eq!(DbError::new(Stage::Script, "x").with_script_output(ScriptOutput::new(" \n".into())).script_output, None, "nothing printed");
    }

    /// KQL's codes are letters then letters and digits; anything else is no code.
    #[test]
    fn kql_codes() {
        let syn = KqlCode::parse("SYN0002").unwrap();
        assert!(syn.is_syntax() && !syn.is_semantic());
        assert_eq!(syn.as_str(), "SYN0002");
        assert!(KqlCode::parse("SEM0100").unwrap().is_semantic());
        for bad in ["", "syn0002", "0SYN", "SYN-0002", "SYN0002SYN0002", "SÄM1"] {
            assert_eq!(KqlCode::parse(bad), None, "{bad}");
        }
        assert_eq!(DbError::new(Stage::Query, "x").with_kql_code("nope").code, None);
    }
}
