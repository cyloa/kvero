//! What a server's schema is made of, as the engine loads it a level at a time: the requests for
//! a level and their answers ([`SchemaRequest`], [`SchemaPart`]), and a table's details for
//! `describe`. Beside them, the per-connection cache of what is loaded ([`cache`]), turning a
//! completion context into candidates from it ([`complete`]), and the text written for an
//! object of it: its name from a session ([`sql_name`]) and the query of a table's first rows
//! ([`select_first_rows`]), or in KQL its latest ([`latest_rows`]).
//!
//! The levels are the databases, the schemas, the tables and views of a schema, the columns of
//! a table, and for the sidebar's tree a schema's routines and a table's indexes and triggers.
//! Which of them an engine has is its namespace ([`Engine::has_databases`],
//! [`Engine::has_schemas`], [`Engine::databases_are_schemas`], [`Engine::has_routines`]).
//!
//! A table's details (foreign keys with their targets, indexes, and on request the code around
//! it: defaults, checks, comments, a view's body) are not a level: `describe` (PLAN-MCP section
//! 3) asks the session for them each time, and nothing keeps them.

mod cache;
mod complete;
mod statement;

pub use cache::{Arrival, Lookup, SchemaCache, TemporaryTable};
pub use complete::{Candidate, CandidateKind, Completions, KqlCompletions, KqlErrorHelp, candidates, kql_candidates, kql_error_help};
pub use statement::{latest_rows, select_first_rows, sql_name};

use crate::driver::{ColumnKind, Engine};
use crate::query_store;

/// Where tables live. `None` on a level means the connection's current one (PostgreSQL's single
/// database, MySQL's `USE`d database) or that the engine has no such level (MySQL and SQLite
/// have no schema below the database).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SchemaPath {
    pub database: Option<String>,
    pub schema: Option<String>,
}

impl SchemaPath {
    pub fn new(database: Option<&str>, schema: Option<&str>) -> SchemaPath {
        SchemaPath { database: database.map(str::to_string), schema: schema.map(str::to_string) }
    }

    /// The path of a schema the server listed (a [`SchemaPart::Schemas`] name): in MySQL a
    /// schema is a database.
    pub fn of_schema(engine: Engine, name: &str) -> SchemaPath {
        if engine.databases_are_schemas() { SchemaPath::new(Some(name), None) } else { SchemaPath::new(None, Some(name)) }
    }

