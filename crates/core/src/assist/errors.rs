//! Driver errors as the client may see them (PLAN-MCP section 4). A server's error text can hold
//! the data a statement touched (`Key (email)=(jane@acme.com) already exists`, `Conversion
//! failed when converting the varchar value 'Müller' to int`), so none of it is passed on: the
//! answer has the server's code, the position, a message from the tables below keyed by code,
//! and for errors of parsing and binding raised while the statement was prepared (before any row
//! was read) the name the server complains about, when that name is word for word an identifier
//! of the SQL the client sent. Unknown codes read "error" next to the
//! code. There is no fallback that copies the server's text.
//!
//! The message is read only to find that name among its quoted parts, and for SQLite, whose
//! codes are coarse, to pick one of the fixed messages. What comes out of it is either a fixed
//! string or a name [`ClientNames::name`] accepted.

use super::{ClientNames, ErrorCode, ErrorPosition, Ident, SafeError, SqlState};
use crate::driver::{DbError, Engine, KqlCode, Obstacle, Stage};

/// The error for the client of a statement in `sql` (the text the client sent, which the error's
/// position points into).
pub fn safe_error(engine: Engine, e: &DbError, sql: &str) -> SafeError {
    let position = e.position.map(|p| ErrorPosition::in_sql(sql, p));
    let code = code(engine, e);
    // Azure SQL's two usual first refusals say more than "the database login" does.
    if let (Engine::Mssql, Some(ErrorCode::Number(n @ (40613 | 40615)))) = (engine, code)
        && let Some(k) = known(MSSQL, n)
    {
        return SafeError { code, message: k.1, position: None, ident: None };
    }
    if e.obstacle == Some(Obstacle::GivenElsewhere) {
        let message = "the connection failed: the user has not let its login go to this server yet; they have to open the connection in Kvero";
        return SafeError { code, message, position: None, ident: None };
    }
    if let Some(m) = stage_message(e.stage) {
        return SafeError { code, message: m, position: None, ident: None };
    }
    let message = match (engine, code) {
        (Engine::Postgres, Some(ErrorCode::SqlState(s))) => postgres_message(s),
        (Engine::Mysql, Some(ErrorCode::Number(n))) => known(MYSQL, n).map_or_else(|| sqlstate_class(e), |k| k.1),
        (Engine::Mysql, Some(ErrorCode::SqlState(s))) => class_message(s.class()),
        (Engine::Mssql, Some(ErrorCode::Number(n))) => known(MSSQL, n).map_or("error", |k| k.1),
        (Engine::Sqlite, _) => sqlite_message(e),
        (Engine::AzureLogs, Some(ErrorCode::Kql(k))) => kql_message(k),
        (_, None) => "the statement failed; the server gave no code",
        _ => "error",
    };
    // Only for an error of preparing: one raised while running can name what a row held
    // (`SELECT name::regclass …` fails with `relation "<the name>" does not exist`), and passing
    // that on when the client's SQL happens to hold the word would test guesses against the data.
    let ident = match engine {
        _ if !e.at_prepare || !names_a_name(engine, e, code) => None,
        Engine::AzureLogs => kql_name_in(&e.message, sql),
        _ => name_in(engine, &e.message, sql),
    };
    SafeError { code, message, position, ident }
}

/// A fixed message for a failure outside the statement: the way to the server, the login.
fn stage_message(stage: Stage) -> Option<&'static str> {
    Some(match stage {
        // Its output and why it failed stay in the app: they can hold a token or an address.
        Stage::Script => {
            "the connection failed: the script that runs before connecting failed or is not allowed yet; the user has to open the connection in Kvero"
        }
        Stage::Token => "the connection failed: no Entra ID sign-in token could be got; the user has to open the connection in Kvero and look at its login",
        Stage::Dns => "the connection failed: the host name could not be resolved",
        Stage::SshTcp => "the connection failed: the SSH host could not be reached",
        Stage::HostKey => "the connection failed: the SSH host key is unknown or has changed; the user has to look at it",
        Stage::SshAuth => "the connection failed: SSH authentication",
        Stage::Channel => "the connection failed: the SSH host could not reach the database",
        Stage::Tcp => "the connection failed: the database server could not be reached",
        Stage::File => "the database file could not be opened",
        Stage::Tls => "the connection failed: TLS",
        Stage::Login => "the connection failed: the database login",
        Stage::Disconnected => "the connection to the database was lost",
        Stage::Driver => "the app could not carry the request out",
        Stage::Query | Stage::Schema => return None,
    })
}

