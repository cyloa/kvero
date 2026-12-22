//! The MySQL and MariaDB driver: `mysql_async` over the text protocol, TLS through `rustls` with
//! the `aws-lc-rs` provider, the hybrid post-quantum key exchange first ([`crate::tls`]).
//!
//! `mysql_async` connects by address only (it cannot be given a stream), so it always goes to a
//! single-accept loopback port of our own ([`Endpoint`]), which pipes the connection to a stream
//! along the route: an SSH channel ([`crate::session::open_stream`]) or a plain TCP connection.
//! The session keeps the pipe for as long as the connection lives. The pipe is what lets the
//! session notice a connection the server closed while it was idle ([`crate::watch`]):
//! `mysql_async` itself reads the socket only while a request is answered, and it does not let
//! us look at its socket. TLS checks the certificate against the database host as written in the
//! profile, not `127.0.0.1` (`with_danger_tls_hostname_override`). `prefer_socket` is turned off:
//! after a TCP login to a loopback address `mysql_async` would otherwise switch to the server's
//! Unix socket path, which on this machine is a different server, or none.
//!
//! Why not a Unix socket in a private directory instead of the loopback port (PLAN section 7):
//! over a socket `mysql_async` neither starts TLS nor encrypts the password for
//! `caching_sha2_password`'s full authentication (it treats a socket as a secure channel and
//! sends the password in clear). The server, which sees a TCP connection from the SSH host,
//! rejects that whenever its password cache is cold, and the password would cross the SSH host's
//! network unprotected. The loopback port is open for one accept only, for at most the login
//! timeout.
//!
//! `mysql_async` builds its own `rustls` configuration and cannot be given one, so the TLS policy
//! of [`crate::tls`] reaches it through its options ([`ssl_opts`]): `verify` trusts the roots the
//! other drivers trust, in the same order ([`crate::tls::roots_der`]: the profile's CA file,
//! else the system's roots), and `mysql_async`'s built-in roots (the same Mozilla list) only
//! where the system has none.
//!
//! `mysql_async` comes patched (`vendor/mysql_async`): what a server may answer to the login, to
//! the reading of its settings and as a result's header gives an error where it panicked, since a
//! panic ends the app (`broken_server.rs`).
//!
//! Values: every value comes as the server's text; integers become numbers, `bit(n)` its number,
//! binary strings and blobs bytes, everything else (decimals, floats, dates, JSON) stays the
//! server's exact text. Cancel is `KILL QUERY <id>` on a second connection along the same route.
//! Warnings of a statement of the user's are fetched with `SHOW WARNINGS` and become messages.
//!
//! The client's statements (the driver's `run_mcp`) go through the binary protocol instead:
//! prepared, then executed by their handle. `mysql_async` always asks for multi-statement
//! support at login (`get_capabilities`), so a text that the lexer takes for one statement but
//! the server splits in two would run both through the text protocol; a prepared statement is
//! one statement by the protocol. Its values come typed and are written as the text protocol
//! would have sent them.
//!
//! The parts: `values.rs` names the types and stores the values, `float.rs` writes the binary
//! protocol's floats as the text protocol does, `schema.rs` answers the schema tree,
//! `temporary.rs` keeps the names of the session's temporary tables.

#[cfg(test)]
mod broken_server;
mod float;
mod schema;
mod temporary;
mod values;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use self::temporary::Temporaries;
use kvero_core::assist::shape::PlanStep;
use kvero_core::collate::Order;
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{
    Blocked, Column, ColumnKind, DbError, Engine, ErrorCode, FromSchema, Message, MessageLevel, SchemaSource, SqlPosition, Stage, TextRules,
};
use kvero_core::result::ChunkBuilder;
use kvero_core::secrets::Secret;
use kvero_core::sql::{Dialect, Script};
use mysql_async::consts::{ColumnType, StatusFlags};
use mysql_async::prelude::{Protocol, Queryable};
use mysql_async::{BinaryProtocol, Conn, Opts, OptsBuilder, QueryResult, SslOpts, TextProtocol, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use self::schema::enum_values;
use self::values::{Conv, collation_rules, describe, push_binary, push_value, text_of};
use crate::cancel::{Run, Runs, SendCancel};
use crate::delivery::ResultWriter;
use crate::driver::{self, Driver, Shell, Tally};
use crate::login::{self, LOGIN_TIMEOUT, Login, Refusal};
use crate::session::{ConnectCtx, Route, SessionInfo, SessionLimits, TxState, open_transport, route};
use crate::watch::{Watch, watch};

/// `ER_ACCESS_DENIED_ERROR`.
const ACCESS_DENIED: u16 = 1045;
/// `ER_HOST_NOT_PRIVILEGED`: "Host '…' is not allowed to connect to this MySQL server", sent
/// before the handshake to an address no account is for.
const HOST_NOT_ALLOWED: u16 = 1130;
/// `ER_QUERY_INTERRUPTED`: what `KILL QUERY` makes of the statement.
const QUERY_INTERRUPTED: u16 = 1317;
/// `ER_LOCK_DEADLOCK`: the server rolled the whole transaction back.
const LOCK_DEADLOCK: u16 = 1213;
/// `ER_LOCK_WAIT_TIMEOUT`: the statement was rolled back, the whole transaction only with
/// `innodb_rollback_on_timeout`.
const LOCK_WAIT_TIMEOUT: u16 = 1205;
/// `ER_UNSUPPORTED_PS`: the statement cannot be prepared (an EXPLAIN on older servers).
const UNSUPPORTED_PS: i64 = 1295;

/// The largest `net_write_timeout` the servers take, in seconds (a year).
const NET_WRITE_TIMEOUT_MAX: u64 = 31_536_000;

/// The `net_write_timeout` of a session whose results stay paused for `paused_timeout` at most
/// (`None`: for good), in seconds: a minute more, so the engine ends a paused result, not the
/// server.
fn write_timeout(paused_timeout: Option<Duration>) -> u64 {
    paused_timeout.map_or(NET_WRITE_TIMEOUT_MAX, |t| t.as_secs().saturating_add(60).min(NET_WRITE_TIMEOUT_MAX))
}

fn set_write_timeout(seconds: u64) -> String {
    format!("SET SESSION net_write_timeout = {seconds}")
}

// ---------------------------------------------------------------------------------------------
// The way to the server

/// Where `mysql_async` connects to: a loopback port that accepts one connection and pipes it to
/// the server. Dropping it ends the pipe.
struct Endpoint {
    addr: SocketAddr,
    /// The stream to the server, watched for its end.
    watch: Watch,
    pipe: JoinHandle<()>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.pipe.abort();
    }
}

