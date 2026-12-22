//! The MCP integration's protocol (PLAN-MCP section 5): what `kvero mcp` asks the
//! running app over its control socket, and what the app may answer.
//!
//! Anything an answer holds lands in the client's context and leaves the machine, so the answer
//! types are built such that a cell value, a database message or the server's error text has no
//! field to go into. Their strings are of three kinds, each with constructors that say where it
//! comes from:
//!
//! - [`Ident`]: a name read from the server's catalog or result metadata (a table, a column, a
//!   type), a connection's name the user opted in, or a name the server reported that is word
//!   for word in the SQL the client sent ([`Ident::named_in`]).
//! - [`CatalogText`]: code from the catalog (a default, a check, a view's body), sent only when
//!   the profile allows it (`mcp_details`).
//! - [`UserText`]: what the user typed for the client on a request card: a rejection's reason, the
//!   SQL they edited and chose to send back.
//!
//! Everything else is a number, a flag or a `&'static str` the app wrote. Errors cross only as
//! [`SafeError`]: the server's code, the position, a message from the app's own table and at
//! most one [`Ident`]. [`errors`] maps a driver's error to one, per dialect, without a fallback
//! that copies the server's text.
//!
//! [`check`] is the statement check for `run` and `explain` on top of `sql::protect`; [`wire`]
//! puts requests and answers on the socket; [`shape`] builds answers from schema parts, column
//! metadata and plans, applying the profile's limits.

pub mod check;
pub mod errors;
mod kql;
pub mod shape;
pub mod wire;

use std::time::Duration;

use crate::driver::{Column, Engine, RunRange, SqlPosition, TimeRange};
use crate::sql::{TokenKind, ident_text, tokenize};

/// The longest KQL text, in bytes, that the MCP client's check reads: far more than a query is
/// written with, and short enough that every check on it takes milliseconds
/// (`docs/dev/plans/PLAN-APPINSIGHTS.md`, section 9). The gate's own ([`crate::kql::MAX_LEN`]).
pub const MAX_KQL: usize = crate::kql::MAX_LEN;

/// The longest note, in characters, a request may carry: it says what the SQL is for, beside
/// the SQL the user has to read ([`refusal::NOTE_TOO_LONG`]).
pub const NOTE_CHARS: usize = 1000;

/// A name: from the server's catalog or result metadata, a profile's name, or the client's own SQL.
/// The constructors are the paths a name may take; error texts and messages have none.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ident(String);