/// The server's code as the client gets it: as the driver read it, and for MySQL the SQLSTATE
/// where the server sent no number.
fn code(engine: Engine, e: &DbError) -> Option<ErrorCode> {
    match (engine, e.code) {
        (Engine::Mysql, None) => e.state.map(ErrorCode::SqlState),
        (_, code) => code,
    }
}

/// The entry of error number `n` in `t` ([`MYSQL`], [`MSSQL`]).
fn known(t: &'static [(i64, &'static str, bool)], n: i64) -> Option<&'static (i64, &'static str, bool)> {
    t.iter().find(|(c, _, _)| *c == n)
}

fn sqlstate_class(e: &DbError) -> &'static str {
    e.sqlstate().map_or("error", |s| class_message(s.class()))
}

/// SQLSTATE classes, shared by PostgreSQL and MySQL.
fn class_message(class: &str) -> &'static str {
    match class {
        "0A" => "feature not supported",
        "08" => "connection exception",
        "21" => "cardinality violation",
        "22" => "data exception: a value did not fit the operation or type",
        "23" => "integrity constraint violation",
        "25" => "invalid transaction state",
        "28" => "invalid authorization",
        "2B" | "2D" | "3B" => "invalid transaction state",
        "38" | "39" => "error in a function or procedure",
        "3D" => "invalid database name",
        "3F" => "invalid schema name",
        "40" => "the transaction was rolled back (serialization failure or deadlock)",
        "42" => "syntax error or access rule violation",
        "44" => "WITH CHECK OPTION violation",
        "53" => "insufficient resources on the server",
        "54" => "program limit exceeded",
        "55" => "object not in the required state",
        "57" => "operator intervention (cancelled, or the server is shutting down)",
        "58" => "system error on the server",
        "72" => "snapshot too old",
        "F0" => "configuration file error",
        "HV" => "foreign data wrapper error",
        "P0" => "an error raised in a procedural function",
        "XX" => "internal error of the server",
        "HY" => "error",
        _ => "error",
    }
}

fn postgres_message(s: SqlState) -> &'static str {
    const PG: &[(&str, &str)] = &[
        ("42601", "syntax error"),
        ("42703", "column does not exist"),
        ("42P01", "relation does not exist"),
        ("42883", "function or operator does not exist, or not for these argument types"),
        ("42804", "data type mismatch"),
        ("42803", "a column must appear in GROUP BY or be used in an aggregate"),
        ("42702", "column reference is ambiguous"),
        ("42725", "function reference is ambiguous"),
        ("42P02", "parameter does not exist"),
        ("42P18", "the data type of a parameter or expression cannot be determined"),
        ("42846", "cannot cast between these types"),
        ("42501", "permission denied"),
        ("42P10", "invalid column reference (ORDER BY, DISTINCT ON, ON CONFLICT)"),
        ("42P09", "table name or alias is ambiguous"),
        ("42712", "table name or alias used twice"),
        ("42701", "column named twice"),
        ("42P07", "relation already exists"),
        ("42710", "object already exists"),
        ("42809", "wrong kind of object for this statement"),
        ("42P20", "window function used wrongly"),
        ("42P19", "invalid recursive query"),
        ("42611", "invalid column definition"),
        ("42622", "name too long"),
        ("42939", "reserved name"),
        ("42P21", "collation mismatch"),
        ("42P22", "collation cannot be determined"),
        ("42830", "invalid foreign key"),
        ("428C9", "cannot insert into a generated column"),
        ("42P11", "invalid cursor definition"),
        ("42602", "invalid name"),
        ("42P03", "duplicate cursor"),
        ("22012", "division by zero"),
        ("22P02", "invalid input syntax for a type: a value could not be read as that type"),
        ("22003", "numeric value out of range"),
        ("22001", "string too long for the type"),
        ("22007", "invalid date or time format"),
        ("22008", "date or time field out of range"),
        ("22023", "invalid parameter value"),
        ("22004", "null value not allowed"),
        ("2201W", "invalid LIMIT"),
        ("2201X", "invalid OFFSET"),
        ("22P05", "untranslatable character"),
        ("22021", "character not valid in this encoding"),
        ("2202E", "array subscript error"),
        ("22P04", "bad COPY file format"),
        ("2200N", "invalid XML content"),
        ("22032", "invalid JSON text"),
        ("22030", "duplicate JSON object key"),
        ("2203A", "SQL/JSON member not found"),
        ("22019", "invalid escape character"),
        ("2201B", "invalid regular expression"),
        ("22025", "invalid escape sequence"),
        ("21000", "more than one row returned by a subquery used as an expression"),
        ("23505", "unique violation"),
        ("23503", "foreign key violation"),
        ("23502", "not-null violation"),
        ("23514", "check constraint violation"),
        ("23P01", "exclusion constraint violation"),
        ("25006", "a write in a read-only transaction"),
        ("25P02", "the transaction failed before; it is rolled back"),
        ("25001", "the statement cannot run inside a transaction"),
        ("40001", "serialization failure"),
        ("40P01", "deadlock detected"),
        ("53100", "the server's disk is full"),
        ("53200", "the server ran out of memory"),
        ("53300", "too many connections"),
        ("54000", "program limit exceeded"),
        ("54001", "statement too complex"),
        ("54011", "too many columns"),
        ("57014", "the statement was cancelled (by the user or a timeout)"),
        ("55P03", "a lock could not be taken in time"),
        ("55000", "object not in the required state"),
        ("0A000", "feature not supported"),
        ("3D000", "database does not exist"),
        ("3F000", "schema does not exist"),
        ("2BP01", "dependent objects still exist"),
        ("P0001", "an error raised by a function (RAISE)"),
        ("P0002", "no data found"),
        ("P0003", "too many rows"),
        ("P0004", "assertion failed"),
        ("XX000", "internal error of the server"),
        ("57P01", "the server is shutting down"),
        ("08006", "the connection failed"),
        ("28P01", "the password was refused"),
        ("28000", "invalid authorization"),
    ];
    PG.iter().find(|(c, _)| *c == s.as_str()).map_or_else(|| class_message(s.class()), |(_, m)| m)
}