/// Opens the way to `host:port` along `route` (reporting the stages that passed) and a loopback
/// port piped to it.
async fn endpoint(route: &Route, host: &str, port: u16, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Endpoint, DbError> {
    let stream = open_transport(route, host, port, progress).await?;
    let loopback_error = |e: std::io::Error| DbError::new(Stage::Tcp, format!("cannot open a loopback port: {e}"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(loopback_error)?;
    let addr = listener.local_addr().map_err(loopback_error)?;
    let (mut server, watch) = watch(stream);
    let pipe = tokio::spawn(async move {
        let accepted = tokio::time::timeout(LOGIN_TIMEOUT, listener.accept()).await;
        // Exactly one connection: the port closes before any data flows. Until then any local
        // user can connect to it, on a machine shared with others (PLAN section 7 accepts
        // this): who comes first reaches the server through this route, though not past its
        // login, and the session itself then fails to connect.
        drop(listener);
        if let Ok(Ok((mut client, _))) = accepted {
            let _ = client.set_nodelay(true);
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        }
    });
    Ok(Endpoint { addr, watch, pipe })
}

/// The connection options for one attempt.
struct Options<'a> {
    conn: &'a Connection,
    host: &'a str,
    user: &'a str,
    password: Option<&'a Secret>,
    tls: bool,
}

/// The options of one connection. Its TLS options ([`ssl_opts`]) are made for it rather than
/// kept: with the system's roots they hold over 100 KB of certificates, of which `mysql_async`
/// keeps a copy with each connection anyway.
fn opts(l: &Options<'_>, ep: &Endpoint) -> Result<Opts, DbError> {
    let mut b = OptsBuilder::default()
        .ip_or_hostname(ep.addr.ip().to_string())
        .tcp_port(ep.addr.port())
        .prefer_socket(false)
        .user(Some(l.user))
        .pass(l.password.map(|p| p.expose().to_string()))
        .db_name(l.conn.database.clone().filter(|d| !d.is_empty()))
        .stmt_cache_size(0)
        .wait_timeout(None);
    if l.conn.read_only {
        b = b.init(vec!["SET SESSION TRANSACTION READ ONLY"]);
    }
    if l.tls {
        b = b.ssl_opts(ssl_opts(l.conn, l.host)?);
    }
    Ok(b.into())
}

/// The TLS options of `conn`'s mode for the database `host` it names, `None` for `off`. A CA file
/// that cannot be read is refused here, in the words of every other driver.
///
/// `verify` trusts [`crate::tls::roots_der`] alone, where it gives any, and checks the
/// certificate against `host`, not the loopback port. `prefer` and `require` take any
/// certificate: `mysql_async`'s verifier then passes the certificate unchecked but still has
/// `rustls` check the handshake's signature with its key, as [`crate::tls::unchecked`] does.
/// `rustls` reads the whole certificate for that, so unlike there a certificate that is not
/// X.509 v3 fails the handshake.
fn ssl_opts(conn: &Connection, host: &str) -> Result<Option<SslOpts>, DbError> {
    let ssl = SslOpts::default();
    let ssl = match conn.tls() {
        TlsMode::Off => return Ok(None),
        TlsMode::Prefer | TlsMode::Require => ssl.with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true),
        TlsMode::Verify => {
            let ssl = match crate::tls::roots_der(conn.tls_ca.as_deref())? {
                // One buffer per certificate in DER: `mysql_async` takes a buffer without PEM
                // markers as a single certificate.
                Some(roots) => ssl.with_root_certs(roots.into_iter().map(|c| c.to_vec().into()).collect()).with_disable_built_in_roots(true),
                None => ssl,
            };
            ssl.with_danger_tls_hostname_override(Some(host.to_string()))
        }
    };
    Ok(Some(ssl))
}

// ---------------------------------------------------------------------------------------------
// Errors

/// The line in `near '…' at line N`, MySQL's syntax error position.
fn error_line(message: &str) -> Option<u32> {
    let i = message.rfind(" at line ")?;
    message[i + 9..].trim().parse().ok()
}

fn tls_error(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("tls") || t.contains("ssl") || t.contains("certificate")
}

/// A driver error from a `mysql_async` one, at `stage` unless it says where it failed: TLS, or a
/// connection that dropped. At [`Stage::Login`] an I/O error that names TLS is the handshake's;
/// what is not TLS there, the login puts at its own stage ([`login::at_login`]).
fn map_error(e: &mysql_async::Error, stage: Stage) -> DbError {
    use mysql_async::{DriverError, Error as E, IoError};
    match e {
        E::Server(s) => {
            let mut err = DbError::new(stage, format!("{} (error {})", s.message, s.code)).with_errno(u32::from(s.code), &s.state);
            if let Some(line) = error_line(&s.message).filter(|_| matches!(s.code, 1064 | 1149)) {
                err = err.with_position(SqlPosition::Line(line));
            }
            err
        }
        E::Io(IoError::Tls(t)) => DbError::new(Stage::Tls, t.to_string()).with_obstacle(crate::tls::certificate_problem(t)),
        E::Io(IoError::Io(io)) => {
            let text = io.to_string();
            if tls_error(&text) && stage == Stage::Login {
                return DbError::new(Stage::Tls, text).with_obstacle(crate::tls::certificate_problem(io));
            }
            DbError::new(Stage::Disconnected, text)
        }
        E::Driver(DriverError::NoClientSslFlagFromServer) => DbError::new(Stage::Tls, "the server does not support TLS"),
        E::Driver(DriverError::ConnectionClosed) => DbError::new(Stage::Disconnected, e.to_string()),
        E::Driver(DriverError::UnknownAuthPlugin { name }) => {
            DbError::new(stage, format!("the server asks this account to log in with the plugin {name}, which Kvero does not support"))
        }
        // Of the login without TLS, where the password goes encrypted with that key.
        E::Driver(DriverError::InvalidPublicKey) => DbError::new(stage, "the public key the server sent for the password cannot be used"),
        E::Driver(DriverError::PasswordTooLong) => DbError::new(stage, "the password is too long for the server's public key; over TLS it would not need one"),
        other => DbError::new(stage, other.to_string()),
    }
}

/// A row of `SHOW WARNINGS` (level, code, message) as a message.
fn warning_message(level: &str, code: &str, message: String) -> Message {
    let level = match level {
        "Error" => MessageLevel::Error,
        "Note" => MessageLevel::Info,
        _ => MessageLevel::Warning,
    };
    Message { level, text: format!("{message} ({code})"), rows_affected: None }
}

/// The words the statement `sql` starts with, at most `n` of them, upper-cased: what its kind is
/// read from (its [`Head`](kvero_core::sql::Head)).
fn head_words(sql: &str, n: usize) -> Vec<String> {
    let script = Script::new(Dialect::Mysql, sql);
    script.statements().next().map(|s| s.head().words().take(n).map(str::to_ascii_uppercase).collect()).unwrap_or_default()
}

/// The transaction state the server reported at the end of a statement. MySQL and MariaDB set
/// `SERVER_STATUS_IN_TRANS` in every OK packet, so this also covers `autocommit` turned off,
/// implicit commits and `ROLLBACK AND CHAIN`.
fn tx_of(status: StatusFlags) -> TxState {
    if status.contains(StatusFlags::SERVER_STATUS_IN_TRANS) { TxState::Open } else { TxState::Idle }
}

/// The transaction state after a statement failed, which an error packet does not tell: a
/// deadlock rolls the whole transaction back, and so does a lock wait timeout with
/// `innodb_rollback_on_timeout`; other errors roll back the statement only.
fn tx_after_error(code: u16, rollback_on_timeout: bool, before: TxState) -> TxState {
    match code {
        LOCK_DEADLOCK => TxState::Idle,
        LOCK_WAIT_TIMEOUT if rollback_on_timeout => TxState::Idle,
        _ => before,
    }
}

/// The transaction state after a statement that starts with `words` (up to three, upper-cased),
/// as far as its text tells, should the server not have sent its status.
fn tx_after_words(words: &[String], before: TxState) -> TxState {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["BEGIN", ..] | ["START", "TRANSACTION", ..] => TxState::Open,
        ["COMMIT", ..] | ["ROLLBACK"] | ["ROLLBACK", "WORK", ..] => TxState::Idle,
        ["ROLLBACK", next, ..] if *next != "TO" => TxState::Idle,
        // Statements that commit implicitly.
        ["CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "LOCK" | "UNLOCK", ..] => TxState::Idle,
        _ => before,
    }
}

// ---------------------------------------------------------------------------------------------
// Reading a response

/// Reads the result sets of one statement into the run, for either protocol: a
/// [`ResultWriter`], and what MySQL's columns and values need besides.
struct Response<'t, 'o> {
    w: ResultWriter<'t, 'o>,
    /// The statement changes rows: its row count is said even when 0.
    dml: bool,
    /// The server is MariaDB, which writes some values unlike MySQL.
    mariadb: bool,
    /// What each collation id ignores, for the text columns.
    collations: Arc<HashMap<u16, TextRules>>,
    /// The session's temporary tables, whose columns name no source.
    temporary: Arc<Temporaries>,
}

impl Response<'_, '_> {
    /// Takes in a statement's end without result columns: its row count and info.
    fn no_columns(&mut self, n: u64, info: String) {
        if n > 0 || self.dml {
            self.w.affected(n);
        }
        if !self.w.dropping() && !info.is_empty() {
            self.w.message(Message::info(info));
        }
    }

    /// A result set's columns, and what each column's values become.
    fn start_set(&mut self, cols: &[mysql_async::Column]) -> (Vec<Conv>, Vec<(ColumnType, u8)>) {
        let columns: Vec<Column> = cols.iter().map(|c| column(c, &self.collations, &self.temporary)).collect();
        self.w.start_set(&columns);
        let convs = cols.iter().map(|c| describe(c).1).collect();
        let types = cols.iter().map(|c| (c.column_type(), c.decimals())).collect();
        (convs, types)
    }

    /// Reads a statement's response, in either protocol, into the run.
    async fn read<P: Values>(&mut self, result: &mut QueryResult<'_, '_, P>) -> Result<(), mysql_async::Error> {
        loop {
            match result.columns().filter(|c| !c.is_empty()) {
                None => {
                    let (n, info) = (result.affected_rows(), result.info().into_owned());
                    self.no_columns(n, info);
                    result.next().await?;
                }
                Some(cols) => {
                    let (convs, types) = self.start_set(&cols);
                    while let Some(row) = result.next().await? {
                        let Some(b) = self.w.row() else { continue };
                        for (i, conv) in convs.iter().enumerate() {
                            P::push(b, *conv, types[i], row.as_ref(i), self.mariadb);
                        }
                        self.w.end_row().await;
                    }
                    self.w.end_set().await;
                }
            }
            if result.is_empty() {
                return Ok(());
            }
        }
    }
}

/// How the values of a protocol go into a chunk: the text protocol's as the server wrote them,
/// the binary protocol's typed, written as the text protocol would have sent them.
trait Values: Protocol {
    fn push(b: &mut ChunkBuilder, conv: Conv, ty: (ColumnType, u8), v: Option<&Value>, mariadb: bool);
}

impl Values for TextProtocol {
    fn push(b: &mut ChunkBuilder, conv: Conv, _: (ColumnType, u8), v: Option<&Value>, _: bool) {
        push_value(b, conv, v);
    }
}

impl Values for BinaryProtocol {
    fn push(b: &mut ChunkBuilder, conv: Conv, ty: (ColumnType, u8), v: Option<&Value>, mariadb: bool) {
        push_binary(b, conv, ty, v, mariadb);
    }
}

/// A result column as the server describes it, its text compared by the rules of the collation
/// the result reports, which is the connection's. A column of a table that holds text names
/// that table column, whose own collation the schema has, and an `ENUM` or `SET` its values'
/// order ([`Driver::schema_of`]); one from an expression (`CAST`, `UNION`) names no table and
/// has neither, and nor does one of a table that may be one of the session's `temporary`
/// tables, which the schema session cannot see: under the name of a base table it would read
/// the base table's.
fn column(c: &mysql_async::Column, collations: &HashMap<u16, TextRules>, temporary: &Temporaries) -> Column {
    let (t, _) = describe(c);
    let text = collations.get(&c.character_set()).copied().unwrap_or_default();
    let table = c.org_table_str();
    let enumerated = matches!(t.as_str(), "enum" | "set");
    let named = !table.is_empty() && !temporary.may_hold(&c.schema_str(), &table);
    let source = (named && (enumerated || c.character_set() != BINARY)).then(|| SchemaSource::MysqlColumn {
        schema: c.schema_str().into_owned(),
        table: table.into_owned(),
        column: c.org_name_str().into_owned(),
        enumerated,
    });
    Column::new(c.name_str(), t.clone(), ColumnKind::from_type_name(Engine::Mysql, &t)).with_text(text).with_schema_source(source)
}

/// The id of the `binary` collation, which the server reports for a column without text
/// (numbers, dates, bytes, JSON).
const BINARY: u16 = 63;

// ---------------------------------------------------------------------------------------------
// The session

/// Sends `KILL QUERY` over a second connection along the same route, for one run of the session
/// (see [`crate::cancel`]), logged in as the session was. The server has carried it out when its
/// answer comes; a `KILL QUERY` that finds the session between statements is forgotten when the
/// next one starts.
struct Canceller {
    login: MyLogin,
    password: Option<Secret>,
    /// The session's thread on the server.
    thread: u32,
    runs: Arc<Runs>,
}

impl SendCancel for Canceller {
    async fn cancel(&self, run: u64) -> Result<(), DbError> {
        let l = &self.login;
        let ep = endpoint(&l.route, &l.host, l.port, &mut |_| {}).await?;
        let login = Options { conn: &l.conn, host: &l.host, user: &l.user, password: self.password.as_ref(), tls: l.tls };
        let mut c = tokio::time::timeout(LOGIN_TIMEOUT, Conn::new(opts(&login, &ep)?))
            .await
            .map_err(|_| DbError::new(Stage::Query, "the cancel connection timed out"))?
            .map_err(|e| map_error(&e, Stage::Query))?;
        let r = if self.runs.commit(run) { c.query_drop(format!("KILL QUERY {}", self.thread)).await } else { Ok(()) };
        let _ = c.disconnect().await;
        drop(ep);
        r.map_err(|e| DbError::new(Stage::Query, format!("the cancel request failed: {e}")))
    }
}

/// An open MySQL or MariaDB session.
pub struct MysqlSession {
    conn: Conn,
    /// The pipe to the server, kept open while the connection lives.
    link: Endpoint,
    shell: Shell,
    runs: Arc<Runs>,
    database: Option<String>,
    version: String,
    tls: bool,
    tx: TxState,
    /// The server's `innodb_rollback_on_timeout`, for the transaction state after a lock wait
    /// timeout.
    rollback_on_timeout: bool,
    /// What each collation id the server reports ignores ([`collation_rules`]).
    collations: Arc<HashMap<u16, TextRules>>,
    /// The same by collation name, lower-cased, for the collations the schema names
    /// ([`Driver::schema_of`]).
    collation_names: HashMap<String, TextRules>,
    /// The names the session's temporary tables may have, from the statements it ran.
    temporary: Arc<Temporaries>,
    /// The `net_write_timeout` the server was last asked for, in seconds ([`write_timeout`]).
    write_timeout: u64,
}

/// The way to the server and how to log in: each login attempt's, a loopback port piped to the
/// server and `mysql_async`'s login over it, and after the login the cancel's ([`Canceller`]).
struct MyLogin {
    conn: Connection,
    route: Route,
    host: String,
    port: u16,
    user: String,
    /// TLS is asked for; `prefer` turns it off for a server without it.
    tls: bool,
}

impl Login for MyLogin {
    type Way = Endpoint;
    type Client = (Conn, Endpoint);

    async fn open(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Endpoint, DbError> {
        endpoint(&self.route, &self.host, self.port, progress).await
    }

    async fn attempt(&mut self, ep: Endpoint, password: Option<&Secret>) -> Result<(Conn, Endpoint), Refusal> {
        let options = Options { conn: &self.conn, host: &self.host, user: &self.user, password, tls: self.tls };
        match Conn::new(opts(&options, &ep).map_err(Refusal::Failed)?).await {
            Ok(c) => Ok((c, ep)),
            Err(e) => {
                // `prefer` takes a plain session from a server without TLS.
                if self.conn.tls() == TlsMode::Prefer
                    && self.tls
                    && matches!(e, mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer))
                {
                    self.tls = false;
                    return Err(Refusal::Again);
                }
                // The server refuses a login without a password as one with a wrong one.
                let rejected = matches!(&e, mysql_async::Error::Server(s) if s.code == ACCESS_DENIED);
                let mut err = map_error(&e, Stage::Login);
                if let mysql_async::Error::Server(s) = &e
                    && s.code == HOST_NOT_ALLOWED
                {
                    err = err.with_blocked(Blocked::Login { seen: host_not_allowed(&s.message) });
                }
                Err(if rejected { Refusal::Password(err) } else { Refusal::Failed(err) })
            }
        }
    }

    fn tls(&self, _: &(Conn, Endpoint)) -> bool {
        self.tls
    }
}

/// The host a 1130 refusal names, "Host '203.0.113.7' is not allowed to connect to this MySQL
/// server": the address (or, where the server looks names up, the name) it saw.
fn host_not_allowed(message: &str) -> Option<String> {
    let rest = message.strip_prefix("Host '")?;
    let host = &rest[..rest.find('\'')?];
    (!host.is_empty() && host.len() <= 255).then(|| host.to_string())
}

/// A table column: its schema, table and name, lower-cased (MySQL's column names ignore case).
type Place = (String, String, String);

/// The table column a row of `information_schema.COLUMNS` describes, from its first three
/// columns.
fn place_of(row: &mysql_async::Row) -> Place {
    let get = |i| text_of(row.as_ref(i)).unwrap_or_default();
    (get(0), get(1), get(2).to_lowercase())
}

/// The condition on `information_schema.COLUMNS` for the tables of `places`, with the values of
/// its parameters; None when none is a table's. The names come from the server's description of a
/// result, so they are never written into the text: how a string is quoted there depends on the
/// session's `sql_mode` (`NO_BACKSLASH_ESCAPES`), and a quote in a name could end it.
fn tables_of<'a>(places: impl Iterator<Item = &'a Place>) -> Option<(String, Vec<Value>)> {
    let mut tables: Vec<(&str, &str)> = places.filter(|p| !p.1.is_empty()).map(|p| (p.0.as_str(), p.1.as_str())).collect();
    tables.sort_unstable();
    tables.dedup();
    if tables.is_empty() {
        return None;
    }
    let which = vec!["(TABLE_SCHEMA = ? AND TABLE_NAME = ?)"; tables.len()].join(" OR ");
    Some((which, tables.iter().flat_map(|&(schema, table)| [Value::from(schema), Value::from(table)]).collect()))
}

