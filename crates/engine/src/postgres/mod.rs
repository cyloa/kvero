//! The PostgreSQL driver: `tokio-postgres` over the tunnel stream (`connect_raw`) or a plain TCP
//! connection, TLS through `rustls`.
//!
//! Values come through the simple-query protocol, so the server renders every type as text,
//! extension types included, exactly as `psql` would show them. Integers, booleans and `bytea`
//! are stored as numbers, booleans and bytes, and `money`, which the server writes for its
//! `lc_monetary` (`-$1,234.50`), as plain numeric text (`-1234.50`), so that it sorts and exports
//! as a number; everything else stays the server's text.
//!
//! Column types: the simple-query API of `tokio-postgres` keeps only column names, but the
//! server's RowDescription message carries each column's type id, which the stream watcher reads
//! as the bytes go by (`sniff.rs`), so no second round trip (`prepare`) is needed. It keeps them,
//! the command tags and the notices only while a run is under way, so the driver's own requests
//! need not clear up after themselves. Type ids of extension types, enums and domains are named
//! from one `pg_type` query at connect.
//!
//! Paging: a sink that answers [`Flow::Pause`](kvero_core::driver::Flow::Pause) makes the run
//! stop polling the result stream. `tokio-postgres` hands rows over through a channel of one
//! message, so its connection task stops reading the socket, and the server blocks once the
//! network buffers are full (see [`crate::delivery`]); through SSH that holds up only this
//! session's channel.
//!
//! The parts: `sniff.rs` watches the protocol, `money.rs` reads `money`, `cancel.rs` sends the
//! cancel request, `schema.rs` answers the schema tree.

mod cancel;
mod catalog;
mod money;
mod schema;
mod sniff;

use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{SinkExt, StreamExt};
use kvero_core::assist::shape::PlanStep;
use kvero_core::collate::{Order, map_array_elements};
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{Blocked, Column, ColumnKind, DbError, Engine, Forms, FromSchema, Message, MessageLevel, SchemaSource, SqlPosition, Stage, TextRules};
use kvero_core::result::ChunkBuilder;
use kvero_core::secrets::Secret;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::sync::mpsc;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::{ErrorPosition, Severity, SqlState};
use tokio_postgres::types::{Kind, Type};
use tokio_postgres::{AsyncMessage, Client, SimpleQueryMessage};

use self::cancel::Canceller;
use self::catalog::{orders_of, read_types, type_source, types_sql};
use self::money::{MoneyFormat, money_number};
use self::sniff::{Mode, PgTls, Recording, Shared, Sniff, lock};
use crate::cancel::Runs;
use crate::delivery::ResultWriter;
use crate::driver::{CopyData, CopyIn, Driver, Shell, Tally};
use crate::login::{self, Login, Refusal};
use crate::session::{ConnectCtx, Route, SessionInfo, Transport, TxState, open_transport, route};
use crate::tls;

// ---------------------------------------------------------------------------------------------
// Errors

/// The error with its causes, as `tokio-postgres` shows only the outermost one.
fn full_text(e: &tokio_postgres::Error) -> String {
    let mut s = e.to_string();
    let mut cur = std::error::Error::source(e);
    while let Some(c) = cur {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        cur = c.source();
    }
    s
}

fn is_io(e: &tokio_postgres::Error) -> bool {
    std::error::Error::source(e).is_some_and(|s| s.downcast_ref::<io::Error>().is_some())
}

/// A driver error from a `tokio-postgres` one. Server errors keep their SQLSTATE, detail, hint
/// and position (mapped into `sql`); a lost connection is [`Stage::Disconnected`].
fn map_error(e: &tokio_postgres::Error, sql: Option<&str>, stage: Stage) -> DbError {
    if let Some(db) = e.as_db_error() {
        let mut msg = db.message().to_string();
        if let Some(d) = db.detail() {
            msg.push_str("\nDetail: ");
            msg.push_str(d);
        }
        if let Some(h) = db.hint() {
            msg.push_str("\nHint: ");
            msg.push_str(h);
        }
        let code = db.code().code();
        let stage = if code.starts_with("57P") && code != "57P03" { Stage::Disconnected } else { stage };
        let mut err = DbError::new(stage, msg).with_sqlstate(code);
        if let (Some(sql), Some(ErrorPosition::Original(p))) = (sql, db.position()) {
            err = err.with_position(SqlPosition::from_char_position(sql, *p as usize));
        }
        return err;
    }
    if e.is_closed() || is_io(e) {
        return DbError::new(Stage::Disconnected, full_text(e));
    }
    DbError::new(Stage::Driver, full_text(e))
}

/// The error of a login attempt that failed: at TLS where the handshake failed, else as any other
/// error, which the login then puts at its own stage ([`login::at_login`]). A refusal of this
/// machine's address by `pg_hba.conf` runs the scripts before connecting again.
fn connect_error(e: &tokio_postgres::Error) -> DbError {
    let text = full_text(e);
    if text.starts_with("error performing TLS handshake") {
        return DbError::new(Stage::Tls, text).with_obstacle(tls::certificate_problem(e));
    }
    let err = map_error(e, None, Stage::Login);
    match e.as_db_error() {
        Some(db)
            if db.code().code() == "28000"
                && let Some(seen) = pg_hba_refused(db.message()) =>
        {
            err.with_blocked(Blocked::Login { seen })
        }
        _ => err,
    }
}

