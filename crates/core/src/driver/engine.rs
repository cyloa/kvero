//! The servers Kvero talks to, which are also the query languages a text is lexed, split and
//! completed as: SQL in four families, and KQL.

use std::borrow::Cow;
use std::fmt;

/// The servers Kvero talks to, and with them the language a text is lexed, split and completed
/// as. Each SQL server reads only its own SQL family, its [`Engine::sql_dialect`]; Azure Monitor
/// Logs reads KQL and has none. The SQL passes take that dialect, not the engine, so a KQL text
/// never reaches the SQL lexer and its passes. Its words in `connections.toml` (`Engine::ALL`,
/// `key` and `parse`) are in the keyword table of [`crate::config`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    Postgres,
    Mssql,
    Mysql,
    Sqlite,
    /// Application Insights and Log Analytics workspaces, through Azure Monitor's query APIs
    /// over HTTPS (PLAN-APPINSIGHTS). Not a database server: no host, port, databases or
    /// login of its own; its tables come in groups, which take the schema level.
    AzureLogs,
}

/// The language a text for an [`Engine`] is written in: which of the two modules,
/// [`crate::sql`] or [`crate::kql`], handles the text. Which SQL is [`Engine::sql_dialect`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Sql,
    Kql,
}

impl Language {
    /// What starts a line comment in every dialect of the language: `--` in SQL (MySQL wants a
    /// blank after it), `//` in KQL. What Kvero writes before a line it comments out, or before
    /// a note it puts over a query.
    pub fn line_comment(self) -> &'static str {
        match self {
            Language::Sql => "--",
            Language::Kql => "//",
        }
    }
}

impl Engine {
    /// The language its texts are written in.
    pub fn language(self) -> Language {
        match self {
            Engine::Postgres | Engine::Mssql | Engine::Mysql | Engine::Sqlite => Language::Sql,
            Engine::AzureLogs => Language::Kql,
        }
    }

    /// The SQL dialect its texts are lexed, cut and judged in; `None` for Azure Monitor Logs,
    /// whose texts are KQL. Whatever hands a text of a connection's to [`crate::sql`] asks this
    /// first, and [`crate::query`] chooses between the two languages by it.
    pub fn sql_dialect(self) -> Option<crate::sql::Dialect> {
        use crate::sql::Dialect;
        match self {
            Engine::Postgres => Some(Dialect::Postgres),
            Engine::Mssql => Some(Dialect::Mssql),
            Engine::Mysql => Some(Dialect::Mysql),
            Engine::Sqlite => Some(Dialect::Sqlite),
            Engine::AzureLogs => None,
        }
    }