/// Connects and logs in (see [`crate::login`]). A password the keyring does not have is asked
/// through the prompt bridge after the server refused the login without one; a rejected stored
/// password is asked again.
pub(crate) async fn connect(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<MysqlSession, DbError> {
    let host = login::host(conn)?;
    let port = login::port(conn)?;
    let user = conn.user.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| "root".to_string());
    // A CA file that cannot be read is refused before anything is sent; each connection reads it
    // again ([`opts`]).
    ssl_opts(conn, &host)?;
    let route = route(ctx, conn).await?;
    let mut login = MyLogin { conn: conn.clone(), route, host, port, user: user.clone(), tls: conn.tls() != TlsMode::Off };
    let ((c, ep), password) = login::log_in(ctx, conn, &user, &mut login, &mut *progress).await?;
    let mut s = MysqlSession::start(c, ep, login, password);
    s.load_info(ctx.limits.paused_timeout).await;
    progress(Stage::Login);
    Ok(s)
}

impl MysqlSession {
    /// The session of a login that worked along `link`, logged in as `login` with `password`,
    /// which its cancels log in with too.
    fn start(c: Conn, link: Endpoint, login: MyLogin, password: Option<Secret>) -> MysqlSession {
        let (major, minor, patch) = c.server_version();
        let tls = login.tls;
        let runs = Arc::new(Runs::default());
        let canceller = Arc::new(Canceller { login, password, thread: c.id(), runs: runs.clone() });
        MysqlSession {
            conn: c,
            link,
            shell: Shell::network(runs.start_with(canceller)),
            runs,
            database: None,
            version: format!("{major}.{minor}.{patch}"),
            tls,
            tx: TxState::Idle,
            rollback_on_timeout: false,
            collations: Arc::default(),
            collation_names: HashMap::new(),
            temporary: Arc::default(),
            write_timeout: 0,
        }
    }