/// Whether `message` (of a SQLSTATE 28000, which other refusals share) is the one for an
/// address `pg_hba.conf` has no entry for, `no pg_hba.conf entry for host "203.0.113.7", user
/// "app", database "erp", no encryption`; and if so, the address it names. The server sends it
/// before any database setting applies, so in English whatever `lc_messages` says.
fn pg_hba_refused(message: &str) -> Option<Option<String>> {
    let rest = message.strip_prefix("no pg_hba.conf entry for host ")?;
    let seen = rest.strip_prefix('"').and_then(|r| r.split_once('"')).map(|(a, _)| a.to_string()).filter(|a| !a.is_empty());
    Some(seen)
}

// ---------------------------------------------------------------------------------------------
// Types

/// How a column's text is stored in a chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conv {
    Int,
    Bool,
    Bytea,
    /// `money`: plain numeric text, see [`money_number`].
    Money,
    /// `money[]`: its elements as plain numeric text, as `money`'s.
    MoneyArray,
    Text,
}

fn conv_for(oid: u32) -> Conv {
    match oid {
        20 | 21 | 23 | 26 => Conv::Int,
        16 => Conv::Bool,
        17 => Conv::Bytea,
        790 => Conv::Money,
        791 => Conv::MoneyArray,
        _ => Conv::Text,
    }
}

/// The type's name with its modifier, as `format_type` would add it for the common cases.
fn with_typmod(oid: u32, base: &str, typmod: i32) -> String {
    match oid {
        1043 | 1042 if typmod >= 4 => format!("{base}({})", typmod - 4),
        1700 if typmod >= 4 => {
            // The scale is the low 11 bits, signed since PostgreSQL 15 (`numeric(5,-1)` rounds
            // to tens), and 0 to 1000 before.
            let t = typmod - 4;
            format!("{base}({},{})", (t >> 16) & 0xffff, ((t & 0x7ff) ^ 0x400) - 0x400)
        }
        1083 | 1114 | 1184 | 1266 | 1560 | 1562 if typmod >= 0 => format!("{base}({typmod})"),
        _ => base.to_string(),
    }
}

/// How PostgreSQL compares a text type: `citext` without case (by `lower`, so `ß` stays `ß`),
/// `char(n)` without its padding; everything else exactly, as its collations are deterministic
/// unless made otherwise.
fn text_rules_of(type_name: &str) -> TextRules {
    match type_name.split('(').next().unwrap_or("").trim() {
        "citext" => TextRules { case: true, forms: Forms::Lower, ..TextRules::EXACT },
        "bpchar" | "character" | "char" => TextRules { trailing_spaces: true, ..TextRules::EXACT },
        _ => TextRules::EXACT,
    }
}

/// How PostgreSQL orders the values of type `t`, one tokio-postgres knows by its id, where
/// their text does not tell it ([`Order`]): `inet` and `cidr` by what they hold, `box` by its
/// area, `jsonb` as `jsonb` orders, an array element by element, a range and a multirange by
/// their bounds, each element as its type orders. None for every other type. The types of the
/// database's own (an enum, a composite type, a range, a domain or an array over one) are read
/// from the catalog ([`catalog::orders_of`]).
fn order_of(t: &Type) -> Option<Order> {
    match t.kind() {
        Kind::Array(element) => Some(Order::array(element_order(element))),
        Kind::Range(element) => Some(Order::range(element_order(element))),
        Kind::Multirange(element) => Some(Order::multirange(element_order(element))),
        Kind::Domain(base) => order_of(base),
        _ if *t == Type::INET || *t == Type::CIDR => Some(Order::Network),
        _ if *t == Type::BOX => Some(Order::Box),
        _ if *t == Type::JSONB => Some(Order::Jsonb),
        _ => None,
    }
}

/// How the elements of an array of `t` compare: as [`order_of`] has it, else by their kind
/// ([`Order::element`]: numbers as numbers, dates and times as what they mean, `citext` without
/// case, `char(n)` without its padding, other text byte-wise, as `COLLATE "C"`).
fn element_order(t: &Type) -> Order {
    match t.kind() {
        Kind::Domain(base) => element_order(base),
        Kind::Array(_) => Order::Bytes,
        _ => order_of(t).unwrap_or_else(|| Order::element(ColumnKind::from_type_name(Engine::Postgres, t.name()), text_rules_of(t.name()))),
    }
}

/// Decodes `bytea` hex output (`\x0102…`).
fn decode_bytea(s: &str) -> Option<Vec<u8>> {
    let hex = s.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let val = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    hex.as_bytes().chunks(2).map(|p| Some(val(p[0])? << 4 | val(p[1])?)).collect()
}

// ---------------------------------------------------------------------------------------------
// The session