/// MySQL and MariaDB error numbers: the number, the message, and whether the error is one of
/// parsing or binding, whose quoted name may go back when the client wrote it.
const MYSQL: &[(i64, &str, bool)] = &[
    (1064, "syntax error", true),
    (1149, "syntax error", true),
    (1054, "column does not exist", true),
    (1146, "table does not exist", true),
    (1109, "unknown table in the statement", true),
    (1051, "unknown table", true),
    (1049, "database does not exist", true),
    (1052, "column reference is ambiguous", true),
    (1305, "function or procedure does not exist", true),
    (1630, "function does not exist (check that the name has no space before the parenthesis)", true),
    (1582, "wrong number of arguments to a function", false),
    (1318, "wrong number of arguments", false),
    (1584, "wrong parameters to a function", false),
    (1365, "division by zero", false),
    (1292, "a value was truncated or could not be read as its type", false),
    (1366, "a value could not be read as the column's type", false),
    (1264, "value out of range for the column", false),
    (1690, "numeric value out of range", false),
    (1367, "illegal double value", false),
    (1406, "string too long for the column", false),
    (1062, "duplicate entry for a unique key", false),
    (1586, "duplicate entry for a unique key", false),
    (1451, "foreign key violation: a row is still referenced", false),
    (1452, "foreign key violation: the referenced row does not exist", false),
    (1048, "column cannot be null", false),
    (3819, "check constraint violation", false),
    (1142, "permission denied on the table", false),
    (1143, "permission denied on the column", false),
    (1044, "access denied to the database", false),
    (1045, "access denied", false),
    (1227, "a privilege is missing for this statement", false),
    (1792, "a write in a read-only transaction", false),
    (1290, "the server's options refuse this statement (read-only, secure-file-priv)", false),
    (1295, "this statement cannot be prepared, so it does not run over MCP", false),
    (1317, "the statement was cancelled", false),
    (3024, "the statement ran out of its time (max_execution_time)", false),
    (1969, "the statement ran out of its time (max_statement_time)", false),
    (1205, "a lock could not be taken in time", false),
    (1213, "deadlock: the transaction was rolled back", false),
    (1242, "a subquery returned more than one row", false),
    (1241, "an operand should have one column", false),
    (1222, "the SELECTs of a UNION have different numbers of columns", false),
    (1055, "a selected column is not in GROUP BY (only_full_group_by)", false),
    (1111, "invalid use of an aggregate function", false),
    (1248, "every derived table needs an alias", true),
    (1060, "column named twice", true),
    (1066, "table name or alias used twice", true),
    (1093, "the target table is also read in the FROM clause", false),
    (1065, "the statement is empty", false),
    (3065, "an ORDER BY term is not in the select list of a DISTINCT", false),
    (1235, "feature not supported by this server", false),
    (1221, "incorrect use of a clause", false),
    (1247, "reference not supported", false),
    (1356, "a view refers to tables or columns that are not there", true),
    (1176, "the index named in a hint does not exist", true),
    (1270, "illegal mix of collations", false),
    (1267, "illegal mix of collations", false),
    (1271, "illegal mix of collations", false),
    (3140, "invalid JSON text", false),
    (3141, "invalid JSON text in an argument", false),
    (3143, "invalid JSON path", false),
    (3156, "invalid JSON value for CAST", false),
    (1105, "unknown error", false),
    (2013, "the connection to the server was lost", false),
    (4031, "the server closed the connection", false),
    (1040, "too many connections", false),
    (1114, "the table is full", false),
    (1030, "the storage engine reported an error", false),
    (1104, "the SELECT would examine too many rows (max_join_size)", false),
    (1116, "too many tables in the statement", false),
    (1117, "too many columns", false),
    (1191, "no FULLTEXT index for MATCH", false),
    (1210, "incorrect arguments to a statement", false),
    (1215, "cannot add the foreign key", false),
    (1234, "incorrect use of a variable", false),
    (1327, "undeclared variable", false),
    (3020, "invalid argument for a function", false),
    (1525, "incorrect value", false),
    (1411, "incorrect value for a function", false),
    (1918, "a value could not be converted", false),
];