    /// Sets the session up and reads what it needs to know of the server. The helper queries read
    /// rows, not typed tuples, here and below: a value that is not UTF-8 (a database name after
    /// `SET NAMES latin1`) would make the typed conversion panic, and a panic ends the application.
    ///
    /// A paused result leaves the server blocked on writing to the connection, and the server
    /// ends the connection once such a write has waited `net_write_timeout` (60 s by default).
    /// The session's is set beyond the time the engine keeps a result paused; a server that
    /// refuses keeps its own.
    async fn load_info(&mut self, paused_timeout: Option<Duration>) {
        self.write_timeout = write_timeout(paused_timeout);
        let _ = self.conn.query_drop(set_write_timeout(self.write_timeout)).await;
        if let Ok(Some(row)) = self.conn.query_first::<mysql_async::Row, _>("SELECT DATABASE(), VERSION()").await {
            self.database = text_of(row.as_ref(0));
            if let Some(v) = text_of(row.as_ref(1)) {
                self.version = v;
            }
        }
        if let Ok(Some(row)) = self.conn.query_first::<mysql_async::Row, _>("SELECT @@innodb_rollback_on_timeout").await {
            self.rollback_on_timeout = text_of(row.as_ref(0)).as_deref() == Some("1");
        }
        self.load_collations().await;
    }