/// An open PostgreSQL session.
pub struct PgSession {
    client: Client,
    shared: Shared,
    notices: mpsc::UnboundedReceiver<tokio_postgres::error::DbError>,
    /// Set by the connection task when the connection ended.
    closed: Arc<AtomicBool>,
    shell: Shell,
    runs: Arc<Runs>,
    /// Names of the types `tokio-postgres` does not know: extensions, enums, domains.
    types: HashMap<u32, (String, ColumnKind)>,
    /// Of those, the ones whose values have no order of a type's own here (base types, ranges):
    /// their columns need not ask the schema for one ([`Column::schema_source`]).
    unordered: HashSet<u32>,
    database: String,
    /// How `money` is written in the session's `lc_monetary`, for the values whose text alone
    /// does not tell their decimals (see [`money_number`]); None while not known, and such values
    /// then stay the server's text. Read for each row, as a statement of the run may change it.
    money_format: Option<MoneyFormat>,
    /// The schema unqualified names are looked up in, as the session's `search_path` makes it
    /// (`current_schema()`); None while not known, or where the path names no schema there is.
    schema: Option<String>,
    /// `lc_monetary` or `search_path` may have changed (a SET, the end of a transaction that ran
    /// one, or a value not written as `money_format` writes it): both are asked again after the
    /// run, once no transaction is open.
    settings_stale: bool,
    /// A SET, RESET or DISCARD ran since the session was last outside a transaction: the end of
    /// the transaction may undo it.
    set_in_transaction: bool,
}

fn default_user() -> String {
    kvero_platform::process::user_name().unwrap_or_else(|| "postgres".to_string())
}

/// One login attempt: TLS as the profile says, the stream watched from its first byte.
struct PgLogin<'a> {
    conn: &'a Connection,
    route: &'a Route,
    host: &'a str,
    port: u16,
    user: &'a str,
    database: &'a str,
    config: Option<Arc<ClientConfig>>,
    name: Option<ServerName<'static>>,
}

/// The stream under a logged-in session: watched, and with TLS watched one layer up.
type PgConnection = tokio_postgres::Connection<Sniff<Transport>, Sniff<tokio_rustls::client::TlsStream<Sniff<Transport>>>>;

/// A login that worked: the client and its connection, what the watcher sees of them, and the
/// TLS settings the cancel requests use too.
struct LoggedIn {
    client: Client,
    connection: PgConnection,
    shared: Shared,
    tls: PgTls,
}

impl Login for PgLogin<'_> {
    type Way = Transport;
    type Client = LoggedIn;

    async fn open(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Transport, DbError> {
        open_transport(self.route, self.host, self.port, progress).await
    }

    async fn attempt(&mut self, transport: Transport, password: Option<&Secret>) -> Result<LoggedIn, Refusal> {
        let shared = Shared::default();
        let mode = if self.config.is_some() { Mode::SslReply } else { Mode::Framing };
        let raw = Sniff::new(transport, shared.clone(), mode);
        let tls = PgTls { config: self.config.clone(), name: self.name.clone(), shared: shared.clone() };
        let mut cfg = tokio_postgres::Config::new();
        cfg.user(self.user).dbname(self.database).application_name("Kvero").ssl_mode(match self.conn.tls() {
            TlsMode::Off => SslMode::Disable,
            TlsMode::Prefer => SslMode::Prefer,
            TlsMode::Require | TlsMode::Verify => SslMode::Require,
        });
        if self.conn.read_only {
            cfg.options("-c default_transaction_read_only=on");
        }
        if let Some(p) = password {
            cfg.password(p.expose());
        }
        match cfg.connect_raw(raw, tls.clone()).await {
            Ok((client, connection)) => Ok(LoggedIn { client, connection, shared, tls }),
            Err(e) => {
                // The server wants a password and none was given, or refused the one given.
                let missing = full_text(&e).contains("password missing");
                let rejected = e.code() == Some(&SqlState::INVALID_PASSWORD);
                let err = connect_error(&e);
                Err(if missing || rejected { Refusal::Password(err) } else { Refusal::Failed(err) })
            }
        }
    }

    fn tls(&self, client: &LoggedIn) -> bool {
        lock(&client.shared).tls
    }
}