/// SQL Server message numbers, as [`MYSQL`] has them.
const MSSQL: &[(i64, &str, bool)] = &[
    (40615, "the connection failed: the Azure SQL firewall does not let the client's address in; the user has to allow it", false),
    (40613, "the connection failed: the Azure SQL database is not available right now (a paused one is waking up); try again in a minute", false),
    (102, "syntax error", true),
    (105, "unclosed quotation mark", false),
    (156, "syntax error near a keyword", true),
    (170, "syntax error", false),
    (319, "syntax error: the statement before WITH needs a semicolon", false),
    (207, "invalid column name", true),
    (208, "invalid object name", true),
    (209, "ambiguous column name", true),
    (4104, "a multi-part identifier could not be bound", true),
    (195, "not a recognized function name", true),
    (4121, "neither a column nor a user-defined function of that name", true),
    (2812, "stored procedure not found", true),
    (8120, "a column is in the select list but neither aggregated nor in GROUP BY", true),
    (8134, "division by zero", false),
    (245, "conversion failed: a value could not be read as the target type", false),
    (241, "conversion failed: a date or time could not be read", false),
    (8114, "error converting a data type", false),
    (8115, "arithmetic overflow", false),
    (220, "arithmetic overflow for the data type", false),
    (248, "conversion overflowed the type", false),
    (232, "arithmetic overflow for the type", false),
    (512, "a subquery returned more than one value", false),
    (2627, "unique or primary key violation", false),
    (2601, "duplicate key in a unique index", false),
    (547, "constraint violation (foreign key or check)", false),
    (515, "a column cannot be null", false),
    (8152, "string or binary data would be truncated", false),
    (2628, "string or binary data would be truncated", false),
    (229, "permission denied on the object", false),
    (230, "permission denied on the column", false),
    (262, "permission denied in the database", false),
    (1222, "a lock could not be taken in time", false),
    (1205, "deadlock victim: the transaction was rolled back", false),
    (3930, "the transaction cannot be committed and must be rolled back", false),
    (911, "database does not exist", false),
    (916, "the login cannot access the database", false),
    (4060, "cannot open the database", false),
    (18456, "login failed", false),
    (8623, "the statement is too complex", false),
    (8632, "the statement is too complex", false),
    (116, "only one expression in a subquery that is not with EXISTS", false),
    (147, "an aggregate in WHERE or another place where it is not allowed", false),
    (145, "ORDER BY terms must be in the select list of a DISTINCT", false),
    (1013, "table names or aliases used twice", true),
    (1033, "ORDER BY in a view, subquery or CTE needs TOP or OFFSET", false),
    (4145, "a non-boolean expression where a condition is expected", false),
    (174, "wrong number of arguments to a function", false),
    (189, "wrong number of arguments to a function", false),
    (8117, "operand data type invalid for the operator", false),
    (402, "data types incompatible in the operator", false),
    (206, "operand type clash", false),
    (8116, "argument data type invalid for the function", false),
    (535, "DATEDIFF overflowed", false),
    (517, "adding a value to a date overflowed", false),
    (9809, "the conversion style is not supported", false),
    (11501, "the statement could not be analyzed because of compile errors", false),
    (11514, "the result shape could not be determined: the statement holds dynamic SQL", false),
    (11525, "the result shape could not be determined: the statement uses a temporary table", false),
    (11526, "the result shape could not be determined: the statement uses a temporary table", false),
    (11529, "the result shape could not be determined: the statement uses a temporary table", false),
    (8180, "the statement could not be prepared", false),
    (8179, "the prepared statement could not be found", false),
    (3906, "the database is read-only", false),
    (3701, "the object cannot be dropped: it does not exist or there is no permission", false),
    (3902, "COMMIT without BEGIN TRANSACTION", false),
    (3903, "ROLLBACK without BEGIN TRANSACTION", false),
    (1934, "the statement needs other SET options", false),
    (7202, "linked server not found", false),
    (16945, "cursor error", false),
    (3621, "the statement was ended", false),
    (9002, "the transaction log is full", false),
    (1105, "the database's file group is full", false),
    (701, "the server ran out of memory", false),
    (8645, "the statement waited too long for memory", false),
];