    /// Reads which collation ids ignore what, so that a pinned text column compares as on the
    /// server. MariaDB lists the ids of its newer collations (`utf8mb4_uca1400_ai_ci`) only in
    /// `COLLATION_CHARACTER_SET_APPLICABILITY`; its tables have no pad attribute. Without the
    /// list, text compares exactly.
    async fn load_collations(&mut self) {
        let mut map = HashMap::new();
        let mut names = HashMap::new();
        for table in ["COLLATIONS", "COLLATION_CHARACTER_SET_APPLICABILITY"] {
            let Ok(rows) = self.conn.query::<mysql_async::Row, _>(format!("SELECT * FROM information_schema.{table}")).await else { continue };
            for row in rows {
                let get = |name: &str| {
                    let i = row.columns_ref().iter().position(|c| c.name_str().eq_ignore_ascii_case(name))?;
                    text_of(row.as_ref(i))
                };
                let id = get("ID").and_then(|s| s.parse::<u16>().ok());
                let Some(name) = get("FULL_COLLATION_NAME").or_else(|| get("COLLATION_NAME")) else { continue };
                let rules = collation_rules(&name, get("PAD_ATTRIBUTE").as_deref());
                names.entry(name.to_ascii_lowercase()).or_insert(rules);
                if let Some(id) = id {
                    map.entry(id).or_insert(rules);
                }
            }
        }
        self.collations = Arc::new(map);
        self.collation_names = names;
    }

    fn is_mariadb(&self) -> bool {
        self.version.contains("MariaDB")
    }

    fn error(&mut self, e: &mysql_async::Error, stage: Stage) -> DbError {
        self.shell.error(map_error(e, stage))
    }