/// Connects and logs in (see [`crate::login`]): a password the keyring does not have is asked
/// through the prompt bridge when the server wants one; a rejected stored password is asked
/// again.
pub(crate) async fn connect(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<PgSession, DbError> {
    let host = login::host(conn)?;
    let port = login::port(conn)?;
    let user = conn.user.clone().unwrap_or_else(default_user);
    let database = conn.database.clone().unwrap_or_else(|| user.clone());
    let config = tls::for_mode(conn.tls(), conn.tls_ca.as_deref())?;
    let name = if config.is_some() { Some(tls::server_name(&host)?) } else { None };
    let route = route(ctx, conn).await?;
    let mut login = PgLogin { conn, route: &route, host: &host, port, user: &user, database: &database, config, name };
    let (c, _) = login::log_in(ctx, conn, &user, &mut login, &mut *progress).await?;
    let mut s = PgSession::start(c, route, host, port, database);
    s.load_types().await;
    s.load_settings().await;
    // The login's notices have been passed on by now: the connection task hands them over
    // before anything it reads after the login, so before the answer to the types.
    lock(&s.shared).handed_over();
    progress(Stage::Login);
    Ok(s)
}

impl PgSession {
    /// The session of a login that worked, with its connection task and its cancel requests,
    /// which go along `route` to `host:port`.
    fn start(logged_in: LoggedIn, route: Route, host: String, port: u16, database: String) -> PgSession {
        let LoggedIn { client, mut connection, shared, tls } = logged_in;
        let (tx, notices) = mpsc::unbounded_channel();
        let closed = Arc::new(AtomicBool::new(false));
        let done = closed.clone();
        let watched = shared.clone();
        // The connection task: moves bytes, and passes on the notices of a run and of the login
        // ([`sniff::Observed::keeps_notices`]). It hands a notice over as it reads it, before
        // anything that follows it, so the run it came in is still under way. It ends when the
        // client is dropped or the connection fails; dropping the connection then makes the
        // client closed.
        tokio::spawn(async move {
            loop {
                match poll_fn(|cx| connection.poll_message(cx)).await {
                    Some(Ok(AsyncMessage::Notice(n))) => {
                        if lock(&watched).keeps_notices() {
                            let _ = tx.send(n);
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
            done.store(true, Ordering::SeqCst);
        });
        let runs = Arc::new(Runs::default());
        let canceller = Arc::new(Canceller { token: client.cancel_token(), route, host, port, tls, runs: runs.clone() });
        PgSession {
            client,
            shared,
            notices,
            closed,
            shell: Shell::network(runs.start_with(canceller)),
            runs,
            types: HashMap::new(),
            unordered: HashSet::new(),
            database,
            money_format: None,
            schema: None,
            settings_stale: true,
            set_in_transaction: false,
        }
    }

    /// Asks the server what two of the session's settings make of what the engine reads: the
    /// schema unqualified names are looked up in (`current_schema()`, after `search_path`), and
    /// how `lc_monetary` writes `money`, from a known amount and its negative, checked that
    /// [`MoneyFormat::write`] writes them the same. The same statements change both, so one
    /// question asks for both. A server that cannot answer (one without `money`) leaves them
    /// unknown.
    ///
    /// It asks only between transactions, where an error cannot abort one of the user's. In a
    /// transaction the format known before it is used until a SET makes it unknown (see
    /// [`PgSession::watch_settings`]), and the schema known before it until it ends.
    async fn load_settings(&mut self) {
        const SQL: &str = "SELECT pg_catalog.current_schema()::pg_catalog.text, \
            1234567::pg_catalog.numeric::pg_catalog.money::pg_catalog.text, \
            (-1234567)::pg_catalog.numeric::pg_catalog.money::pg_catalog.text";
        if !self.settings_stale || self.transaction() != TxState::Idle {
            return;
        }
        let msgs = self.client.simple_query(SQL).await;
        // A late cancel of the run before may have hit the question: it is asked again.
        if msgs.as_ref().is_err_and(|e| e.code() == Some(&SqlState::QUERY_CANCELED)) {
            return;
        }
        self.settings_stale = false;
        self.money_format = None;
        self.schema = None;
        let Ok(msgs) = msgs else { return };
        let Some(row) = msgs.iter().find_map(|m| match m {
            SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        }) else {
            return;
        };
        self.schema = row.get(0).map(str::to_string);
        let (Some(positive), Some(negative)) = (row.get(1), row.get(2)) else { return };
        self.money_format = MoneyFormat::learn(positive, negative);
    }

    /// Notes a command tag that may change `lc_monetary` or `search_path`: a SET, RESET or
    /// DISCARD, or, after one, the end of a transaction or a rollback to a savepoint, which can
    /// undo it. Both are asked again after the run. The money format is unknown at once, so in
    /// the rows that follow, in this run and in the rest of a transaction, money whose text alone
    /// does not tell its decimals stays the server's text: read with the old decimals, a value
    /// written for other ones can come out as a wrong number (`1234` for `1.234`).
    fn watch_settings(&mut self, tag: &str) {
        match tag.split(' ').next().unwrap_or("") {
            "SET" | "RESET" | "DISCARD" => {
                self.settings_stale = true;
                self.money_format = None;
                self.set_in_transaction = true;
            }
            "COMMIT" | "ROLLBACK" | "PREPARE" if self.set_in_transaction => {
                self.settings_stale = true;
                self.money_format = None;
            }
            _ => {}
        }
    }

    /// Names the type ids of extension types, enums, domains and ranges, which `tokio-postgres`
    /// does not know. A server that cannot answer just leaves them unnamed.
    async fn load_types(&mut self) {
        const SQL: &str = "SELECT t.oid, format_type(t.oid, NULL), t.typtype, \
            coalesce(format_type(nullif(t.typbasetype, 0), NULL), '') \
            FROM pg_catalog.pg_type t WHERE t.oid >= 16384 AND t.typrelid = 0 AND t.typelem = 0 \
            AND t.typtype IN ('b', 'd', 'e', 'r', 'm') LIMIT 20000";
        let Ok(msgs) = self.client.simple_query(SQL).await else { return };
        for m in msgs {
            if let SimpleQueryMessage::Row(r) = m {
                let get = |i| r.try_get(i).ok().flatten().unwrap_or("");
                let Ok(oid) = get(0).parse::<u32>() else { continue };
                let name = get(1).to_string();
                // A range's and a multirange's order is its element type's, which the schema
                // session reads.
                if !matches!(get(2), "d" | "e" | "r" | "m") {
                    self.unordered.insert(oid);
                }
                let kind = match get(2) {
                    "e" => ColumnKind::Text,
                    "d" => ColumnKind::from_type_name(Engine::Postgres, get(3)),
                    _ => ColumnKind::from_type_name(Engine::Postgres, &name),
                };
                self.types.insert(oid, (name, kind));
            }
        }
    }

    /// A result column of type `oid` with modifier `typmod`, and how its values are stored.
    fn column(&self, name: &str, oid: u32, typmod: i32) -> (Column, Conv) {
        let (type_name, kind) = self.type_of(oid, typmod);
        let text = text_rules_of(&type_name);
        // The types tokio-postgres knows by their id: addresses and arrays of built-in types. An
        // enum's values the run does not have, nor what a domain or an array over a type of the
        // database's is: the schema session reads them by the type's id ([`Driver::schema_of`]).
        let built_in = Type::from_oid(oid);
        let order = built_in.as_ref().and_then(order_of);
        let source = (built_in.is_none() && oid != 0 && !self.unordered.contains(&oid)).then_some(SchemaSource::PostgresType(oid));
        let column = Column::new(name, type_name, kind).with_text(text).with_order(order).with_schema_source(source);
        (column, conv_for(oid))
    }

    fn type_of(&self, oid: u32, typmod: i32) -> (String, ColumnKind) {
        if let Some(t) = Type::from_oid(oid) {
            return (with_typmod(oid, t.name(), typmod), ColumnKind::from_type_name(Engine::Postgres, t.name()));
        }
        if let Some(t) = self.types.get(&oid) {
            return t.clone();
        }
        (if oid == 0 { String::new() } else { format!("oid {oid}") }, ColumnKind::Other)
    }

    fn forward_notices(&mut self, out: &mut Tally<'_>) {
        while let Ok(n) = self.notices.try_recv() {
            out.message(notice_message(&n));
        }
    }

    fn error(&mut self, e: &tokio_postgres::Error, sql: Option<&str>, stage: Stage) -> DbError {
        self.shell.error(map_error(e, sql, stage))
    }

    /// One value of a column whose values `conv` stores, as the server wrote it, into `b`.
    fn push_cell(&mut self, b: &mut ChunkBuilder, conv: Conv, text: Option<&str>) {
        let Some(s) = text else { return b.push_null() };
        match conv {
            Conv::Int => match s.parse::<i64>() {
                Ok(v) => b.push_i64(v),
                Err(_) => b.push_text(s),
            },
            Conv::Bool => match s {
                "t" => b.push_bool(true),
                "f" => b.push_bool(false),
                _ => b.push_text(s),
            },
            Conv::Bytea => match decode_bytea(s) {
                Some(v) => b.push_bytes(&v),
                None => b.push_text(s),
            },
            Conv::Money => {
                // A value the known format did not write shows that a statement changed
                // `lc_monetary`: it is asked again.
                if self.money_format.as_ref().is_some_and(|f| !f.wrote(s)) {
                    self.settings_stale = true;
                }
                match money_number(s, self.money_format.as_ref()) {
                    Some(v) => b.push_text(&v),
                    None => b.push_text(s),
                }
            }
            Conv::MoneyArray => {
                let known = self.money_format.as_ref();
                let mut stale = false;
                let plain = map_array_elements(s, |e| {
                    stale |= known.is_some_and(|f| !f.wrote(e));
                    money_number(e, known)
                });
                if stale {
                    self.settings_stale = true;
                }
                b.push_text(plain.as_deref().unwrap_or(s));
            }
            Conv::Text => b.push_text(s),
        }
    }

    async fn run_inner(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        // A cancel request meant for the run before must not reach this one.
        let Some(run) = self.runs.begin_run(out).await else { return Ok(()) };
        let _recording = Recording::start(&self.shared);
        // The login's notices, if this is the session's first run.
        self.forward_notices(out);
        let stream = match self.client.simple_query_raw(sql).await {
            Ok(s) => s,
            Err(e) => return Err(self.error(&e, Some(sql), Stage::Query)),
        };
        let mut stream = std::pin::pin!(stream);
        // A result the sink stops cancels the query, and the rows that still come are read and
        // dropped until the server ends it. The cancel request goes out from its own task over a
        // second connection, so this loop keeps the stream moving while that connects.
        let mut w = ResultWriter::new(out, self.shell.cancel());
        let mut convs: Vec<Conv> = Vec::new();
        let mut had_rows = false;
        loop {
            // Notices as they come, also while a statement sends nothing else (a long `DO`).
            let item = tokio::select! {
                biased;
                Some(n) = self.notices.recv() => {
                    w.message(notice_message(&n));
                    continue;
                }
                item = stream.next() => item,
            };
            self.forward_notices(w.out());
            match item {
                None => break,
                Some(Err(e)) => {
                    let cancelled = e.code() == Some(&SqlState::QUERY_CANCELED);
                    if cancelled && (w.dropping() || run.cancelled()) {
                        // The rows read since the last chunk go with the cancelled result.
                        w.drop_rest();
                        // The stream ends with ReadyForQuery after the error; read it.
                        read_to_end(stream.as_mut()).await;
                        break;
                    }
                    // The run fails once its answer is read, so nothing of it comes during the
                    // next run ([`Recording`]). After an error of the server's that is only the
                    // ReadyForQuery; after a message `tokio-postgres` does not take (the copy a
                    // `COPY … TO STDOUT` sends) it is all the rest of that.
                    let error = self.error(&e, Some(sql), Stage::Query);
                    read_to_end(stream.as_mut()).await;
                    self.forward_notices(w.out());
                    return Err(error);
                }
                Some(Ok(SimpleQueryMessage::RowDescription(cols))) => {
                    let fields = lock(&self.shared).descriptions.pop_front().unwrap_or_default();
                    let (columns, column_convs): (Vec<Column>, Vec<Conv>) = cols
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let (oid, typmod) = fields.get(i).copied().unwrap_or((0, -1));
                            self.column(c.name(), oid, typmod)
                        })
                        .unzip();
                    convs = column_convs;
                    had_rows = true;
                    w.start_set(&columns);
                }
                Some(Ok(SimpleQueryMessage::Row(row))) => {
                    let Some(b) = w.row() else { continue };
                    for (i, conv) in convs.iter().enumerate() {
                        self.push_cell(b, *conv, row.try_get(i).ok().flatten());
                    }
                    w.end_row().await;
                }
                Some(Ok(SimpleQueryMessage::CommandComplete(n))) => {
                    w.end_set().await;
                    let tag = lock(&self.shared).tags.pop_front().unwrap_or_default();
                    self.watch_settings(&tag);
                    if let Some(m) = tag_message(&tag, n, had_rows) {
                        w.message(m);
                    }
                    had_rows = false;
                }
                Some(Ok(_)) => {}
            }
        }
        Ok(())
    }

    /// [`Driver::copy_in`], but for passing its notices on.
    async fn copy_inner(&mut self, sql: &str, copy: &mut CopyIn<'_>, out: &mut Tally<'_>) -> Result<(), DbError> {
        let Some(run) = self.runs.begin_run(out).await else { return Ok(()) };
        let _recording = Recording::start(&self.shared);
        let r = self.client.copy_in::<str, bytes::Bytes>(sql).await;
        let mut sink = Box::pin(r.map_err(|e| self.error(&e, Some(sql), Stage::Query))?);
        let ended = loop {
            match copy.data.recv().await {
                Some(CopyData::Rows(rows)) => {
                    out.heard();
                    if let Err(e) = sink.send(bytes::Bytes::from(rows)).await {
                        break Err(e);
                    }
                }
                Some(CopyData::End) => break sink.as_mut().finish().await.map(Some),
                None => break Ok(None),
            }
        };
        match ended {
            Ok(Some(n)) => {
                out.message(Message::rows_affected(n));
                Ok(())
            }
            // The rows stopped coming: dropping the sink aborts the copy (`CopyFail`).
            Ok(None) => {
                drop(sink);
                out.cancelled();
                Ok(())
            }
            Err(e) if e.code() == Some(&SqlState::QUERY_CANCELED) && run.cancelled() => {
                out.cancelled();
                Ok(())
            }
            Err(e) => {
                copy.refused_at = e.as_db_error().and_then(|d| d.where_()).and_then(copy_refused_at);
                // A position would point into the `COPY`, not at anything the user wrote.
                let mut err = self.error(&e, None, Stage::Query);
                err.position = None;
                Err(err)
            }
        }
    }
}

/// The line and column a `COPY` error's context names: `COPY fixes, line 3, column price: "x"`,
/// or `COPY fixes, line 3: "…"` for a whole line. The words are in the server's language
/// (`Zeile` in German), so they are skipped rather than read: after the table, a word and the
/// line number, then maybe a word and the column's name up to the `: ` that starts the value.
fn copy_refused_at(context: &str) -> Option<(u64, Option<String>)> {
    let first = context.lines().find(|l| l.starts_with("COPY "))?;
    let (_, rest) = first.split_once(", ")?;
    let rest = rest.trim_start();
    let (_, rest) = rest.split_once(' ')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let line = digits.parse().ok()?;
    let column = rest[digits.len()..].strip_prefix(", ").and_then(|r| {
        let (_, named) = r.split_once(' ')?;
        let name = named.split_once(": ").map_or(named, |(n, _)| n);
        (!name.is_empty()).then(|| name.to_string())
    });
    Some((line, column))
}

/// A notice or warning of the server as a message.
fn notice_message(n: &tokio_postgres::error::DbError) -> Message {
    let mut text = n.message().to_string();
    if let Some(d) = n.detail() {
        text.push_str("\nDetail: ");
        text.push_str(d);
    }
    Message { level: notice_level(n.parsed_severity(), n.severity()), text, rows_affected: None }
}

/// The level of a notice. The severity as the server names it is in the server's language
/// (`WARNUNG`); the one it sends besides, from 9.6 on, is not.
fn notice_level(parsed: Option<Severity>, localized: &str) -> MessageLevel {
    match parsed {
        Some(Severity::Warning) => MessageLevel::Warning,
        Some(_) => MessageLevel::Info,
        None if localized == "WARNING" => MessageLevel::Warning,
        None => MessageLevel::Info,
    }
}

/// The message for a command tag: "n rows affected" for data changes, the tag itself for other
/// commands (`CREATE TABLE`, `BEGIN`), nothing for queries and empty statements.
/// Reads the rest of a simple query's answer, up to the ReadyForQuery that ends it, whatever it
/// holds. A connection that is gone ends it too: every read is then the same error.
async fn read_to_end<S: futures_util::Stream<Item = Result<SimpleQueryMessage, tokio_postgres::Error>>>(mut stream: std::pin::Pin<&mut S>) {
    while let Some(item) = stream.next().await {
        if item.is_err_and(|e| e.is_closed()) {
            break;
        }
    }
}

fn tag_message(tag: &str, n: u64, had_rows: bool) -> Option<Message> {
    let word = tag.split(' ').next().unwrap_or("");
    match word {
        "" => None,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "COPY" => Some(Message::rows_affected(n)),
        // `SELECT … INTO` and `CREATE TABLE … AS` report `SELECT n` without returning rows.
        "SELECT" if !had_rows => Some(Message::rows_affected(n)),
        "SELECT" | "FETCH" | "SHOW" => None,
        _ => Some(Message::info(tag)),
    }
}

impl Driver for PgSession {
    const ENGINE: Engine = Engine::Postgres;

    fn shell(&self) -> &Shell {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        let r = self.run_inner(sql, out).await;
        self.forward_notices(out);
        r
    }

    /// False also once the connection task saw the connection end.
    fn is_alive(&self) -> bool {
        !self.shell.gone() && !self.client.is_closed() && !self.closed.load(Ordering::SeqCst)
    }

    fn info(&self) -> SessionInfo {
        let o = lock(&self.shared);
        SessionInfo {
            server_version: o.params.get("server_version").cloned(),
            database: Some(self.database.clone()),
            schema: self.schema.clone(),
            tls: o.tls,
            ..SessionInfo::new(Engine::Postgres)
        }
    }

    fn transaction(&self) -> TxState {
        match lock(&self.shared).status {
            b'T' => TxState::Open,
            b'E' => TxState::Failed,
            _ => TxState::Idle,
        }
    }

    /// Prepares `sql` with the extended protocol (Parse and Describe) and runs nothing: Parse
    /// takes exactly one statement and does not plan, so it reads no rows. The result columns,
    /// for `check_sql`.
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        let stmt = self.client.prepare(sql).await.map_err(|e| self.error(&e, Some(sql), Stage::Query).at_prepare())?;
        Ok(stmt.columns().iter().map(|c| self.column(c.name(), c.type_().oid(), -1).0).collect())
    }

    /// Parse takes exactly one statement.
    async fn prove_single(&mut self, sql: &str) -> Result<(), DbError> {
        self.check(sql).await.map(drop)
    }

    /// The plan as JSON; VERBOSE names the schema of each relation.
    async fn explain(&mut self, stmt: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.run(&format!("EXPLAIN (FORMAT JSON, VERBOSE) {stmt}"), out).await
    }

    fn read_plan(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
        crate::plan::postgres(rows)
    }

    fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        Some(("BEGIN READ ONLY", "ROLLBACK"))
    }

    fn wait_limits(&self) -> &'static [&'static str] {
        &["SET lock_timeout = '3s'", "SET statement_timeout = '30s'"]
    }

    /// Reads the types of the columns' [`SchemaSource::PostgresType`]s from the catalog by
    /// their ids, with the types they are over (an array's element, a domain's base, a range's
    /// or multirange's element, a composite type's fields) and an enum's values by
    /// `enumsortorder`. No statement of the user's is prepared, so nothing
    /// depends on `search_path`, and the catalog is read anew each time, as `ALTER TYPE … ADD
    /// VALUE` changes an enum.
    async fn schema_of(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        let oids: Vec<u32> = columns.iter().filter_map(type_source).collect();
        if oids.is_empty() {
            return Ok(vec![FromSchema::default(); columns.len()]);
        }
        let msgs = self.client.simple_query(&types_sql(&oids)).await.map_err(|e| self.error(&e, None, Stage::Query))?;
        Ok(orders_of(columns, &read_types(&msgs)))
    }

    /// The orders of the types the session's own transaction made, which no other session
    /// sees ([`PgSession::orders_in_transaction`]).
    async fn schema_in_transaction(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        self.orders_in_transaction(columns).await
    }

    /// The rows of an upload (PLAN-UPLOAD section 3): `COPY` takes them as a stream, without a
    /// statement's size limits, and the server checks each value as it reads it. A value it
    /// refuses ends the copy, and nothing of it is kept; the line and column it names come back
    /// in `copy` ([`copy_refused_at`]). A channel that closes before [`CopyData::End`] aborts it.
    /// The notices the copy raised (a trigger's) go with its output, as a run's do.
    async fn copy_in(&mut self, sql: &str, copy: &mut CopyIn<'_>, out: &mut Tally<'_>) -> Result<(), DbError> {
        let r = self.copy_inner(sql, copy, out).await;
        self.forward_notices(out);
        r
    }

    /// Once no transaction is open any more, one that ran a SET has ended (also the implicit one
    /// of a batch that failed after its SET) and may have undone it; `money` and the schema are
    /// then asked again.
    async fn after_run(&mut self) {
        if self.transaction() == TxState::Idle {
            if self.set_in_transaction {
                self.settings_stale = true;
            }
            self.set_in_transaction = false;
        }
        self.load_settings().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PLAN-CONNECT-SCRIPT section 4: `pg_hba.conf`'s refusal of an address, as PostgreSQL 12 and
    /// 16 word it, with the address it names; other refusals of SQLSTATE 28000 are not it.
    #[test]
    fn a_pg_hba_refusal_and_its_address() {
        let v16 = "no pg_hba.conf entry for host \"203.0.113.7\", user \"app\", database \"erp\", no encryption";
        let v12 = "no pg_hba.conf entry for host \"2001:db8::7\", user \"app\", database \"erp\", SSL off";
        assert_eq!(pg_hba_refused(v16), Some(Some("203.0.113.7".into())));
        assert_eq!(pg_hba_refused(v12), Some(Some("2001:db8::7".into())));
        assert_eq!(pg_hba_refused("no pg_hba.conf entry for host [local]"), Some(None));
        assert_eq!(pg_hba_refused("role \"app\" is not permitted to log in"), None);
    }

    #[test]
    fn a_copy_errors_line_and_column() {
        assert_eq!(copy_refused_at("COPY fixes, line 3, column price: \"abc\""), Some((3, Some("price".into()))));
        assert_eq!(copy_refused_at("COPY fixes, Zeile 12, Spalte new_price: »x«"), Some((12, Some("new_price".into()))));
        assert_eq!(copy_refused_at("COPY fixes, line 7: \"1\t2\t3\""), Some((7, None)));
        assert_eq!(copy_refused_at("COPY fixes, line 7"), Some((7, None)));
        assert_eq!(copy_refused_at("SQL function \"f\""), None);
    }

    #[test]
    fn type_names_and_values() {
        assert_eq!(with_typmod(1043, "varchar", 24), "varchar(20)");
        assert_eq!(with_typmod(1700, "numeric", (10 << 16 | 2) + 4), "numeric(10,2)");
        assert_eq!(with_typmod(1700, "numeric", -1), "numeric");
        assert_eq!(with_typmod(1184, "timestamptz", 3), "timestamptz(3)");
        assert_eq!(decode_bytea("\\x00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(decode_bytea("\\x0"), None);
        assert_eq!(decode_bytea("abc"), None);
        assert_eq!(tag_message("INSERT 0 3", 3, false).unwrap().rows_affected, Some(3));
        assert_eq!(tag_message("CREATE TABLE", 0, false).unwrap().text, "CREATE TABLE");
        assert!(tag_message("SELECT 5", 5, true).is_none());
        assert_eq!(tag_message("SELECT 5", 5, false).unwrap().rows_affected, Some(5));
    }

    /// B52: the scale of a numeric's typmod is signed from PostgreSQL 15 on.
    #[test]
    fn numeric_scale_may_be_negative() {
        let typmod = |p: i32, s: i32| ((p << 16) | (s & 0x7ff)) + 4;
        assert_eq!(with_typmod(1700, "numeric", typmod(5, -1)), "numeric(5,-1)");
        assert_eq!(with_typmod(1700, "numeric", typmod(3, 5)), "numeric(3,5)");
        assert_eq!(with_typmod(1700, "numeric", typmod(1000, -1000)), "numeric(1000,-1000)");
        assert_eq!(with_typmod(1700, "numeric", typmod(1000, 1000)), "numeric(1000,1000)");
    }

    #[test]
    fn notice_levels_do_not_depend_on_the_server_language() {
        assert_eq!(notice_level(Some(Severity::Warning), "WARNUNG"), MessageLevel::Warning);
        assert_eq!(notice_level(Some(Severity::Notice), "HINWEIS"), MessageLevel::Info);
        assert_eq!(notice_level(None, "WARNING"), MessageLevel::Warning);
        assert_eq!(notice_level(None, "NOTICE"), MessageLevel::Info);
    }
}