    /// The name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
            Engine::Mssql => "SQL Server",
            Engine::Mysql => "MySQL / MariaDB",
            Engine::Sqlite => "SQLite",
            Engine::AzureLogs => "Azure Monitor Logs",
        }
    }

    /// The port the connection form prefills; SQLite has none, and Azure Monitor Logs is
    /// reached by its HTTPS URL, not a host and port.
    pub fn default_port(self) -> Option<u16> {
        match self {
            Engine::Postgres => Some(5432),
            Engine::Mssql => Some(1433),
            Engine::Mysql => Some(3306),
            Engine::Sqlite | Engine::AzureLogs => None,
        }
    }

    /// Whether a session names other databases of its server (SQL Server and MySQL): the tree's
    /// top level, and `database.` in a name. A PostgreSQL database is a connection of its own,
    /// and SQLite's attached files are named as schemas.
    pub fn has_databases(self) -> bool {
        matches!(self, Engine::Mssql | Engine::Mysql)
    }

    /// Whether tables live in schemas inside the database (PostgreSQL, SQL Server). SQLite's
    /// attached files are named like schemas, but the tree has no level for them. Azure
    /// Monitor Logs puts its tables in groups (the metadata's `tableGroups`), which take the
    /// schema level: a group is never part of a table's name in a query.
    pub fn has_schemas(self) -> bool {
        matches!(self, Engine::Postgres | Engine::Mssql | Engine::AzureLogs)
    }

    /// Whether what the server calls a schema is a database (MySQL): its schemas are listed as
    /// its databases, and a path names one as its database.
    pub fn databases_are_schemas(self) -> bool {
        self == Engine::Mysql
    }

    /// The schema unqualified names are looked up in while the session says nothing else, and the
    /// one a driver reads for a path that names none: PostgreSQL's `public`, SQL Server's `dbo`,
    /// SQLite's `main`. None in MySQL, where the current database takes its place, and in Azure
    /// Monitor Logs, whose table names are unique across their groups.
    pub fn default_schema(self) -> Option<&'static str> {
        match self {
            Engine::Postgres => Some("public"),
            Engine::Mssql => Some("dbo"),
            Engine::Sqlite => Some("main"),
            Engine::Mysql | Engine::AzureLogs => None,
        }
    }

    /// Whether the server keeps stored procedures and functions. SQLite has none: the
    /// application registers its own. Azure Monitor Logs has saved functions, but they come
    /// with its metadata as a node of their own (PLAN-APPINSIGHTS section 6), not as routines.
    pub fn has_routines(self) -> bool {
        matches!(self, Engine::Postgres | Engine::Mssql | Engine::Mysql)
    }

    /// Whether a query is sent with a time range besides its text, which the server applies on
    /// top of the query's own filters: Azure Monitor Logs' `timespan` (PLAN-APPINSIGHTS section
    /// 3). The SQL servers have none.
    pub fn has_time_range(self) -> bool {
        self == Engine::AzureLogs
    }

    /// Whether the server plans cheaply enough for the request card to show the plan's estimate
    /// of the client's statements before the user decides on them (PLAN-MCP section 6):
    /// PostgreSQL and MySQL.
    pub fn plans_cheaply(self) -> bool {
        matches!(self, Engine::Postgres | Engine::Mysql)
    }

    /// Whether a connection of this engine runs a script of its own (its `before`) before it
    /// connects: only where a network step of ours follows that the script can open the way
    /// for (PLAN-CONNECT-SCRIPT section 2). A SQLite file is opened on this computer, and Azure
    /// Monitor Logs is reached over HTTPS by its target's ID.
    pub fn runs_scripts_before(self) -> bool {
        matches!(self, Engine::Postgres | Engine::Mssql | Engine::Mysql)
    }

    /// Quotes an identifier for this dialect when it needs it, so generated SQL (a pinned table,
    /// an inserted completion) survives spaces, keywords and mixed case.
    pub fn quote_ident(self, name: &str) -> Cow<'_, str> {
        if self.needs_quoting(name) { Cow::Owned(self.quote(name)) } else { Cow::Borrowed(name) }
    }

    /// An identifier quoted for this dialect whether it needs it or not, for SQL the engine builds
    /// from names it did not check (a catalog query's table, from the server). KQL writes a
    /// name as a string in brackets, `['…']`, with `'`, `\` and line breaks escaped inside
    /// ([`kql_quote`]).
    pub fn quote(self, name: &str) -> String {
        let (open, close) = match self {
            Engine::Mssql => ('[', ']'),
            Engine::Mysql => ('`', '`'),
            Engine::Postgres | Engine::Sqlite => ('"', '"'),
            Engine::AzureLogs => return kql_quote(name),
        };
        let mut s = String::with_capacity(name.len() + 2);
        s.push(open);
        for c in name.chars() {
            s.push(c);
            if c == close {
                s.push(c);
            }
        }
        s.push(close);
        s
    }

    /// Whether `name` must be quoted to be read back as the same identifier. PostgreSQL folds
    /// unquoted names to lower case, so any upper-case letter needs quotes there. KQL keeps case
    /// and quotes its own words.
    fn needs_quoting(self, name: &str) -> bool {
        let mut chars = name.chars();
        let Some(first) = chars.next() else { return true };
        if !(first.is_ascii_alphabetic() || first == '_') {
            return true;
        }
        let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !plain {
            return true;
        }
        if self == Engine::Postgres && name.chars().any(|c| c.is_ascii_uppercase()) {
            return true;
        }
        match self.sql_dialect() {
            Some(dialect) => crate::sql::is_reserved(dialect, name),
            None => crate::kql::is_keyword(name),
        }
    }
}