impl Ident {
    /// A name read from the catalog or metadata, inside this module and its conversions.
    pub(crate) fn from_catalog(name: &str) -> Ident {
        Ident(name.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A result column's name, from the result metadata.
    pub fn column_name(c: &Column) -> Ident {
        Ident::from_catalog(&c.name)
    }

    /// Stands in for a result column's name that is not passed on: the user edited the SQL and
    /// keeps the edit, and a column can be named after an expression's text.
    pub fn withheld() -> Ident {
        Ident("(withheld)".to_string())
    }

    /// A type's name. With the schemas limited to `visible`, a name qualified with a schema that
    /// is not among them (`acme_corp.status` or `"Acme Corp".status`, as PostgreSQL writes a type
    /// outside the search path) goes without the qualifier.
    pub(crate) fn type_name(name: &str, visible: Option<&[String]>) -> Ident {
        if let (Some(list), Some((schema, rest))) = (visible, type_qualifier(name))
            && !list.contains(&schema)
        {
            return Ident::from_catalog(rest);
        }
        Ident::from_catalog(name)
    }

    /// A connection's name, which the user opted in by giving it an MCP level.
    pub fn profile_name(c: &crate::config::Connection) -> Ident {
        Ident::from_catalog(&c.name)
    }
}

/// The names the client's SQL writes as identifiers, read once for every name an answer asks
/// about (each candidate of an error, each result column, each step of a plan).
pub struct ClientNames {
    /// Its words and quoted names, as the server reads them; not its string literals or
    /// comments.
    idents: Vec<String>,
}

impl ClientNames {
    /// The names of `sql`, the text the client sent, read by its language's lexer: in KQL a
    /// bracketed name (`['My Table']`) counts as the name inside.
    pub fn of(engine: Engine, sql: &str) -> ClientNames {
        let names = |t: &crate::sql::Token| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent);
        let idents = match engine.sql_dialect() {
            Some(dialect) => tokenize(dialect, sql).iter().filter(|t| names(t)).map(|t| ident_text(sql, t)).collect(),
            None => crate::kql::written_names(sql).into_iter().filter(|n| n.exact).map(|n| n.text).collect(),
        };
        ClientNames { idents }
    }

    /// `name`, as an error message names it, if the client's SQL writes it word for word as an
    /// identifier: it came from the client, so passing it back tells the client nothing new. A
    /// dotted name needs each of its parts in the text, and the answer is spelled as the SQL
    /// spells it.
    pub fn name(&self, name: &str) -> Option<Ident> {
        let name = name.trim();
        if name.is_empty() || name.len() > 256 {
            return None;
        }
        let find = |part: &str| -> Option<String> {
            self.idents.iter().find(|i| *i == part).or_else(|| self.idents.iter().find(|i| i.eq_ignore_ascii_case(part))).cloned()
        };
        if let Some(whole) = find(name) {
            return Some(Ident(whole));
        }
        let parts: Vec<&str> = name.split('.').collect();
        if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let mut spelled = Vec::with_capacity(parts.len());
        for p in parts {
            spelled.push(find(p)?);
        }
        Some(Ident(spelled.join(".")))
    }
}

/// The schema a type's name starts with and the name after it, if the name is qualified: a
/// quoted name up to its closing quote (`""` is a quote inside it) or a plain word, then a dot.
/// A dot anywhere else (`numeric(10.2)`, `enum('a.b')`, the type `"my.type"`) qualifies nothing.
fn type_qualifier(name: &str) -> Option<(String, &str)> {
    let Some(body) = name.strip_prefix('"') else {
        let (schema, rest) = name.split_once('.')?;
        let plain = !schema.is_empty() && schema.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
        return plain.then(|| (schema.to_string(), rest));
    };
    let mut schema = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        if c != '"' {
            schema.push(c);
            continue;
        }
        match body[i + 1..].chars().next() {
            Some('"') => {
                schema.push('"');
                chars.next();
            }
            Some('.') => return Some((schema, &body[i + 2..])),
            _ => return None,
        }
    }
    None
}

/// Code from the catalog: a column default, a check constraint, a comment, a view's body, an
/// index predicate. Built only from [`crate::schema::TableExtra`] and the index details, which
/// the engine loads only when the profile allows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogText(String);