/// The first words of SQLite's own texts, the message for each, and whether the error is one
/// of parsing or binding, as [`MYSQL`] has them ([`sqlite_message`]).
const SQLITE: &[(&str, &str, bool)] = &[
    ("no such table", "table does not exist", true),
    ("no such column", "column does not exist", true),
    ("no such function", "function does not exist", true),
    ("no such collation", "collation does not exist", true),
    ("ambiguous column name", "column reference is ambiguous", true),
    ("wrong number of arguments", "wrong number of arguments to a function", false),
    ("misuse of aggregate", "misuse of an aggregate function", false),
    ("misuse of window function", "misuse of a window function", false),
    ("incomplete input", "the statement is incomplete", false),
    ("unrecognized token", "unrecognized token", false),
    ("Multiple statements provided", "more than one statement", false),
    ("attempt to write a readonly database", "a write on a read-only connection", false),
    ("interrupted", "the statement was cancelled", false),
];

/// SQLite's result codes are coarse: SQLITE_ERROR covers most mistakes in a statement, so its
/// fixed message is picked by the first words of SQLite's own text, which describe the kind of
/// mistake. Nothing of that text goes out.
fn sqlite_message(e: &DbError) -> &'static str {
    let code = match e.code {
        Some(ErrorCode::Number(n)) => Some(n),
        _ => None,
    };
    let m = e.message.as_str();
    if let Some((_, msg, _)) = SQLITE.iter().find(|(p, _, _)| m.starts_with(p)) {
        return msg;
    }
    if m.contains("syntax error") {
        return "syntax error";
    }
    match code {
        Some(275) => "check constraint violation",
        Some(787) => "foreign key violation",
        Some(1299) => "not-null violation",
        Some(1555) | Some(2067) | Some(2579) => "unique or primary key violation",
        Some(3091) => "value of the wrong type for a strict column",
        Some(c) => match c & 0xff {
            1 => "error in the statement",
            2 => "internal error of SQLite",
            3 => "permission denied",
            4 => "the statement was aborted",
            5 => "the database file is locked by another connection",
            6 => "a table is locked",
            7 => "SQLite ran out of memory",
            8 => "a write on a read-only connection",
            9 => "the statement was cancelled",
            10 => "a disk error",
            11 => "the database file is malformed",
            13 => "the disk is full",
            14 => "the database file cannot be opened",
            17 => "the schema changed; run it again",
            18 => "a string or blob is too big",
            19 => "constraint violation",
            20 => "data type mismatch",
            21 => "the statement was used wrongly",
            23 => "not authorized",
            25 => "a parameter or column index is out of range",
            26 => "the file is not a database",
            _ => "error",
        },
        None => "the statement failed; SQLite gave no code",
    }
}

/// KQL's codes the app has a message of its own for (A1 recorded both).
const KQL: &[(&str, &str)] = &[
    ("SYN0002", "syntax error: the query could not be read from the position on"),
    ("SEM0100", "no column, table, variable or function of that name is known here"),
];

/// A fixed text for KQL's `code` (PLAN-APPINSIGHTS section 9): the client gets the code, and
/// the position a syntax error has, never the server's text. A code without its own text says
/// its kind.
fn kql_message(code: KqlCode) -> &'static str {
    if let Some((_, m)) = KQL.iter().find(|(c, _)| *c == code.as_str()) {
        m
    } else if code.is_syntax() {
        "syntax error"
    } else if code.is_semantic() {
        "a name, type or argument the server could not resolve"
    } else {
        "error"
    }
}

/// Whether the error is one of parsing or binding, whose quoted name may go back when the client
/// wrote it. KQL's `SEM0100` quotes the name it could not resolve ("Failed to resolve column or
/// scalar expression named 'X'").
fn names_a_name(engine: Engine, e: &DbError, code: Option<ErrorCode>) -> bool {
    match (engine, code) {
        (Engine::Postgres, Some(ErrorCode::SqlState(s))) => s.class() == "42",
        (Engine::Mysql, Some(ErrorCode::Number(n))) => known(MYSQL, n).is_some_and(|k| k.2),
        (Engine::Mssql, Some(ErrorCode::Number(n))) => known(MSSQL, n).is_some_and(|k| k.2),
        (Engine::AzureLogs, Some(ErrorCode::Kql(k))) => k.as_str() == "SEM0100",
        // SQLite's syntax error starts `near "…"`; its message is picked by what it contains.
        (Engine::Sqlite, _) => {
            let m = e.message.as_str();
            SQLITE.iter().any(|(p, _, names)| *names && m.starts_with(p)) || m.starts_with("near \"")
        }
        _ => false,
    }
}