/// `name` as a KQL bracketed name: `['…']`, with `\` and `'` escaped as in a KQL string, and a
/// line feed or carriage return as `\n` or `\r`, since a KQL string ends at either.
fn kql_quote(name: &str) -> String {
    let mut s = String::with_capacity(name.len() + 4);
    s.push_str("['");
    for c in name.chars() {
        match c {
            '\\' | '\'' => {
                s.push('\\');
                s.push(c);
            }
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            c => s.push(c),
        }
    }
    s.push_str("']");
    s
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_parse_and_default_ports() {
        for e in Engine::ALL {
            assert_eq!(Engine::parse(e.key()), Some(e));
        }
        assert_eq!(Engine::parse("MariaDB"), Some(Engine::Mysql));
        assert_eq!(Engine::parse("oracle"), None);
        assert_eq!(Engine::Mssql.default_port(), Some(1433));
        assert_eq!(Engine::Mysql.default_port(), Some(3306));
        assert_eq!(Engine::Postgres.default_port(), Some(5432));
        assert_eq!(Engine::Sqlite.default_port(), None);
        assert_eq!(Engine::AzureLogs.default_port(), None);
        for word in ["azure-logs", "Azure-Monitor", "app-insights", "log-analytics", "loganalytics"] {
            assert_eq!(Engine::parse(word), Some(Engine::AzureLogs), "{word}");
        }
    }

    /// Every engine has a language, and only Azure Monitor Logs reads KQL.
    #[test]
    fn languages() {
        for e in Engine::ALL {
            let want = if e == Engine::AzureLogs { Language::Kql } else { Language::Sql };
            assert_eq!(e.language(), want, "{e:?}");
        }
    }

    /// What the engine's runtime and its connect ask of an engine.
    #[test]
    fn what_each_engine_has() {
        let having = |has: fn(Engine) -> bool| {
            let mut v: Vec<&str> = Engine::ALL.into_iter().filter(|e| has(*e)).map(Engine::label).collect();
            v.sort_unstable();
            v
        };
        assert_eq!(having(Engine::has_time_range), ["Azure Monitor Logs"]);
        assert_eq!(having(Engine::plans_cheaply), ["MySQL / MariaDB", "PostgreSQL"]);
        assert_eq!(having(Engine::runs_scripts_before), ["MySQL / MariaDB", "PostgreSQL", "SQL Server"]);
    }

    #[test]
    fn identifiers_are_quoted_when_needed() {
        assert_eq!(Engine::Postgres.quote_ident("orders"), "orders");
        assert_eq!(Engine::Postgres.quote_ident("Orders"), "\"Orders\"");
        assert_eq!(Engine::Mssql.quote_ident("Orders"), "Orders");
        assert_eq!(Engine::Mssql.quote_ident("order"), "[order]");
        assert_eq!(Engine::Mssql.quote_ident("a]b"), "[a]]b]");
        assert_eq!(Engine::Mysql.quote_ident("my table"), "`my table`");
        assert_eq!(Engine::Sqlite.quote_ident("select"), "\"select\"");
    }

    /// KQL quotes names as `['…']`, escaping `'`, `\` and line breaks; a plain name stays as it
    /// is.
    #[test]
    fn kql_names_are_bracketed_strings() {
        assert_eq!(Engine::AzureLogs.quote_ident("AppRequests"), "AppRequests");
        assert_eq!(Engine::AzureLogs.quote_ident("my table"), "['my table']");
        assert_eq!(Engine::AzureLogs.quote_ident("it's"), "['it\\'s']");
        assert_eq!(Engine::AzureLogs.quote_ident("a\\b"), "['a\\\\b']");
        assert_eq!(Engine::AzureLogs.quote_ident("Custom-Table_CL"), "['Custom-Table_CL']");
        assert_eq!(Engine::AzureLogs.quote("x"), "['x']");
        assert_eq!(Engine::AzureLogs.quote_ident(""), "['']");
    }

    /// A quoted KQL name is one bracketed name to the KQL lexer, and reads back as the name it
    /// quotes: also one with a line break, at which a KQL string ends, so it goes as an escape
    /// (a name with `\n` in it broke out of its `['…']`).
    #[test]
    fn kql_names_read_back_as_written() {
        for name in ["my table", "it's", "a\\b", "a\nb", "a\rb", "a\r\nb", "\n", "tab\there", "x'\n]\\", "Ünïcode ✓"] {
            let quoted = Engine::AzureLogs.quote(name);
            let toks = crate::kql::tokenize(&quoted);
            assert_eq!(toks.len(), 1, "{name:?} as {quoted:?}: {toks:?}");
            assert_eq!(crate::kql::ident_text(&quoted, &toks[0]), name, "{quoted:?}");
        }
        assert_eq!(Engine::AzureLogs.quote_ident("a\nb"), "['a\\nb']");
        assert_eq!(Engine::AzureLogs.quote_ident("a\rb"), "['a\\rb']");
    }

    /// What Kvero writes before a line it comments out, in each language.
    #[test]
    fn line_comments() {
        assert_eq!(Language::Sql.line_comment(), "--");
        assert_eq!(Language::Kql.line_comment(), "//");
        // Each engine's lexer reads a line that starts with it as one comment.
        for e in Engine::ALL {
            let line = format!("{} note", e.language().line_comment());
            let toks = match e.sql_dialect() {
                Some(d) => crate::sql::tokenize(d, &line),
                None => crate::kql::tokenize(&line),
            };
            assert_eq!(toks.iter().map(|t| t.kind.is_comment()).collect::<Vec<_>>(), [true], "{e:?}");
        }
    }
}