    /// What reads the response of a statement that starts with `words` into `out`.
    fn response<'t, 'o>(&self, out: &'t mut Tally<'o>, words: &[String]) -> Response<'t, 'o> {
        let verb = words.first().map_or("", String::as_str);
        Response {
            w: ResultWriter::new(out, self.shell.cancel()),
            dml: matches!(verb, "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "LOAD"),
            mariadb: self.is_mariadb(),
            collations: self.collations.clone(),
            temporary: self.temporary.clone(),
        }
    }

    /// Ends a statement that starts with `words`, the same way for both protocols: a `KILL
    /// QUERY` of the run's is a cancel, not an error; the transaction state follows the server's
    /// status (or, after an error, what the error rolled back); a `USE` makes the session read
    /// its database again. `warnings` passes the statement's warnings on as messages.
    async fn finish(
        &mut self,
        result: Result<(), mysql_async::Error>,
        dropping: bool,
        run: &Run,
        words: &[String],
        out: &mut Tally<'_>,
        warnings: bool,
    ) -> Result<(), DbError> {
        match result {
            Ok(()) => {}
            Err(mysql_async::Error::Server(s)) if s.code == QUERY_INTERRUPTED && (dropping || run.cancelled()) => {
                out.cancelled();
                return Ok(());
            }
            Err(e) => {
                if let mysql_async::Error::Server(s) = &e {
                    self.tx = tx_after_error(s.code, self.rollback_on_timeout, self.tx);
                }
                return Err(self.error(&e, Stage::Query));
            }
        }
        // `KILL QUERY` ends some statements without an error (`SLEEP` returns 1).
        if run.cancelled() {
            out.cancelled();
        }
        self.tx = match self.conn.last_ok_packet() {
            Some(ok) => tx_of(ok.status_flags()),
            None => tx_after_words(words, self.tx),
        };
        if warnings && self.conn.get_warnings() > 0 && !out.is_cancelled() {
            self.forward_warnings(out).await;
        }
        if words.first().map(String::as_str) == Some("USE")
            && let Ok(Some(row)) = self.conn.query_first::<mysql_async::Row, _>("SELECT DATABASE()").await
        {
            self.database = text_of(row.as_ref(0));
        }
        Ok(())
    }

    /// Takes in the temporary tables `sql` made or dropped, before a `USE` in it changes the
    /// database the session knows as its current one.
    fn note_temporaries(&mut self, sql: &str, ok: bool) {
        Arc::make_mut(&mut self.temporary).after(sql, self.database.as_deref(), ok);
    }

    async fn forward_warnings(&mut self, out: &mut Tally<'_>) {
        let Ok(rows) = self.conn.query::<mysql_async::Row, _>("SHOW WARNINGS").await else { return };
        for row in rows {
            let [level, code, message] = [0, 1, 2].map(|i| text_of(row.as_ref(i)).unwrap_or_default());
            out.message(warning_message(&level, &code, message));
        }
    }

    /// Runs a query of the driver's own and returns its rows as text.
    async fn query_text(&mut self, sql: &str, params: Vec<Value>) -> Result<Vec<Vec<Option<String>>>, DbError> {
        let r = self.conn.exec::<mysql_async::Row, _, _>(sql, params).await;
        match r {
            Ok(rows) => Ok(rows.iter().map(|row| (0..row.len()).map(|i| text_of(row.as_ref(i))).collect()).collect()),
            Err(e) => Err(self.error(&e, Stage::Schema)),
        }
    }
}

impl Driver for MysqlSession {
    const ENGINE: Engine = Engine::Mysql;

    fn shell(&self) -> &Shell {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        // A `KILL QUERY` meant for the run before must not reach this one.
        let Some(run) = self.runs.begin_run(out).await else { return Ok(()) };
        // What kind of statement it is, read once: whether it changes rows, how it leaves the
        // transaction, whether it switches the database.
        let words = head_words(sql, 3);
        let mut response = self.response(out, &words);
        let result = async {
            let mut result = self.conn.query_iter(sql).await?;
            response.read(&mut result).await
        }
        .await;
        let dropping = response.w.dropping();
        self.note_temporaries(sql, result.is_ok());
        self.finish(result, dropping, &run, &words, out, true).await
    }

    /// One statement of the client's, as a prepared statement (see the module's notes): the
    /// server refuses to prepare more than one. It ends as the user's statements do, except that
    /// its warnings are not asked for: `SHOW WARNINGS` would be a statement of the engine's own on
    /// the client's session that the client did not ask for, and an EXPLAIN's warning is only the
    /// server's rewrite of the query.
    async fn run_mcp(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        let Some(run) = self.runs.begin_run(out).await else { return Ok(()) };
        let stmt = match self.conn.prep(sql).await {
            Ok(s) => s,
            Err(e) => return Err(self.error(&e, Stage::Query).at_prepare()),
        };
        let words = head_words(sql, 3);
        let mut response = self.response(out, &words);
        let result = async {
            let mut result = self.conn.exec_iter(&stmt, ()).await?;
            response.read(&mut result).await
        }
        .await;
        let dropping = response.w.dropping();
        let _ = self.conn.close(stmt).await;
        self.note_temporaries(sql, result.is_ok());
        self.finish(result, dropping, &run, &words, out, false).await
    }

    /// The plan in the first JSON format (the second one writes conditions into its operations),
    /// as a prepared statement. A server that cannot prepare EXPLAIN runs it as text: `stmt` was
    /// proven one statement, so the EXPLAIN of it is one too.
    async fn explain(&mut self, stmt: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        let _ = driver::quiet(self, "SET SESSION explain_json_format_version = 1").await;
        let plan = format!("EXPLAIN FORMAT=JSON {stmt}");
        match self.run_mcp(&plan, out).await {
            Err(e) if e.code == Some(ErrorCode::Number(UNSUPPORTED_PS)) => self.run(&plan, out).await,
            r => r,
        }
    }

    fn read_plan(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
        crate::plan::mysql(rows)
    }

    /// Prepares `sql` (`COM_STMT_PREPARE`) and runs nothing; the server takes exactly one
    /// statement. The result columns, for `check_sql`.
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        let stmt = match self.conn.prep(sql).await {
            Ok(s) => s,
            Err(e) => return Err(self.error(&e, Stage::Query).at_prepare()),
        };
        let columns = stmt.columns().iter().map(|c| column(c, &self.collations, &self.temporary)).collect();
        let _ = self.conn.close(stmt).await;
        Ok(columns)
    }

    /// False once the connection is known to be gone, also when the server closed it while the
    /// session was idle (see [`crate::watch`]).
    fn is_alive(&self) -> bool {
        !self.shell.gone() && !self.conn.is_disconnected() && !self.link.watch.closed()
    }

    fn info(&self) -> SessionInfo {
        SessionInfo { server_version: Some(self.version.clone()), database: self.database.clone(), tls: self.tls, ..SessionInfo::new(Engine::Mysql) }
    }

    fn transaction(&self) -> TxState {
        self.tx
    }

    /// `COM_STMT_PREPARE` takes exactly one statement.
    async fn prove_single(&mut self, sql: &str) -> Result<(), DbError> {
        self.check(sql).await.map(drop)
    }

    fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        Some(("START TRANSACTION READ ONLY", "ROLLBACK"))
    }

    /// Sends the `net_write_timeout` that outlasts a paused result, only when it is another one
    /// than before: a run costs no second round trip. A server that refuses it is not asked
    /// again for the same one; after a cancel or a lost connection the next run asks again.
    async fn set_limits(&mut self, limits: SessionLimits) {
        let wait = write_timeout(limits.paused_timeout);
        if wait == self.write_timeout {
            return;
        }
        let answer = driver::quiet(self, &set_write_timeout(wait)).await;
        // An error with a code is the server's refusal; any other means it may not have answered.
        if answer.is_ok() || answer.is_err_and(|e| e.code.is_some()) {
            self.write_timeout = wait;
        }
    }

    /// MySQL's and MariaDB's names for the statement time differ; each ignores the other's.
    fn wait_limits(&self) -> &'static [&'static str] {
        &["SET SESSION lock_wait_timeout = 3", "SET SESSION max_execution_time = 30000", "SET SESSION max_statement_time = 30"]
    }

    /// What the definition of the table column each result column comes from says
    /// ([`SchemaSource::MysqlColumn`], one query of `information_schema.COLUMNS` for all):
    /// how its text compares, by its own collation, where the result reports the connection's;
    /// and the order of an `ENUM` or `SET`, an enum in the order its values were declared, a set
    /// by its bits, each value matched with text by the column's collation, as MySQL compares
    /// them. A temporary table is not there, and its columns name no source ([`column`]).
    async fn schema_of(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        let places: Vec<Option<Place>> = columns
            .iter()
            .map(|c| match &c.schema_source {
                Some(SchemaSource::MysqlColumn { schema, table, column, .. }) => Some((schema.clone(), table.clone(), column.to_lowercase())),
                _ => None,
            })
            .collect();
        let Some((which, names)) = tables_of(places.iter().flatten()) else { return Ok(vec![FromSchema::default(); columns.len()]) };
        let sql = format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE, COLUMN_TYPE, COLLATION_NAME FROM information_schema.COLUMNS \
             WHERE (COLLATION_NAME IS NOT NULL OR DATA_TYPE IN ('enum', 'set')) AND ({which})"
        );
        let rows = match self.conn.exec::<mysql_async::Row, _, _>(sql, names).await {
            Ok(rows) => rows,
            Err(e) => return Err(self.error(&e, Stage::Query)),
        };
        let mut found: HashMap<Place, FromSchema> = HashMap::new();
        for row in rows {
            let get = |i| text_of(row.as_ref(i)).unwrap_or_default();
            let (data_type, column_type) = (get(3).to_ascii_lowercase(), get(4));
            let collation = text_of(row.as_ref(5)).map(|name| self.collation_names.get(&name.to_ascii_lowercase()).copied().unwrap_or_default());
            let rules = collation.unwrap_or_default();
            let order = match data_type.as_str() {
                "enum" => Some(Order::enumeration(enum_values(&column_type), rules)),
                "set" => Some(Order::set(enum_values(&column_type), rules)),
                _ => None,
            };
            found.insert(place_of(&row), FromSchema { order, text: collation, type_name: None });
        }
        Ok(places.iter().map(|p| p.as_ref().and_then(|p| found.get(p).cloned()).unwrap_or_default()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::values::with_fsp;
    use super::*;
    use kvero_core::driver::ColumnKind;
    use kvero_core::result::ChunkBuilder;
    use mysql_async::consts::ColumnType;

    /// PLAN-CONNECT-SCRIPT section 4: the host a 1130 refusal names, which a script that runs
    /// again for it is told.
    #[test]
    fn the_host_a_refusal_names() {
        assert_eq!(host_not_allowed("Host '203.0.113.7' is not allowed to connect to this MySQL server").as_deref(), Some("203.0.113.7"));
        assert_eq!(host_not_allowed("Host 'gw.example' is not allowed to connect to this MariaDB server").as_deref(), Some("gw.example"));
        assert_eq!(host_not_allowed("Host '' is not allowed"), None);
        assert_eq!(host_not_allowed("Access denied for user 'app'@'203.0.113.7'"), None);
    }

    /// The TLS options of each mode: none for `off`; any certificate for `prefer` and `require`;
    /// for `verify` the roots of [`crate::tls::roots_der`] alone, one DER buffer each (the
    /// built-in ones only where it gives none), and the profile's host as the name. A CA file
    /// that cannot be read is refused as every driver refuses it.
    #[test]
    fn tls_options_follow_the_mode() {
        let mut c = Connection::new(Engine::Mysql);
        c.tls = Some(TlsMode::Off);
        assert!(ssl_opts(&c, "db.example").unwrap().is_none());
        for mode in [TlsMode::Prefer, TlsMode::Require] {
            c.tls = Some(mode);
            let s = ssl_opts(&c, "db.example").unwrap().unwrap();
            assert!(s.accept_invalid_certs() && s.skip_domain_validation(), "{mode:?}");
            assert!(s.root_certs().is_empty() && s.tls_hostname_override().is_none(), "{mode:?}");
        }

        c.tls = Some(TlsMode::Verify);
        let s = ssl_opts(&c, "db.example").unwrap().unwrap();
        assert!(!s.accept_invalid_certs() && !s.skip_domain_validation());
        assert_eq!(s.tls_hostname_override(), Some("db.example"));
        let roots = crate::tls::roots_der(None).unwrap();
        let want = SslOpts::default().with_root_certs(roots.iter().flatten().map(|c| c.to_vec().into()).collect());
        assert_eq!(s.root_certs(), want.root_certs());
        assert_eq!(s.disable_built_in_roots(), roots.is_some());

        let dir = tempfile::tempdir().unwrap();
        c.tls_ca = Some(dir.path().join("missing.pem").display().to_string());
        let e = ssl_opts(&c, "db.example").unwrap_err();
        assert_eq!((e.stage, e.message.clone()), (Stage::Tls, crate::tls::roots_der(c.tls_ca.as_deref()).unwrap_err().message));
        assert!(e.message.starts_with("cannot read the CA file "), "{e:?}");
    }

    /// The first keyword of a statement, upper-cased.
    fn first_word(sql: &str) -> String {
        head_words(sql, 1).pop().unwrap_or_default()
    }

    /// [`tx_after_words`] of the statement `sql`.
    fn tx_after(sql: &str, before: TxState) -> TxState {
        tx_after_words(&head_words(sql, 3), before)
    }

    #[test]
    fn statements_and_errors() {
        assert_eq!(error_line("You have an error in your SQL syntax; ... near 'nope' at line 2"), Some(2));
        assert_eq!(error_line("Unknown column"), None);
        assert_eq!(first_word("  -- c\n/* x */ use app"), "USE");
        assert_eq!(tx_after("start transaction", TxState::Idle), TxState::Open);
        assert_eq!(tx_after("BEGIN", TxState::Idle), TxState::Open);
        assert_eq!(tx_after("rollback to sp1", TxState::Open), TxState::Open);
        assert_eq!(tx_after("rollback", TxState::Open), TxState::Idle);
        assert_eq!(tx_after("create table t (x int)", TxState::Open), TxState::Idle);
        assert_eq!(tx_after("select 1", TxState::Open), TxState::Open);
        assert_eq!(with_fsp("datetime", 3), "datetime(3)");
        assert_eq!(ColumnKind::from_type_name(Engine::Mysql, "timestamp(3)"), ColumnKind::Timestamp);
        assert_eq!(ColumnKind::from_type_name(Engine::Mysql, "int unsigned"), ColumnKind::Integer);
        let mut b = ChunkBuilder::new(3);
        push_value(&mut b, Conv::Bits, Some(&Value::Bytes(vec![0x01, 0x02])));
        push_value(&mut b, Conv::Int, Some(&Value::Bytes(b"18446744073709551615".to_vec())));
        push_value(&mut b, Conv::Text, None);
        b.end_row();
        let c = b.take().unwrap();
        assert_eq!(c.cell(0, 0), kvero_core::value::Cell::Int(258));
        assert_eq!(c.cell(0, 1), kvero_core::value::Cell::Text("18446744073709551615"));
        assert!(c.cell(0, 2).is_null());
    }

    /// Values of the binary protocol come out as the text protocol writes them.
    #[test]
    fn binary_values_read_as_text_would() {
        use ColumnType as T;
        let mut b = ChunkBuilder::new(7);
        push_binary(&mut b, Conv::Int, (T::MYSQL_TYPE_LONGLONG, 0), Some(&Value::Int(-5)), false);
        push_binary(&mut b, Conv::Int, (T::MYSQL_TYPE_LONGLONG, 0), Some(&Value::UInt(u64::MAX)), false);
        push_binary(&mut b, Conv::Text, (T::MYSQL_TYPE_DOUBLE, 31), Some(&Value::Double(0.1)), false);
        push_binary(&mut b, Conv::Text, (T::MYSQL_TYPE_DATE, 0), Some(&Value::Date(2024, 2, 29, 0, 0, 0, 0)), false);
        push_binary(&mut b, Conv::Text, (T::MYSQL_TYPE_DATETIME, 3), Some(&Value::Date(2024, 2, 29, 13, 5, 9, 123_456)), false);
        push_binary(&mut b, Conv::Text, (T::MYSQL_TYPE_TIME, 0), Some(&Value::Time(true, 1, 2, 3, 4, 0)), false);
        push_binary(&mut b, Conv::Text, (T::MYSQL_TYPE_VAR_STRING, 0), None, false);
        b.end_row();
        let c = b.take().unwrap();
        use kvero_core::value::Cell;
        assert_eq!(c.cell(0, 0), Cell::Int(-5));
        assert_eq!(c.cell(0, 1), Cell::Text("18446744073709551615"));
        assert_eq!(c.cell(0, 2), Cell::Text("0.1"));
        assert_eq!(c.cell(0, 3), Cell::Text("2024-02-29"));
        assert_eq!(c.cell(0, 4), Cell::Text("2024-02-29 13:05:09.123"));
        assert_eq!(c.cell(0, 5), Cell::Text("-26:03:04"));
        assert!(c.cell(0, 6).is_null());
        assert_eq!(enum_values("enum('a','it''s','b\\'c')"), ["a", "it's", "b'c"]);
        assert_eq!(enum_values("set('x')"), ["x"]);
        assert!(enum_values("int").is_empty());
    }

    #[test]
    fn transaction_state_from_the_server() {
        let open = StatusFlags::SERVER_STATUS_IN_TRANS | StatusFlags::SERVER_STATUS_AUTOCOMMIT;
        assert_eq!(tx_of(open), TxState::Open);
        // `SET autocommit = 0` alone opens nothing; the next statement does.
        assert_eq!(tx_of(StatusFlags::empty()), TxState::Idle);
        assert_eq!(tx_after_error(LOCK_DEADLOCK, false, TxState::Open), TxState::Idle);
        assert_eq!(tx_after_error(LOCK_WAIT_TIMEOUT, false, TxState::Open), TxState::Open);
        assert_eq!(tx_after_error(LOCK_WAIT_TIMEOUT, true, TxState::Open), TxState::Idle);
        assert_eq!(tx_after_error(1062, true, TxState::Open), TxState::Open);
    }

    /// The names of a result's tables go to the server as parameters, never in the text, whatever
    /// quotes and backslashes they hold; each table is asked for once.
    #[test]
    fn table_names_are_parameters() {
        let place = |schema: &str, table: &str| (schema.to_string(), table.to_string(), "c".to_string());
        let hostile = r"x\' OR 1=1) UNION SELECT 1; DROP TABLE moods; -- ";
        let places = [place("app", "it's"), place("s'\\", hostile), place("app", "it's"), place("app", "")];
        let (which, names) = tables_of(places.iter()).unwrap();
        assert_eq!(which, "(TABLE_SCHEMA = ? AND TABLE_NAME = ?) OR (TABLE_SCHEMA = ? AND TABLE_NAME = ?)");
        assert_eq!(names, ["app", "it's", "s'\\", hostile].map(Value::from));
        assert!(tables_of([place("", "")].iter()).is_none());
    }

    /// Text that is not UTF-8 (a warning after `SET NAMES latin1`) is shown, not a panic.
    #[test]
    fn helper_rows_take_any_bytes() {
        let latin1 = Value::Bytes(b"Daten f\xfcr 't'".to_vec());
        let m = warning_message("Warning", "1366", text_of(Some(&latin1)).unwrap());
        assert_eq!((m.level, m.text.as_str()), (MessageLevel::Warning, "Daten f\u{fffd}r 't' (1366)"));
    }
}