    /// The schema the path names, as [`SchemaPath::of_schema`] made it: MySQL's database, else
    /// the schema.
    pub fn schema_name(&self, engine: Engine) -> Option<&str> {
        if engine.databases_are_schemas() { self.database.as_deref().or(self.schema.as_deref()) } else { self.schema.as_deref() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableKind {
    Table,
    View,
    MaterializedView,
    /// A function that returns a table (SQL Server's inline and multi-statement table-valued
    /// functions), which a `FROM` takes like a table.
    Function,
    /// Foreign tables, synonyms and other things a `FROM` accepts.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    pub name: String,
    pub kind: TableKind,
    /// The planner's row count, where the server keeps one for the table without counting.
    pub estimated_rows: Option<u64>,
    /// What the table received lately, where the server says so (a Log Analytics workspace's
    /// `Usage`, PLAN-APPINSIGHTS section 6, "Tables with data"); the tree puts those with data
    /// first.
    pub recent: Recent,
    /// The column that holds each row's time, where the server names one (Azure Monitor Logs'
    /// `timespanColumn`: `TimeGenerated`, or `timestamp` on an App Insights resource): the
    /// tree's "Latest 100 rows" sorts by it.
    pub time_column: Option<String>,
    /// What the table holds, in the server's words, where it says (Azure Monitor Logs'
    /// metadata): the tree shows it on hover.
    pub description: Option<String>,
}

impl TableInfo {
    pub fn new(name: impl Into<String>, kind: TableKind) -> TableInfo {
        TableInfo { name: name.into(), kind, estimated_rows: None, recent: Recent::Unknown, time_column: None, description: None }
    }
}

/// How much data a table received in the last [`Recent::DAYS`] days, as far as the server says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Recent {
    /// The server keeps no such count: every engine but a Log Analytics workspace, and its
    /// saved functions.
    #[default]
    Unknown,
    /// The server keeps one, but it could not be read this time (the `Usage` query failed).
    Unread,
    /// None in that time.
    Nothing,
    /// This many bytes (`Usage` counts megabytes of 10^6 bytes).
    Bytes(u64),
}

impl Recent {
    /// The days the count covers.
    pub const DAYS: u32 = 30;

    /// The volume as the tree shows it: `1.4 MB`, `0.03 MB`, `2.1 GB`; `None` without data.
    pub fn label(self) -> Option<String> {
        let Recent::Bytes(b) = self else { return None };
        let mb = b as f64 / 1e6;
        Some(if mb >= 1000.0 {
            format!("{:.1} GB", mb / 1000.0)
        } else if mb >= 10.0 {
            format!("{mb:.0} MB")
        } else if mb >= 0.995 {
            format!("{mb:.1} MB")
        } else if mb >= 0.01 {
            format!("{mb:.2} MB")
        } else {
            "< 0.01 MB".to_string()
        })
    }
}

/// The part a column plays in its table's keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeyKind {
    #[default]
    None,
    Primary,
    Foreign,
    Unique,
}

impl KeyKind {
    /// The key from the one-letter code the drivers' column queries give it, as PostgreSQL's
    /// `contype` writes it: `p`, `f`, `u`, anything else none.
    pub fn from_code(code: &str) -> KeyKind {
        match code {
            "p" => KeyKind::Primary,
            "f" => KeyKind::Foreign,
            "u" => KeyKind::Unique,
            _ => KeyKind::None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// The type as the server names it, e.g. `varchar(40)`.
    pub type_name: String,
    pub kind: ColumnKind,
    pub nullable: bool,
    pub key: KeyKind,
    /// What the column holds, in the server's words, where it says (Azure Monitor Logs'
    /// metadata): the tree shows it on hover.
    pub description: Option<String>,
}

/// A foreign key: `columns` of the table refer to `target_columns` of the target table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    /// Where the target table lives, filled in as far as the server names it.
    pub target: SchemaPath,
    pub target_table: String,
    pub target_columns: Vec<String>,
}

/// A part of an index key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexPart {
    Column(String),
    /// An expression; its text only when the details were asked for, as it can hold values.
    Expression(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub parts: Vec<IndexPart>,
    pub unique: bool,
    pub primary: bool,
    /// A partial index (`WHERE …`, a filtered index).
    pub partial: bool,
    /// The table's rows are stored in this index's order: SQL Server's clustered index, a
    /// PostgreSQL index the table was last `CLUSTER`ed on.
    pub clustered: bool,
    /// The partial index's condition, only when the details were asked for.
    pub predicate: Option<String>,
}

/// A column's code: what it defaults to, its comment, the values its enum type allows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnExtra {
    pub name: String,
    pub default: Option<String>,
    pub comment: Option<String>,
    pub enum_values: Vec<String>,
}

/// The code around a table, loaded only on request: it is usually rules, but can hold
/// hard-coded customer values (PLAN-MCP section 4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableExtra {
    pub comment: Option<String>,
    /// Only the columns that have something.
    pub columns: Vec<ColumnExtra>,
    /// Check constraints, as the server writes them.
    pub checks: Vec<String>,
    /// A view's body.
    pub definition: Option<String>,
}

/// What `describe` tells about a table besides its columns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableDetails {
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<IndexInfo>,
    /// Set when the request asked for it.
    pub extra: Option<TableExtra>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoutineKind {
    Procedure,
    Function,
}

/// A stored procedure or function of a schema, as the sidebar's tree lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutineInfo {
    pub name: String,
    pub kind: RoutineKind,
    /// The arguments that tell overloads apart (`integer, text`), where the server allows
    /// several routines of one name (PostgreSQL); `None` elsewhere.
    pub arguments: Option<String>,
}

/// A trigger on a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerInfo {
    pub name: String,
    /// When it fires, in lower case as the tree shows it: `before insert`, `after update`,
    /// `instead of delete`; several events are joined with `, `. Empty when the server does not
    /// say.
    pub fires: String,
}