impl CatalogText {
    pub(crate) fn from_catalog(text: &str) -> CatalogText {
        CatalogText(text.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Text the user typed for the client on a request card: a rejection's reason (the field says it
/// goes to the client as typed), or the edited SQL with "send back" on. Nothing else builds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserText(String);

impl UserText {
    pub fn typed_for_client(text: &str) -> UserText {
        UserText(text.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The server's code for an error, as the drivers read it; the client gets it as it is.
pub use crate::driver::{ErrorCode, SqlState};
pub use kql::KqlNames;

/// Where an error points in the SQL the client sent: 1-based line, and column (in characters) when
/// the server gave an exact position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorPosition {
    pub line: u32,
    pub column: Option<u32>,
}

impl ErrorPosition {
    /// A driver's position in `sql` as a line and column.
    pub fn in_sql(sql: &str, p: SqlPosition) -> ErrorPosition {
        match p {
            SqlPosition::Line(line) => ErrorPosition { line, column: None },
            SqlPosition::Offset(o) => {
                let mut o = o.min(sql.len());
                while !sql.is_char_boundary(o) {
                    o -= 1;
                }
                let before = &sql[..o];
                let line = before.matches('\n').count() as u32 + 1;
                let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1;
                ErrorPosition { line, column: Some(column) }
            }
        }
    }
}

/// An error as the client may see it (PLAN-MCP section 4): never the server's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeError {
    pub code: Option<ErrorCode>,
    /// From the app's table keyed by code; "error" with the code for codes it does not know.
    pub message: &'static str,
    /// Where in the SQL the client sent.
    pub position: Option<ErrorPosition>,
    /// The name a parse or bind error is about, when it is in the client's SQL.
    pub ident: Option<Ident>,
}

impl SafeError {
    /// An error of the app's own (the connection could not be opened, the session was lost),
    /// without a server code.
    pub fn app(message: &'static str) -> SafeError {
        SafeError { code: None, message, position: None, ident: None }
    }
}

/// A statement's run time in the coarse steps of PLAN-MCP section 3, so that a sleep on a
/// guess carries little.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationStep {
    UnderOneSecond,
    OneToTen,
    TenToSixty,
    Longer,
}

impl DurationStep {
    pub fn of(d: Duration) -> DurationStep {
        match d.as_secs() {
            0 => DurationStep::UnderOneSecond,
            1..=9 => DurationStep::OneToTen,
            10..=59 => DurationStep::TenToSixty,
            _ => DurationStep::Longer,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            DurationStep::UnderOneSecond => "under 1 s",
            DurationStep::OneToTen => "1-10 s",
            DurationStep::TenToSixty => "10-60 s",
            DurationStep::Longer => "over 60 s",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Requests

/// What the bridge asks, on behalf of the client. The SQL and notes are the client's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The first message of a bridge: the asking project's working directory, which the app
    /// shows on every card, and the MCP client's name as it gave it in `initialize`
    /// (`clientInfo.name`), if it gave one. Never sent back. Both are the client's word: the app
    /// shows the name only through [`check::display_name`].
    Hello {
        project: String,
        client: Option<String>,
    },
    ListConnections,
    /// Schemas and tables; with a `filter`, the matching tables in full. `page` counts from 0.
    Describe {
        connection: String,
        filter: Option<String>,
        page: u32,
    },
    CheckSql {
        connection: String,
        sql: String,
    },
    /// `timespan`: the time range the client names for an Azure Monitor Logs query; without
    /// one the tab's applies. Other engines have none and ignore it.
    Propose {
        connection: String,
        sql: String,
        note: String,
        timespan: Option<TimeRange>,
    },
    Explain {
        connection: String,
        sql: String,
        note: String,
    },
    /// `timespan` as for [`Request::Propose`].
    Run {
        connection: String,
        sql: String,
        note: String,
        timespan: Option<TimeRange>,
    },
    /// The MCP client gave up on an earlier call (Esc): a pending request leaves the queue, a
    /// running one is cancelled.
    Cancel {
        call: u64,
    },
}

impl Request {
    /// What the request line calls it: the MCP tool's name, or for the bridge's own messages
    /// `hello` and `cancel`.
    pub fn tool(&self) -> &'static str {
        use wire::Tool;
        match self {
            Request::Hello { .. } => "hello",
            Request::ListConnections => Tool::ListConnections.name(),
            Request::Describe { .. } => Tool::Describe.name(),
            Request::CheckSql { .. } => Tool::CheckSql.name(),
            Request::Propose { .. } => Tool::Propose.name(),
            Request::Explain { .. } => Tool::Explain.name(),
            Request::Run { .. } => Tool::Run.name(),
            Request::Cancel { .. } => "cancel",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Answers

/// A connection as `list_connections` shows it: no host, user or port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionEntry {
    pub name: Ident,
    pub engine: &'static str,
    pub env: Option<&'static str>,
    /// `schema` or `run`.
    pub access: &'static str,
}

/// A column of `describe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnDesc {
    pub name: Ident,
    pub type_name: Ident,
    pub nullable: bool,
    /// `primary`, `foreign` or `unique`.
    pub key: Option<&'static str>,
    /// Only with `mcp_details`.
    pub default: Option<CatalogText>,
    pub comment: Option<CatalogText>,
    pub enum_values: Vec<CatalogText>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKeyDesc {
    pub columns: Vec<Ident>,
    pub target_schema: Option<Ident>,
    pub target_table: Ident,
    pub target_columns: Vec<Ident>,
}

/// An index key part: a column, or an expression (its text only with `mcp_details`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexPartDesc {
    Column(Ident),
    Expression(Option<CatalogText>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexDesc {
    pub name: Ident,
    pub parts: Vec<IndexPartDesc>,
    pub unique: bool,
    pub primary: bool,
    pub partial: bool,
    pub predicate: Option<CatalogText>,
}

/// A table of `describe`: in the listing its name, kind and estimate; in full also columns,
/// keys and indexes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDesc {
    pub schema: Option<Ident>,
    pub name: Ident,
    /// `table`, `view`, `materialized view`, `function` (a table-valued one) or `other`.
    pub kind: &'static str,
    pub estimated_rows: Option<u64>,
    /// Set for a table described in full.
    pub columns: Option<Vec<ColumnDesc>>,
    pub foreign_keys: Vec<ForeignKeyDesc>,
    pub indexes: Vec<IndexDesc>,
    /// Only with `mcp_details`.
    pub comment: Option<CatalogText>,
    pub checks: Vec<CatalogText>,
    pub definition: Option<CatalogText>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub tables: Vec<TableDesc>,
    /// Tables matching, over all pages.
    pub total: usize,
    pub page: u32,
    /// The next page's number, if there is more.
    pub next_page: Option<u32>,
    /// The profile limits the schemas the client sees.
    pub schemas_limited: bool,
}

/// A result column of `check_sql` or `run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnShape {
    pub name: Ident,
    pub type_name: Ident,
}

/// A relation a plan node reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanRelation {
    Named {
        schema: Option<Ident>,
        name: Ident,
    },
    /// In a schema the profile hides.
    Hidden,
}

/// A node of an estimated plan, reduced to the allowed fields (PLAN-MCP section 3).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanNode {
    /// How deep in the tree, the root at 0.
    pub depth: u32,
    /// The node's type from the engine's fixed vocabulary, "other" for one the app does not know.
    pub op: &'static str,
    pub relation: Option<PlanRelation>,
    pub index: Option<Ident>,
    pub rows: Option<f64>,
    pub cost: Option<f64>,
}

/// A result set of a statement the client ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetShape {
    pub columns: Vec<ColumnShape>,
    /// Rows fetched; `None` when the profile turns counts off.
    pub rows: Option<u64>,
    /// The result was not read to its end (it paused or was stopped); `None` without counts.
    pub more: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Cancelled,
    Error(SafeError),
}

/// One statement of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementShape {
    pub sets: Vec<SetShape>,
    pub duration: DurationStep,
    pub outcome: Outcome,
    /// Notices, `PRINT` and warnings: only how many (they can print values).
    pub messages: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunShape {
    /// The statements that ran, in order; a failed one is the last.
    pub statements: Vec<StatementShape>,
    /// The SQL that ran, when the user edited it and chose to send it back.
    pub sql_ran: Option<UserText>,
    /// The user edited the SQL (whether or not it is sent back).
    pub edited: bool,
    /// The time range an Azure Monitor Logs query ran with: the fixed range it was sent with,
    /// or none for "set in query". `None` on the engines without time ranges.
    pub range: Option<RunRange>,
}

/// The app's answer to one request.
#[derive(Clone, Debug, PartialEq)]
pub enum Response {
    /// The answer to [`Request::Hello`].
    Welcome,
    Connections(Vec<ConnectionEntry>),
    Description(Description),
    /// `check_sql`: the statement prepared; its result columns (none for a statement without).
    Checked(Vec<ColumnShape>),
    /// `propose`: the tab is open in the app.
    Proposed,
    Plan(Vec<PlanNode>),
    Ran(RunShape),
    /// The user rejected the request, with the reason they typed for the client.
    Rejected {
        reason: Option<UserText>,
    },
    /// Cancelled in the app, or because the MCP client cancelled the call.
    Cancelled,
    /// The server refused the statement (`check_sql`, `explain`) or the connection failed.
    Error(SafeError),
    /// The app refused the request before anything reached a server.
    Refused(&'static str),
}

/// Why the app refuses a request: its own words, sent as they are.
pub mod refusal {
    pub const NOT_OPEN_TO_MCP: &str = "no connection of that name is open over MCP; list_connections shows the ones that are";
    pub const NEEDS_RUN: &str = "this connection allows the schema tools only; explain and run need mcp = \"run\" in its profile";
    pub const NOT_A_READ: &str = "only plain reads run over MCP: SELECT, WITH, DESCRIBE (MySQL) or EXPLAIN without \
        writes, locks, side-effect functions or dynamic SQL";
    pub const ANALYZE: &str = "ANALYZE runs the statement; explain and run never execute it that way";
    pub const ONE_STATEMENT: &str = "give exactly one statement";
    pub const EMPTY: &str = "there is no SQL to run";
    pub const EXPLAIN_TAKES_THE_STATEMENT: &str = "explain takes the statement itself, without EXPLAIN";
    pub const GO_COUNT: &str = "GO with a count repeats the batch; it is not run over MCP";
    /// The login of a SQL Server connection holds a right that changes something.
    pub const RIGHTS: &str = "the login of this SQL Server connection can write (it has a permission beyond reading, in a database \
        it can open or on the server), so run and explain are refused for it; a login that can only read is needed";
    /// Nothing says that such a login can write, and nothing that it cannot: as long as it stays
    /// as it is, no check of it will tell.
    pub const RIGHTS_UNKNOWN: &str = "it cannot be established that the login of this SQL Server connection only reads (it does not \
        see all of its own rights, or may have some through a Windows or Microsoft Entra group), so run and explain are refused for \
        it; a SQL login that can only read, and may see its rights, is needed";
    /// The profile alone tells that the check of the login's rights cannot pass
    /// ([`Connection::mcp_level`](crate::config::Connection::mcp_level)): refused before the user
    /// is asked, and nothing connects.
    pub const RIGHTS_ENTRA: &str = "this SQL Server connection signs in with Microsoft Entra ID, and what such a login may do \
        through its groups cannot be established, so run and explain are refused for it; describe, check_sql and propose work, \
        and run needs a SQL login that can only read";
    /// The server did not tell this time, which says nothing of the login.
    pub const RIGHTS_UNANSWERED: &str = "what the login of this SQL Server connection can do could not be established this time (the \
        server did not answer the check in full, or a database is changing its state); nothing ran, and the request can be sent \
        again; the user sees the reason in the app";
    pub const RIGHTS_LATE: &str = "the check of what the login of this SQL Server connection can do took too long and was stopped; \
        nothing ran, and the request can be sent again";
    pub const BAD_ARGUMENTS: &str = "the arguments of the call are not what the tool takes";
    pub const UNKNOWN_CALL: &str = "the app does not know this request";
    pub const QUEUE_FULL: &str = "too many requests are waiting for the user; wait for the earlier ones";
    pub const NOT_RUNNABLE: &str = "this connection cannot run MCP requests (Local is the app's own scratch database)";
    pub const NO_HELLO: &str = "the bridge did not introduce itself";
    pub const NOTE_TOO_LONG: &str = "the note is longer than 1000 characters: say shortly what the SQL is for";
    pub const CONTROL_CHARACTERS: &str = "the SQL or its note holds control or invisible characters (a carriage return without a \
        line feed, bidi overrides, zero-width characters, or others) that a server, the app and the user could read \
        differently; send it as plain text with plain line breaks";
    pub const SHOW: &str = "SHOW does not run over MCP: describe has the schema, and SHOW's own column names carry \
        the session's database and login";
    pub const ASSIGNMENT: &str = "user variables are not set over MCP (:=): they would outlast the rollback";
    pub const INTO: &str = "INTO does not run over MCP: it stores what it reads";
    pub const PRAGMA: &str = "PRAGMA is not checked over MCP: SQLite carries some out while preparing them";
    pub const CLIENT_COMMAND: &str = "the SQL holds a mysql client command (\\u, \\W, status, source, …), which the \
        mysql client runs itself and no server takes; send SQL only (USE db; for \\u db)";
    /// KQL (Azure Monitor Logs, PLAN-APPINSIGHTS section 9). A text of several blocks: the
    /// editor runs each on its own, and the server would read them as one.
    pub const KQL_BLOCKS: &str = "give one query: blank lines separate queries in KQL, and only one is checked or run per call";
    pub const KQL_EMPTY: &str = "there is no query to run, only let or set statements and comments";
    pub const KQL_BATCH: &str = "give one query: a block with several queries separated by ; runs each of them, which the \
        check cannot look at one by one";
    pub const KQL_FORK: &str = "fork and facet do not run over MCP: their branches cannot be checked without running them";
    pub const KQL_MANAGEMENT: &str = "management commands (a statement that starts with .) do not run over MCP; the query API \
        refuses them too";
    pub const KQL_EXTERNAL_DATA: &str = "externaldata does not run over MCP: it reads the URLs the query names";
    pub const KQL_OTHER_RESOURCES: &str = "workspace(), app(), resource(), adx(), arg(), cluster() and database(), also by \
        a bracketed name, do not run over MCP: a client reads the connection the user opened to it, nothing else";
    /// `evaluate` with a plugin not on [`crate::kql::SAFE_PLUGINS`] (PLAN-APPINSIGHTS section 9).
    pub const KQL_PLUGIN: &str = "evaluate runs over MCP only with a plugin whose columns come from the query and the schema \
        and that calls nothing outside: narrow, dcount_intersect, rows_near, schema_merge, autocluster, basket, diffpatterns, \
        diffpatterns_text, ipv4_lookup, ipv6_lookup, geo_line_lookup, geo_polygon_lookup and the user analytics plugins \
        (active_users_count, activity_counts_metrics, activity_engagement, activity_metrics, new_activity_metrics, \
        funnel_sequence_completion, sequence_detect, session_count, sliding_window_counts). pivot and bag_unpack name \
        columns after values of the data, and the request, ai_, python and r plugins call out";
    /// A call of anything but KQL's own functions and the query's `let` functions
    /// ([`crate::kql::Refusal::Function`], the second review of 2026-12-03).
    pub const KQL_FUNCTION: &str = "a call of a saved function or view does not run over MCP, nor table(), \
        materialized_view(), external_table() or graph(): what they read and the columns they name are not in the query, \
        so the check cannot see them; call KQL's own functions and those the query defines with let";
    /// A wildcard over tables, or `search` and `find` over all of them ([`crate::kql::Refusal::Wildcard`]).
    pub const KQL_WILDCARD: &str = "union, search and find run over MCP only on the tables they name: a wildcard (union *, \
        find in (App*)), and search or find without in (…), read views as well, whose code the check cannot see";
    /// A name the query reads a table by that the target's metadata does not list as a table:
    /// a saved function or view called by its bare name (`PivotF | count`).
    pub const KQL_NOT_A_TABLE: &str = "the query reads something by a name that is not a table of the target (a saved \
        function or view, or a name the workspace does not have): over MCP a query reads the target's tables, as \
        describe lists them, and what it defines with let";
    /// A name of one of the target's saved functions or views, written anywhere in the query
    /// ([`crate::assist::check::kql_tables`]).
    pub const KQL_FUNCTION_NAME: &str = "the query writes the name of a saved function or view of the target: the \
        server calls one by its bare name where a table or a value goes (where Name == MyFunction), and its code is not \
        in the query, so the check cannot see what it reads; name only the target's tables and their columns, and \
        what the query defines with let under other names";
    /// A table's columns could not be read, so the check cannot tell it from a saved function.
    pub const KQL_TABLES_UNREAD: &str = "the target's tables could not be read, so the check cannot tell a table from a \
        saved function; try again once describe answers";
    /// The target's list of saved functions could not be read, which every KQL check waits for
    /// ([`crate::assist::check::kql_tables`]).
    pub const KQL_FUNCTIONS_UNREAD: &str = "the target's saved functions could not be read from its metadata, so the \
        check cannot tell a column from a saved function called by its name; try again later, or ask the user to check \
        that the sign-in may read the workspace's metadata";
    /// A query longer than [`crate::assist::MAX_KQL`].
    pub const KQL_TOO_LONG: &str = "the query is longer than 64 KiB, more than the check reads; give a shorter one";
    /// A string without its closing quote or fence ([`crate::kql::Refusal::OpenString`]).
    pub const KQL_OPEN_STRING: &str = "a string is not closed on its line (or a ``` or ~~~ string not closed at all): \
        close each string, and write a line break inside one as \\n";
    /// Unpaired or too deeply nested brackets ([`crate::kql::Refusal::Brackets`]).
    pub const KQL_BRACKETS: &str = "the parentheses, brackets or braces are not in pairs, or nest deeper than 64: \
        close each where it opened";
    /// A typed literal the server could read to another end than the check
    /// ([`crate::kql::Refusal::Literal`]).
    pub const KQL_LITERAL: &str = "a typed literal (datetime(…), long(…), bool(…) and the like) holds a string, a \
        comment, a bracketed name or no closing ) on its line: the server reads it raw up to the first ) after it, \
        wherever that is; write its value plainly (datetime(2026-12-01), long(-1)), or call the function on a value \
        in a variable";
    /// A name the server reads otherwise than the check ([`crate::kql::Refusal::Name`]).
    pub const KQL_NAME: &str = "a number runs into a name or another number with nothing between (1.5x, 1.5.5), or a \
        character beyond ASCII stands outside strings, comments and ['…'] (in a name, or as a space): put a plain space \
        between them, and write a name with other characters as ['…']";
    /// A place the walk cannot read for certain ([`crate::kql::Refusal::Unclear`]).
    pub const KQL_UNCLEAR: &str = "the check cannot read part of this query for certain: an operator's option has a \
        value that is no name, number, string or literal (kind=dynamic([1])), or a place where only a table goes (the \
        query's start, a union operand, join's right side) holds more than a name, a call or a (query); write it more \
        plainly";
    /// A query in the parentheses of a word that is no operator known here ([`crate::kql::Refusal::Operator`]).
    pub const KQL_OPERATOR: &str = "a query in parentheses follows an operator the check does not know, so what it \
        reads cannot be checked: look for a typo in the operator's name, or use one the check reads (join, lookup, \
        union)";
    pub const NO_PLANS: &str = "the engine has no plans: Azure Monitor Logs has no plan API; check_sql gives the columns of a query";
    pub const BAD_TIMESPAN: &str = "timespan takes an ISO 8601 duration (P1D, PT30M), two times start/end in UTC \
        (2026-12-01T00:00:00Z/2026-12-02T00:00:00Z), or query for the range the query sets itself";
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name passes only when the client's SQL has it as an identifier, spelled as the SQL spells
    /// it; names in strings or comments, and words never written, do not.
    #[test]
    fn names_pass_only_when_mcp_wrote_them() {
        let sql = "SELECT cust_name, \"Total\" FROM crm.Orders o -- secret_col\nWHERE note = 'acme_corp'";
        let names = ClientNames::of(Engine::Postgres, sql);
        assert_eq!(names.name("cust_name").unwrap().as_str(), "cust_name");
        assert_eq!(names.name("CUST_NAME").unwrap().as_str(), "cust_name");
        assert_eq!(names.name("Total").unwrap().as_str(), "Total");
        assert_eq!(names.name("crm.orders").unwrap().as_str(), "crm.Orders");
        assert_eq!(names.name("secret_col"), None, "a comment");
        assert_eq!(names.name("acme_corp"), None, "a string literal");
        assert_eq!(names.name("Müller"), None);
        assert_eq!(names.name(""), None);
        assert_eq!(names.name("crm."), None);
        assert_eq!(ClientNames::of(Engine::Mssql, "SELECT [Order Id] FROM t").name("Order Id").unwrap().as_str(), "Order Id");
    }

    #[test]
    fn positions_are_lines_and_columns() {
        let sql = "SELECT a,\n  ä, nope FROM t";
        assert_eq!(ErrorPosition::in_sql(sql, SqlPosition::Offset(16)), ErrorPosition { line: 2, column: Some(6) });
        assert_eq!(ErrorPosition::in_sql(sql, SqlPosition::Offset(999)).line, 2);
        assert_eq!(ErrorPosition::in_sql(sql, SqlPosition::Line(3)), ErrorPosition { line: 3, column: None });
    }

    #[test]
    fn sqlstates_and_durations() {
        assert_eq!(SqlState::parse("42P01").unwrap().class(), "42");
        assert_eq!(SqlState::parse("42p01"), None);
        assert_eq!(SqlState::parse("Key (email)=(x)"), None);
        assert_eq!(SqlState::parse("4200"), None);
        assert_eq!(DurationStep::of(Duration::from_millis(999)), DurationStep::UnderOneSecond);
        assert_eq!(DurationStep::of(Duration::from_millis(1000)), DurationStep::OneToTen);
        assert_eq!(DurationStep::of(Duration::from_secs(10)), DurationStep::TenToSixty);
        assert_eq!(DurationStep::of(Duration::from_secs(61)), DurationStep::Longer);
    }
}