/// The name KQL's `SEM0100` could not resolve, as it quotes it after `named` (the operator it
/// quotes first is not the name, [`crate::kql::unresolved::unresolved_name`]), if the client's
/// KQL `sql` writes it.
fn kql_name_in(message: &str, sql: &str) -> Option<Ident> {
    let name = crate::kql::unresolved::unresolved_name(message)?;
    ClientNames::of(Engine::AzureLogs, sql).name(name)
}

/// The first name `message` mentions that is an identifier of `sql`: its quoted parts, and the
/// unquoted forms PostgreSQL (`column t.x does not exist`) and SQLite (`no such column: x`) use.
fn name_in(engine: Engine, message: &str, sql: &str) -> Option<Ident> {
    let mut candidates: Vec<&str> = Vec::new();
    for q in ['"', '\'', '`'] {
        let mut rest = message;
        while let Some(a) = rest.find(q) {
            let after = &rest[a + 1..];
            let Some(b) = after.find(q) else { break };
            candidates.push(&after[..b]);
            rest = &after[b + 1..];
        }
    }
    for prefix in ["column ", "relation ", "function ", "type ", "schema "] {
        if let Some(rest) = message.strip_prefix(prefix)
            && let Some(name) = rest.split(" does not exist").next()
        {
            candidates.push(name.split('(').next().unwrap_or(name));
        }
    }
    if let Some((_, rest)) = message.split_once(": ") {
        candidates.push(rest.lines().next().unwrap_or(rest).trim());
    }
    let names = ClientNames::of(engine, sql);
    candidates.into_iter().find_map(|c| names.name(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::SqlPosition;

    /// A login that stayed here because the connection goes to another server now says so, not
    /// which: the text the user reads names both.
    #[test]
    fn a_login_given_for_another_server_says_what_to_do() {
        let e = DbError::new(Stage::Login, "It was given for old.acme.example").with_obstacle(Some(Obstacle::GivenElsewhere));
        let s = safe_error(Engine::Postgres, &e, "SELECT 1");
        assert_eq!(s.message, "the connection failed: the user has not let its login go to this server yet; they have to open the connection in Kvero");
        assert!(s.code.is_none() && s.position.is_none() && s.ident.is_none());
    }

    /// A KQL error goes to the client as its kind and its code, never with the server's text,
    /// which may quote a value.
    #[test]
    fn kql_errors_say_their_kind() {
        let kind = |code: &str| {
            let e = DbError::new(Stage::Query, "'where' operator: Failed to resolve column 'CANARY'").with_kql_code(code);
            let s = safe_error(Engine::AzureLogs, &e, "T | where CANARY == 1");
            (s.message, s.code.map(|c| c.to_string()))
        };
        assert_eq!(kind("SYN0002"), ("syntax error: the query could not be read from the position on", Some("SYN0002".to_string())));
        assert_eq!(kind("SYN0001"), ("syntax error", Some("SYN0001".to_string())));
        assert_eq!(kind("SEM0100"), ("no column, table, variable or function of that name is known here", Some("SEM0100".to_string())));
        assert_eq!(kind("SEM0001"), ("a name, type or argument the server could not resolve", Some("SEM0001".to_string())));
        assert_eq!(kind("LIM0001"), ("error", Some("LIM0001".to_string())));
        // A syntax error keeps its place, in characters of the client's text: the server's
        // position 19 counts the emoji as two UTF-16 units, the driver made it byte 20.
        let e = DbError::new(Stage::Query, "Query could not be parsed at 'by' on line [1,19]").with_kql_code("SYN0002").with_position(SqlPosition::Offset(20));
        let s = safe_error(Engine::AzureLogs, &e, "print s=\"😀\", t=1 by");
        assert_eq!(s.position, Some(ErrorPosition { line: 1, column: Some(18) }));
        assert!(s.ident.is_none());
        // The name SEM0100 could not resolve goes back from a check, when the client wrote it;
        // a value it quotes does not.
        let sem = |message: &str, kql: &str| {
            let e = DbError::new(Stage::Query, message).with_kql_code("SEM0100").at_prepare();
            safe_error(Engine::AzureLogs, &e, kql).ident.map(|i| i.as_str().to_string())
        };
        let m = "'where' operator: Failed to resolve column or scalar expression named 'NoSuchColumn'";
        assert_eq!(sem(m, "AppRequests | where NoSuchColumn == 1").as_deref(), Some("NoSuchColumn"));
        assert_eq!(sem(m, "AppRequests | where Name == 'NoSuchColumn'"), None);
    }

    /// An error as a driver's prepare reports it, with the server's code as it sends it: a
    /// MySQL error number with its SQLSTATE, a SQLSTATE (five characters), or a number. A
    /// SQLSTATE is read as PostgreSQL's driver reads it, so a text that is not one is no code.
    fn err(stage: Stage, message: &str, code: Option<&str>, errno: Option<u32>) -> DbError {
        let e = DbError::new(stage, message).at_prepare();
        match (code, errno) {
            (Some(state), Some(n)) => e.with_errno(n, state),
            (Some(c), None) => match c.parse::<i64>() {
                Ok(n) if c.len() != 5 => e.with_number(n),
                _ => e.with_sqlstate(c),
            },
            (None, _) => e,
        }
    }

    /// The leak cases of PLAN-MCP section 4: whatever the server put in its text, none of it
    /// comes out; the code and a fixed message do.
    #[test]
    fn values_in_error_texts_stay_home() {
        let sql = "SELECT * FROM users WHERE email = 'x'";
        let cases: &[(Engine, DbError, &str)] = &[
            (
                Engine::Postgres,
                err(
                    Stage::Query,
                    "duplicate key value violates unique constraint \"u\"\nDetail: Key (email)=(jane@acme.com) already exists.",
                    Some("23505"),
                    None,
                ),
                "unique violation",
            ),
            (
                Engine::Postgres,
                err(Stage::Query, "invalid input syntax for type integer: \"Müller\"", Some("22P02"), None),
                "invalid input syntax for a type: a value could not be read as that type",
            ),
            (Engine::Postgres, err(Stage::Query, "something new: CANARY-1", Some("22ZZZ"), None), "data exception: a value did not fit the operation or type"),
            (Engine::Postgres, err(Stage::Query, "CANARY-2", Some("ZZ999"), None), "error"),
            (Engine::Postgres, err(Stage::Query, "raised: CANARY-3", Some("P0001"), None), "an error raised by a function (RAISE)"),
            (
                Engine::Mssql,
                err(Stage::Query, "Conversion failed when converting the varchar value 'Müller' to data type int.", Some("245"), None),
                "conversion failed: a value could not be read as the target type",
            ),
            (
                Engine::Mssql,
                err(Stage::Query, "Violation of UNIQUE KEY constraint 'u'. The duplicate key value is (jane@acme.com).", Some("2627"), None),
                "unique or primary key violation",
            ),
            (
                Engine::Mysql,
                err(Stage::Query, "Duplicate entry 'jane@acme.com' for key 'u' (error 1062)", Some("23000"), Some(1062)),
                "duplicate entry for a unique key",
            ),
            (
                Engine::Mysql,
                err(Stage::Query, "Truncated incorrect DOUBLE value: 'Müller' (error 1292)", Some("22007"), Some(1292)),
                "a value was truncated or could not be read as its type",
            ),
            (Engine::Mysql, err(Stage::Query, "CANARY-4 (error 9999)", Some("HY000"), Some(9999)), "error"),
            (Engine::Sqlite, err(Stage::Query, "UNIQUE constraint failed: users.email", Some("2067"), None), "unique or primary key violation"),
            (
                Engine::Postgres,
                err(Stage::Login, "password authentication failed for user \"report\"", Some("28P01"), None),
                "the connection failed: the database login",
            ),
            (
                Engine::Mssql,
                DbError::new(Stage::Login, "the server's firewall does not let address 203.0.113.7 in").with_number(40615),
                "the connection failed: the Azure SQL firewall does not let the client's address in; the user has to allow it",
            ),
            (
                Engine::Mssql,
                DbError::new(Stage::Login, "the database erp is not available right now").with_number(40613),
                "the connection failed: the Azure SQL database is not available right now (a paused one is waking up); try again in a minute",
            ),
            (Engine::Postgres, err(Stage::Query, "the tab was closed", None, None), "the statement failed; the server gave no code"),
        ];
        for (d, e, want) in cases {
            let s = safe_error(*d, e, sql);
            assert_eq!(s.message, *want, "{d:?}: {}", e.message);
            assert!(s.ident.is_none(), "{d:?}: {}", e.message);
        }
    }

    /// A name of a parse or bind error goes back when the client's SQL has it as an identifier,
    /// spelled as the SQL spells it; a quoted value or a name not in the SQL does not.
    #[test]
    fn names_from_mcps_sql_go_back() {
        let n = |d, e: DbError, sql: &str| safe_error(d, &e, sql).ident.map(|i| i.as_str().to_string());
        let pg = Engine::Postgres;
        let sql = "SELECT nope, t.totl FROM crm.ordrs t WHERE name = 'acme_corp'";
        assert_eq!(n(pg, err(Stage::Query, "column \"nope\" does not exist", Some("42703"), None), sql).as_deref(), Some("nope"));
        assert_eq!(n(pg, err(Stage::Query, "column t.totl does not exist", Some("42703"), None), sql).as_deref(), Some("t.totl"));
        assert_eq!(n(pg, err(Stage::Query, "relation \"crm.ordrs\" does not exist", Some("42P01"), None), sql).as_deref(), Some("crm.ordrs"));
        assert_eq!(n(pg, err(Stage::Query, "relation \"acme_corp.secret\" does not exist", Some("42P01"), None), sql), None);
        assert_eq!(n(pg, err(Stage::Query, "column \"acme_corp\" does not exist", Some("42703"), None), sql), None, "a string of the SQL");
        assert_eq!(n(pg, err(Stage::Query, "invalid input syntax for type integer: \"nope\"", Some("22P02"), None), sql), None, "not a bind error");
        let ms = Engine::Mssql;
        let sql = "SELECT [Kunde Nr], x FROM dbo.Kunden";
        assert_eq!(n(ms, err(Stage::Query, "Invalid column name 'Kunde Nr'.", Some("207"), None), sql).as_deref(), Some("Kunde Nr"));
        assert_eq!(n(ms, err(Stage::Query, "Invalid object name 'dbo.Kunden'.", Some("208"), None), sql).as_deref(), Some("dbo.Kunden"));
        let my = Engine::Mysql;
        let sql = "select totl from orders";
        assert_eq!(n(my, err(Stage::Query, "Unknown column 'totl' in 'field list' (error 1054)", Some("42S22"), Some(1054)), sql).as_deref(), Some("totl"));
        assert_eq!(
            n(my, err(Stage::Query, "Table 'shop.orders' doesn't exist (error 1146)", Some("42S02"), Some(1146)), "select * from shop.orders").as_deref(),
            Some("shop.orders")
        );
        let lite = Engine::Sqlite;
        assert_eq!(n(lite, err(Stage::Query, "no such column: totl", Some("1"), None), sql).as_deref(), Some("totl"));
        assert_eq!(n(lite, err(Stage::Query, "near \"form\": syntax error", Some("1"), None), "select * form t").as_deref(), Some("form"));
    }

    /// An error raised while running names nothing, also when the client's SQL holds the word:
    /// which name the server reports there depends on the rows.
    #[test]
    fn runtime_errors_name_nothing() {
        let sql = "SELECT name::regclass AS alice, 1 AS bob FROM customers";
        let mut e = err(Stage::Query, "relation \"bob\" does not exist", Some("42P01"), None);
        assert_eq!(safe_error(Engine::Postgres, &e, sql).ident.map(|i| i.as_str().to_string()).as_deref(), Some("bob"));
        e.at_prepare = false;
        let s = safe_error(Engine::Postgres, &e, sql);
        assert_eq!((s.ident, s.message), (None, "relation does not exist"));
    }

    #[test]
    fn codes_and_positions() {
        let sql = "SELECT 1,\n  nope";
        let mut e = err(Stage::Query, "column \"nope\" does not exist", Some("42703"), None);
        e.position = Some(SqlPosition::Offset(12));
        let s = safe_error(Engine::Postgres, &e, sql);
        assert_eq!(s.code, Some(ErrorCode::SqlState(SqlState::parse("42703").unwrap())));
        assert_eq!(s.position, Some(ErrorPosition { line: 2, column: Some(3) }));
        let s = safe_error(Engine::Mysql, &err(Stage::Query, "x", Some("42000"), Some(1064)), sql);
        assert_eq!((s.code, s.message), (Some(ErrorCode::Number(1064)), "syntax error"));
        let s = safe_error(Engine::Mysql, &err(Stage::Query, "x", Some("23000"), None), sql);
        assert_eq!(s.message, "integrity constraint violation");
        // A code that is not a SQLSTATE is no code at all.
        let s = safe_error(Engine::Postgres, &err(Stage::Query, "x", Some("Key (a)=(b)"), None), sql);
        assert_eq!(s.code, None);
    }
}