/// What the sidebar's tree shows under a table besides its columns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableObjects {
    pub indexes: Vec<IndexInfo>,
    pub triggers: Vec<TriggerInfo>,
}

/// One level of the schema tree to load. It is also the key its answer is filed under.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SchemaRequest {
    Databases,
    Schemas {
        database: Option<String>,
    },
    Tables {
        path: SchemaPath,
    },
    Columns {
        path: SchemaPath,
        table: String,
    },
    /// The stored procedures and functions of a schema (none in SQLite). SQL Server's
    /// table-valued functions come with the tables, as [`TableKind::Function`].
    Routines {
        path: SchemaPath,
    },
    /// A table's indexes and triggers, for the tree.
    TableObjects {
        path: SchemaPath,
        table: String,
    },
    /// What a SQL Server says of a database's Query Store: whether it records, the server's
    /// version and what the login may read of it.
    QueryStore {
        database: Option<String>,
    },
}

/// A loaded level, the answer to a [`SchemaRequest`], which names where it is: the part holds
/// only what the server listed there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaPart {
    Databases(Vec<String>),
    /// The schemas of a database; in MySQL, which has none below the database, its databases.
    Schemas(Vec<String>),
    Tables(Vec<TableInfo>),
    Columns(Vec<ColumnInfo>),
    Routines(Vec<RoutineInfo>),
    TableObjects(TableObjects),
    QueryStore(Box<query_store::Status>),
}

impl SchemaPart {
    /// Whether this is the level `req` asks for.
    pub fn answers(&self, req: &SchemaRequest) -> bool {
        matches!(
            (req, self),
            (SchemaRequest::Databases, SchemaPart::Databases(_))
                | (SchemaRequest::Schemas { .. }, SchemaPart::Schemas(_))
                | (SchemaRequest::Tables { .. }, SchemaPart::Tables(_))
                | (SchemaRequest::Columns { .. }, SchemaPart::Columns(_))
                | (SchemaRequest::Routines { .. }, SchemaPart::Routines(_))
                | (SchemaRequest::TableObjects { .. }, SchemaPart::TableObjects(_))
                | (SchemaRequest::QueryStore { .. }, SchemaPart::QueryStore(_))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema the server listed has its path where the engine keeps schemas: below the
    /// database, or (MySQL) as the database itself.
    #[test]
    fn schema_paths_per_engine() {
        for e in [Engine::Postgres, Engine::Mssql, Engine::Sqlite] {
            assert_eq!(SchemaPath::of_schema(e, "crm"), SchemaPath::new(None, Some("crm")), "{e:?}");
            assert_eq!(SchemaPath::of_schema(e, "crm").schema_name(e), Some("crm"));
        }
        assert_eq!(SchemaPath::of_schema(Engine::Mysql, "shop"), SchemaPath::new(Some("shop"), None));
        assert_eq!(SchemaPath::of_schema(Engine::Mysql, "shop").schema_name(Engine::Mysql), Some("shop"));
        assert_eq!(KeyKind::from_code("f"), KeyKind::Foreign);
        assert_eq!(KeyKind::from_code(""), KeyKind::None);
    }

    /// A table's recent volume reads in MB with as many digits as tell sizes apart, in GB from
    /// a thousand MB on; without data there is nothing to show.
    #[test]
    fn recent_volumes_read_in_mb() {
        let mb = |m: f64| Recent::Bytes((m * 1e6).round() as u64).label();
        assert_eq!(mb(1.436945).as_deref(), Some("1.4 MB"));
        assert_eq!(mb(0.359679).as_deref(), Some("0.36 MB"));
        assert_eq!(mb(0.033977).as_deref(), Some("0.03 MB"));
        assert_eq!(mb(0.004).as_deref(), Some("< 0.01 MB"));
        assert_eq!(mb(57.4).as_deref(), Some("57 MB"));
        assert_eq!(mb(2140.0).as_deref(), Some("2.1 GB"));
        for r in [Recent::Unknown, Recent::Unread, Recent::Nothing] {
            assert_eq!(r.label(), None);
        }
    }
}
