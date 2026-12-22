//! Whether the login can change anything, for a session that runs an MCP client's SQL
//! ([`Driver::rights`](crate::driver::Driver::rights)): the batch that asks the server.
//!
//! A statement of the client's reaches every database the login may open (`other_db.dbo.t`), so
//! the batch asks the server and then each of those databases. Each is a place that says one of
//! five things ([`READS`] and the ones after it), and what weighs most of all they say is said of
//! the login. It can write if any place says so; if none does, but one is not told everything or
//! does not answer, nothing is established; if every place answered in full, but the login may be
//! in a group, that is what is said ([`GROUPED`]); and only where every place says that it reads
//! does it only read.
//!
//! The batch names the permissions that only read ([`READING`], [`VIEWING`]) and takes every
//! other for one that writes, so one that a later version adds counts as writing until it is
//! known here. At both levels it looks at
//!
//! - the fixed roles, by name. One that changes something is enough, whatever is denied on single
//!   things beside it;
//! - the rights in effect on the server or the database as a whole (`fn_my_permissions`);
//! - the grants to the login, its users and their roles on anything below that (a table, a
//!   column, a schema, a queue, a user to act as, `xp_cmdshell`), and what they own there. Here a
//!   deny counts: a right on a table or a schema that one takes back is none;
//! - what keeps the login from being told of all this. Then nothing is established.
//!
//! The grants are read, rather than `HAS_PERMS_BY_NAME` asked of every object, as that takes
//! about half a second per 5000 tables, waits for every table somebody is altering or filling
//! with `SELECT INTO`, and answers 0, not an error, when that wait times out.
//!
//! What the login has through a Windows or a Microsoft Entra group is found where it is in effect
//! on the whole server or database, or through a fixed role; a grant to the group on a single
//! thing is not, as whether a member sees it is not documented. So a login that may be in such a
//! group is never said to only read. For a Microsoft Entra login, which is never known to be in
//! none, the user decides on each run ([`Rights::Grouped`]); a Windows login is refused. A SQL
//! login cannot be in one: it is made in SQL Server and
//! based on no Windows user, and `IS_MEMBER` answers nothing about Windows groups for it.
//!
//! Left out on purpose, and so not told of a login that is said to only read:
//!
//! - a database nobody like the login gets into ([`SHUT`]), and `tempdb` ([`databases`]);
//! - `EXECUTE` on a type or an XML schema, and what `public` and `guest` are given on the
//!   server's own objects: thousands come with the server, and one that somebody granted since
//!   looks the same;
//! - on Azure SQL Managed Instance, who owns an endpoint or one of Service Broker's things, as
//!   the views that tell are documented for SQL Server only.
//!
//! The answer is that of the moment it is asked: a right granted after it is missed, by every
//! batch of the request it was asked for. The next request asks again.
//!
//! The batch keeps to the T-SQL of SQL Server 2008, the oldest that `tiberius` speaks to: such
//! servers are what outdated TLS is offered for.
//!
//! The tests run it on SQL Server 2017 to 2025 with SQL logins. What it asks of older servers, of
//! Azure and Fabric, and of Windows and Entra logins follows Microsoft's documentation alone.

use kvero_core::assist::refusal;
use kvero_core::config::DbAuth;
use kvero_core::driver::{Column, DbError, ErrorCode, Flow, Message, Sink, Stage};
use kvero_core::result::Chunk;
use kvero_core::value::Cell;

use crate::driver::Rights;

// What a place says of the login, each weighing more than those before it.

/// The login only reads.
const READS: i64 = 0;
/// All that is shown only reads, but the login may have more through a group ([`GROUPS`]).
const GROUPED: i64 = 1;
/// The place did not answer this time, which says nothing of the login.
const UNANSWERED: i64 = 2;
/// The login is not told of everything it can do, and will not be until something is changed for
/// it.
const UNKNOWN: i64 = 3;
/// The login can write.
const WRITES: i64 = 4;

/// The permissions that do no more than read and connect; [`VIEWING`] are the others that change
/// nothing.
const READING: &[&str] =
    &["CONNECT", "CONNECT SQL", "CONNECT ANY DATABASE", "CONNECT REPLICATION", "SELECT", "SELECT ALL USER SECURABLES", "REFERENCES", "SHOWPLAN", "UNMASK"];

/// The permissions that let the login look at definitions and state: all the `VIEW …` ones that
/// SQL Server 2017 to 2025 have.
const VIEWING: &[&str] = &[
    "VIEW ANY COLUMN ENCRYPTION KEY DEFINITION",
    "VIEW ANY COLUMN MASTER KEY DEFINITION",
    "VIEW ANY CRYPTOGRAPHICALLY SECURED DEFINITION",
    "VIEW ANY DATABASE",
    "VIEW ANY DEFINITION",
    "VIEW ANY ERROR LOG",
    "VIEW ANY PERFORMANCE DEFINITION",
    "VIEW ANY SECURITY DEFINITION",
    "VIEW ANY SENSITIVITY CLASSIFICATION",
    "VIEW CHANGE TRACKING",
    "VIEW CRYPTOGRAPHICALLY SECURED DEFINITION",
    "VIEW DATABASE PERFORMANCE STATE",
    "VIEW DATABASE SECURITY AUDIT",
    "VIEW DATABASE SECURITY STATE",
    "VIEW DATABASE STATE",
    "VIEW DEFINITION",
    "VIEW LEDGER CONTENT",
    "VIEW PERFORMANCE DEFINITION",
    "VIEW SECURITY DEFINITION",
    "VIEW SERVER PERFORMANCE STATE",
    "VIEW SERVER SECURITY AUDIT",
    "VIEW SERVER SECURITY STATE",
    "VIEW SERVER STATE",
];

/// The fixed server roles that change something: all but those of SQL Server 2022 that only read
/// or connect (`##MS_…Reader##`, `##MS_DatabaseConnector##`). For a role the server does not know
/// `IS_SRVROLEMEMBER` answers NULL, which counts as no. Azure SQL Database, which has those of
/// SQL Server 2022, answers 0 for the older ones.
const SERVER_ROLES: &[&str] = &[
    "sysadmin", "serveradmin", "securityadmin", "processadmin", "setupadmin", "bulkadmin", "diskadmin", "dbcreator", "##MS_DatabaseManager##",
    "##MS_LoginManager##", "##MS_ServerStateManager##",
];

/// The fixed database roles that change something: all but `db_datareader` and the two denying
/// ones. The last two are those of Azure SQL Database's `master`.
const DATABASE_ROLES: &[&str] =
    &["db_owner", "db_accessadmin", "db_securityadmin", "db_ddladmin", "db_backupoperator", "db_datawriter", "dbmanager", "loginmanager"];

/// The errors that say a database cannot be entered until somebody changes it, the login, or the
/// server: it is gone (911), the login has no user in it (916), it is open to its owners only
/// (923), damaged or without its files (926, 945), being restored (927), offline (942), of another
/// version (943, 946), a mirror (954), or a copy in an availability group that is not read this
/// way (976, 978, 979). No statement of the client's gets there either, so it is left out.
///
/// Not among them are those of a database that opens by itself, as its text says ("try again
/// later"): it is starting or being recovered (921, 922, 941), its one seat is taken (924), it is
/// changing its state (952), or its mirroring or its availability group is settling (955, 956,
/// 982, 983, 988). The client's SQL may get in a moment after the check, so such a database has not
/// answered.
const SHUT: &str = "911, 916, 923, 926, 927, 942, 943, 945, 946, 954, 976, 978, 979";

/// The errors that end the check: the wait for a lock was over (1222), or the batch was chosen to
/// end a deadlock (1205). They are the run's own error, with the number the client can look up.
const ENDS: [i64; 2] = [1222, 1205];

/// What a login that may be in a group is told.
const GROUPS: &str = "the login may have rights through a Windows or Microsoft Entra group that it is not told of";

/// What a session reaches, which decides what is asked: a catalog view that is not there would
/// refuse every login, so each kind is asked for those Microsoft documents for it.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    /// Azure SQL Database, and a SQL database in Fabric: the session's own database only.
    Database,
    /// Azure SQL Managed Instance: a whole server, without some of the views of one.
    Managed,
    Server,
}

/// The batch that asks, for a server of `edition` (`SERVERPROPERTY('EngineEdition')`) that was
/// logged in to by `auth`: one row, with what is said of the login ([`READS`] and the ones after
/// it), the number of an error that ended the check ([`ENDS`]), and the place and the reason, for
/// the user.
///
/// A wait for a lock ends after 3 s, so that somebody else's open transaction does not hold the
/// client's run up for as long as it likes. The limit is set outside the scope the questions run
/// in, as entering that can wait too. The wait is without limit again after it; where the batch
/// failed or was cancelled before that, the next one, which comes before anything of the
/// client's, sees to it.
pub fn question(edition: Option<i32>, auth: DbAuth) -> String {
    let reach = match edition {
        Some(5 | 12) => Reach::Database,
        Some(8) => Reach::Managed,
        _ => Reach::Server,
    };
    let sql = format!(
        "SET NOCOUNT ON; \
         DECLARE @answer int, @why nvarchar(4000), @here int, @said nvarchar(4000), @error int, @id int, @name nvarchar(260), @there nvarchar(300); \
         SET @answer = {READS}; \
         {} {} \
         SELECT @answer, NULL, @why",
        place("N'the server'", &on_server(reach, auth).ask(), "0"),
        databases(reach)
    );
    format!("SET LOCK_TIMEOUT 3000; EXEC sys.sp_executesql {}; SET LOCK_TIMEOUT -1", literal(&sql))
}

/// Keeps the row that [`question`] is answered with.
#[derive(Debug, Default)]
pub(super) struct Answer {
    /// What is said of the login.
    says: Option<i64>,
    /// The number of the error that ended the check.
    error: Option<i64>,
    /// The place and the reason, with the server's own words.
    why: Option<String>,
}

impl Sink for Answer {
    fn columns(&mut self, _: &[Column]) {}
    fn rows(&mut self, chunk: Chunk) -> Flow {
        let cell = |c: usize| (chunk.rows() > 0 && c < chunk.columns()).then(|| chunk.cell(0, c));
        let number = |c: usize| if let Some(Cell::Int(n)) = cell(c) { Some(n) } else { None };
        if self.says.is_none() {
            self.says = number(0);
            self.error = number(1);
            self.why = cell(2).filter(|c| !c.is_null()).map(|c| {
                let mut text = String::new();
                kvero_core::value::write_plain(c, &mut text);
                text
            });
        }
        Flow::Continue
    }
    fn message(&mut self, _: Message) {}
}

impl Answer {
    /// What the answer means for a login by `auth`: that it only reads is said by nothing but the
    /// one number for it. An error that ended the check is the run's.
    pub(super) fn read(self, auth: DbAuth) -> Result<Rights, DbError> {
        let why = self.why.unwrap_or_else(|| "the server's answer was not the one expected".into());
        if let Some(n) = self.error {
            return Err(DbError::new(Stage::Query, why).with_number(n));
        }
        Ok(match self.says {
            Some(READS) => Rights::ReadOnly,
            Some(WRITES) => Rights::Writes,
            Some(GROUPED) if auth.is_entra() => Rights::Grouped { note: why },
            Some(GROUPED | UNKNOWN) => Rights::Unknown { why: refusal::RIGHTS_UNKNOWN, note: why },
            _ => Rights::Unknown { why: refusal::RIGHTS_UNANSWERED, note: why },
        })
    }
}

/// Whether the check ended with `e` for a lock of somebody else's, which says nothing of the login
/// nor of the server.
pub(super) fn ends(e: &DbError) -> bool {
    matches!(e.code, Some(ErrorCode::Number(n)) if ENDS.contains(&n))
}

/// Asks each database the session reaches, until one says that the login can write.
///
/// On a whole server `tempdb` (2) is left out: every login may make temporary tables there, and
/// nothing of what is in it outlasts the server's next start. Whether a database lets the login
/// in is tried, as `HAS_DBACCESS` says no, too, when it waited in vain for a lock.
fn databases(reach: Reach) -> String {
    let ask = format!("EXEC @there {}, N'@here int OUTPUT, @said nvarchar(4000) OUTPUT', @here OUTPUT, @said OUTPUT;", literal(&in_database(reach).ask()));
    if reach == Reach::Database {
        // The session is in it, so none of its errors says that nobody gets there.
        let ask = place("N'database ' + @name", &ask, "0");
        return format!("IF @answer <> {WRITES} BEGIN SELECT @name = QUOTENAME(DB_NAME()), @there = N'sys.sp_executesql'; {ask} END;");
    }
    format!(
        "SET @id = 0; \
         WHILE @id IS NOT NULL AND @answer <> {WRITES} \
         BEGIN \
         SELECT @id = MIN(database_id) FROM sys.databases WHERE database_id > @id AND database_id <> 2; \
         SET @name = NULL; \
         SELECT @name = QUOTENAME(name) FROM sys.databases WHERE database_id = @id; \
         IF @name IS NOT NULL BEGIN SET @there = @name + N'.sys.sp_executesql'; {} END; \
         END;",
        place("N'database ' + @name", &ask, SHUT)
    )
}

/// Asks one place, `name`, with `ask`, which sets `@here` to what it says of the login and
/// `@said` to why, and adds that to `@answer` and `@why`. An error among `shut` says that there is
/// nothing to ask, and one that denies the login a look at the catalog that it is not told;
/// after any other, and without an answer, the place has not answered.
fn place(name: &str, ask: &str, shut: &str) -> String {
    let ends = ENDS.map(|n| n.to_string()).join(", ");
    format!(
        "SELECT @here = NULL, @said = NULL, @error = NULL; \
         BEGIN TRY {ask} END TRY \
         BEGIN CATCH \
         SELECT @error = ERROR_NUMBER(), @said = ERROR_MESSAGE(); \
         SET @here = CASE WHEN @error IN ({shut}) THEN {READS} WHEN @error IN (229, 230) THEN {UNKNOWN} ELSE {UNANSWERED} END; \
         END CATCH; \
         IF @error IN ({ends}) BEGIN SELECT {UNANSWERED}, @error, @said; RETURN; END; \
         SET @here = ISNULL(@here, {UNANSWERED}); \
         IF @here > @answer SELECT @answer = @here, @why = {name} + N': ' + ISNULL(@said, N'no answer');"
    )
}

/// What a place is asked of the login.
struct Questions {
    /// Hold where the login can write, and are answered to every login.
    told: Vec<String>,
    /// Hold where the login can write, and are read from the catalog.
    read: Vec<String>,
    /// Hold where the login is not told of everything, each with the reason for the user.
    kept: Vec<(String, &'static str)>,
    /// Holds where the login may have more rights through a group, which it is not told of either.
    /// Asked last: only where nothing else is kept from it is this all that is open.
    grouped: Option<String>,
}

impl Questions {
    /// The statements that ask, each step only while the ones before it found nothing: a login
    /// that may not read the catalog is still known to write by a fixed role.
    fn ask(&self) -> String {
        let yes_if = |conditions: &[String]| format!("CASE WHEN {} THEN {WRITES} ELSE {READS} END", conditions.join(" OR "));
        let mut sql = format!("SET @here = {};", yes_if(&self.told));
        if !self.read.is_empty() {
            sql.push_str(&format!(" IF @here = {READS} SET @here = {};", yes_if(&self.read)));
        }
        let reasons: String = self.kept.iter().map(|(condition, reason)| format!(" WHEN {condition} THEN {}", literal(reason))).collect();
        sql.push_str(&format!(" IF @here = {READS} SET @said = CASE{reasons} END; IF @said IS NOT NULL SET @here = {UNKNOWN};"));
        if let Some(grouped) = &self.grouped {
            sql.push_str(&format!(" IF @here = {READS} AND {grouped} SELECT @here = {GROUPED}, @said = {};", literal(GROUPS)));
        }
        sql
    }
}

/// Holds for a permission that does more than read. The long list is looked at for a name that
/// may be in it only: the thousands that everyone is given on the server's own objects are asked
/// this too, and comparing each with every name takes a third of the check's time.
fn writing() -> String {
    let list = |names: &[&str]| names.iter().map(|p| format!("'{p}'")).collect::<Vec<_>>().join(", ");
    format!("permission_name NOT IN ({}) AND (permission_name NOT LIKE 'VIEW %' OR permission_name NOT IN ({}))", list(READING), list(VIEWING))
}

/// Asks about the server as a whole, and on a whole server about what is on it: another login the
/// login can act as or change, and a server role it can change (not a group, which nobody can act
/// as, and which may answer for a login that is in it); a grant on anything of the server's, or
/// any it may pass on; and an endpoint it owns. In Azure SQL Database nobody is given a right on
/// the server but by its fixed roles, and `HAS_PERMS_BY_NAME` takes neither the server nor a
/// login, so that much is not asked there.
fn on_server(reach: Reach, auth: DbAuth) -> Questions {
    const MINE: &str = "(SELECT principal_id FROM sys.server_principals WHERE principal_id = SUSER_ID() OR type = 'R' AND IS_SRVROLEMEMBER(name) = 1)";
    let writing = writing();
    let mut told: Vec<String> = SERVER_ROLES.iter().map(|r| format!("IS_SRVROLEMEMBER('{r}') = 1")).collect();
    told.push(format!("EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'SERVER') WHERE {writing})"));
    let mut read = Vec::new();
    let mut kept = vec![("IS_SRVROLEMEMBER('sysadmin') IS NULL".into(), "it does not say which roles the login is in")];
    if reach != Reach::Database {
        read.push(
            "EXISTS (SELECT 1 FROM sys.server_principals p WHERE p.principal_id <> ISNULL(SUSER_ID(), 0) AND p.type NOT IN ('G', 'X') AND (\
             HAS_PERMS_BY_NAME(QUOTENAME(p.name), CASE p.type WHEN 'R' THEN 'SERVER ROLE' ELSE 'LOGIN' END, 'ALTER') = 1 \
             OR p.type <> 'R' AND HAS_PERMS_BY_NAME(QUOTENAME(p.name), 'LOGIN', 'IMPERSONATE') = 1))"
                .into(),
        );
        read.push(format!(
            "EXISTS (SELECT 1 FROM sys.server_permissions WHERE (state = 'W' OR state = 'G' AND class <> 100 AND {writing}) \
             AND grantee_principal_id IN {MINE})"
        ));
        if reach == Reach::Server {
            read.push(format!("EXISTS (SELECT 1 FROM sys.endpoints WHERE principal_id IN {MINE})"));
        }
        kept.push((
            "NOT EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'SERVER') WHERE permission_name = 'VIEW ANY DATABASE')".into(),
            "the login does not see every database (VIEW ANY DATABASE)",
        ));
        kept.push((
            "NOT EXISTS (SELECT 1 FROM sys.server_principals WHERE principal_id = SUSER_ID())".into(),
            "it does not show the login itself, which may not look at definitions or has come in through a group",
        ));
        kept.push((
            format!(
                "EXISTS (SELECT 1 FROM sys.server_permissions WHERE state = 'D' \
                 AND permission_name IN ('VIEW DEFINITION', 'VIEW ANY DEFINITION', 'VIEW ANY SECURITY DEFINITION') AND grantee_principal_id IN {MINE})"
            ),
            "the login is denied a look at definitions there",
        ));
    }
    let grouped = match (auth, reach) {
        (DbAuth::Sql, _) => None,
        // The token names every login and group whose grants are in effect. Windows groups are
        // told by their type; whatever else a token holds is not understood here.
        (DbAuth::Windows, Reach::Server) => {
            Some("EXISTS (SELECT 1 FROM sys.login_token t WHERE t.type NOT IN ('SQL LOGIN', 'WINDOWS LOGIN', 'SERVER ROLE'))".into())
        }
        // How the groups of an Entra ID account show is not documented; on a Managed Instance a
        // Windows login is one too, and `sys.login_token` is not documented there.
        _ => Some("1 = 1".into()),
    };
    Questions { told, read, kept, grouped }
}

/// Asks about the current database.
fn in_database(reach: Reach) -> Questions {
    const MINE: &str = "(SELECT t.principal_id FROM sys.user_token t)";
    let writing = writing();
    let mut told: Vec<String> = DATABASE_ROLES.iter().map(|r| format!("IS_MEMBER('{r}') = 1")).collect();
    told.push(format!("EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'DATABASE') WHERE {writing})"));
    // The grants, a harmless one too when the login may pass it on, but not
    // - `EXECUTE` on a type or an XML schema, which lets a variable or a column be of it;
    // - what the server grants everyone on its own objects (0 is `public`, 2 `guest`);
    // - one that a deny, or `db_denydatawriter`, takes back. An object that is being altered has
    //   no right at all, not even the one granted, which tells the two apart. A deny on a column
    //   takes the right back from the object as a whole, but leaves it on the other columns.
    let mut read = vec![format!(
        "EXISTS (SELECT 1 FROM (SELECT p.*, \
         CASE p.class WHEN 1 THEN 'OBJECT' WHEN 3 THEN 'SCHEMA' END AS class_name, \
         CASE p.class WHEN 1 THEN QUOTENAME(OBJECT_SCHEMA_NAME(p.major_id)) + '.' + QUOTENAME(OBJECT_NAME(p.major_id)) \
         WHEN 3 THEN QUOTENAME(SCHEMA_NAME(p.major_id)) END AS name FROM sys.database_permissions p) g \
         WHERE (g.state = 'W' OR g.state = 'G' AND g.class <> 0 AND {writing}) AND g.grantee_principal_id IN {MINE} \
         AND NOT (g.class IN (6, 10) AND g.permission_name = 'EXECUTE') \
         AND NOT (g.class = 1 AND g.grantee_principal_id IN (0, 2) AND (g.major_id < 0 OR ISNULL(OBJECTPROPERTY(g.major_id, 'IsMSShipped'), 0) = 1)) \
         AND NOT (g.name IS NOT NULL AND ISNULL(HAS_PERMS_BY_NAME(g.name, g.class_name, 'ANY'), 0) = 1 AND ISNULL(CASE g.minor_id \
         WHEN 0 THEN HAS_PERMS_BY_NAME(g.name, g.class_name, g.permission_name) \
         ELSE HAS_PERMS_BY_NAME(g.name, g.class_name, g.permission_name, COL_NAME(g.major_id, g.minor_id), 'COLUMN') END, 1) = 0 \
         AND NOT EXISTS (SELECT 1 FROM sys.database_permissions d WHERE d.class = 1 AND d.major_id = g.major_id AND d.minor_id > g.minor_id \
         AND d.state = 'D' AND d.grantee_principal_id IN {MINE})))"
    )];
    // What its principals own. `guest`, the server itself and the members of a fixed role own the
    // schema of that name, which is empty. The objects are read past the locks of those being
    // made or altered.
    read.push(format!("EXISTS (SELECT 1 FROM sys.schemas WHERE (schema_id = 1 OR schema_id BETWEEN 5 AND 16383) AND principal_id IN {MINE})"));
    read.push(format!("EXISTS (SELECT 1 FROM sys.objects WITH (READUNCOMMITTED) WHERE principal_id IN {MINE})"));
    read.push(format!("EXISTS (SELECT 1 FROM sys.database_principals WHERE owning_principal_id IN {MINE})"));
    read.extend(owned(reach).map(|view| format!("EXISTS (SELECT 1 FROM sys.{view} WHERE principal_id IN {MINE})")));
    let mut kept = vec![
        // Whoever is here may connect: an answer without that is none.
        (
            "NOT EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'DATABASE') WHERE permission_name = 'CONNECT') OR IS_MEMBER('db_owner') IS NULL".into(),
            "it does not say what the login can do there",
        ),
        // Denied `VIEW DEFINITION` on the database, a user sees no grant to itself, not even its
        // `CONNECT`, nor the deny.
        (
            "EXISTS (SELECT 1 FROM sys.user_token t WHERE t.principal_id > 0 AND t.type NOT LIKE '%GROUP%' AND t.type NOT LIKE '%ROLE%' \
             AND NOT EXISTS (SELECT 1 FROM sys.database_permissions p WHERE p.class = 0 AND p.grantee_principal_id = t.principal_id))"
                .into(),
            "the login does not see its own rights there",
        ),
        // On anything smaller, or through a role, the deny shows. It hides who owns the thing, so
        // also that it is the login, which can then change it.
        (
            format!(
                "EXISTS (SELECT 1 FROM sys.database_permissions WHERE state = 'D' AND permission_name IN ('VIEW DEFINITION', 'VIEW SECURITY DEFINITION') \
                 AND grantee_principal_id IN {MINE})"
            ),
            "the login is denied a look at definitions there",
        ),
    ];
    if reach == Reach::Database {
        kept.push(("DB_NAME() = 'master'".into(), "Azure does not tell in master which server roles a login has; connect to the database to read"));
    }
    // A group may be a user of the database without having a login.
    let grouped = "EXISTS (SELECT 1 FROM sys.user_token t WHERE t.type NOT IN ('SQL USER', 'WINDOWS LOGIN', 'ROLE', 'DATABASE ROLE', 'SERVER ROLE'))";
    Questions { told, read, kept, grouped: Some(grouped.into()) }
}

/// The catalog views of what else in a database has an owner of its own.
fn owned(reach: Reach) -> impl Iterator<Item = &'static str> {
    let everywhere = ["types", "xml_schema_collections", "certificates", "symmetric_keys", "asymmetric_keys", "fulltext_catalogs"];
    let instance = ["assemblies", "routes"].into_iter().filter(move |_| reach != Reach::Database);
    let server = ["services", "service_contracts", "service_message_types", "remote_service_bindings"].into_iter();
    everywhere.into_iter().chain(instance).chain(server.filter(move |_| reach == Reach::Server))
}

/// `sql` as a literal for `sp_executesql`, which takes `N'…'` only.
fn literal(sql: &str) -> String {
    format!("N'{}'", sql.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGINS: [DbAuth; 4] = [DbAuth::Sql, DbAuth::Windows, DbAuth::EntraCli, DbAuth::EntraToken];

    /// The batch with its quotes as in the statements themselves: a text in it is in a literal,
    /// or in a literal in one.
    fn plain(edition: Option<i32>, auth: DbAuth) -> String {
        question(edition, auth).replace("''''", "'").replace("''", "'")
    }

    /// Azure SQL Database, and a SQL database in Fabric, are asked about their own database only:
    /// they do not reach another, and `HAS_PERMS_BY_NAME` knows neither logins nor the server
    /// there. Every other edition, and one the server did not tell, is asked as a whole server.
    /// None is asked for a catalog view that Microsoft does not document for it.
    #[test]
    fn the_edition_decides_what_is_asked() {
        let of_a_server = ["sys.endpoints", "sys.services", "sys.service_contracts", "sys.service_message_types", "sys.remote_service_bindings"];
        let of_an_instance =
            ["sys.databases", "sys.server_principals", "sys.server_permissions", "'LOGIN'", "'SERVER ROLE' ELSE", "sys.assemblies", "sys.routes"];
        for (editions, instance, server) in
            [(&[Some(5), Some(12)][..], false, false), (&[Some(8)], true, false), (&[None, Some(1), Some(2), Some(3), Some(4), Some(9)], true, true)]
        {
            for edition in editions {
                for auth in LOGINS {
                    let sql = plain(*edition, auth);
                    for part in of_an_instance {
                        assert_eq!(sql.contains(part), instance, "{part} for {edition:?}: {sql}");
                    }
                    for part in of_a_server {
                        assert_eq!(sql.contains(part), server, "{part} for {edition:?}: {sql}");
                    }
                    assert!(!sql.contains("HAS_PERMS_BY_NAME(NULL"), "the server is no class of Azure's: {sql}");
                    assert!(sql.contains("sys.certificates"), "{edition:?}: {sql}");
                    assert_eq!(sql.contains("sys.login_token"), server && auth == DbAuth::Windows, "{edition:?}, {auth:?}: {sql}");
                }
            }
        }
    }

    /// Each batch names the writing roles, looks at the rights on the server and in a database,
    /// and bounds the wait for a lock.
    #[test]
    fn each_batch_asks_the_server_and_the_database() {
        for edition in [Some(5), Some(8), Some(3)] {
            let (sql, plain) = (question(edition, DbAuth::Sql), plain(edition, DbAuth::Sql));
            for role in SERVER_ROLES {
                assert!(plain.contains(&format!("IS_SRVROLEMEMBER('{role}') = 1")), "{role}: {plain}");
            }
            for role in DATABASE_ROLES {
                assert!(plain.contains(&format!("IS_MEMBER('{role}') = 1")), "{role}: {plain}");
            }
            for part in ["fn_my_permissions(NULL, 'SERVER')", "fn_my_permissions(NULL, 'DATABASE')", "sys.database_permissions"] {
                assert!(plain.contains(part), "{part}: {plain}");
            }
            assert!(!plain.contains("db_datareader") && !plain.contains("Reader##"), "{plain}");
            assert!(sql.starts_with("SET LOCK_TIMEOUT 3000; ") && sql.ends_with("; SET LOCK_TIMEOUT -1"), "{sql}");
        }
    }

    /// Only a login made in SQL Server is taken to be in no group unasked. Where Microsoft does
    /// not say how the groups of the others show, nothing they answer establishes that they only
    /// read.
    #[test]
    fn only_a_sql_login_is_in_no_group() {
        for edition in [Some(5), Some(12), Some(8), Some(3), None] {
            for auth in LOGINS {
                let sql = plain(edition, auth);
                let never = !(auth == DbAuth::Sql || auth == DbAuth::Windows && !matches!(edition, Some(5 | 8 | 12)));
                assert_eq!(sql.contains("AND 1 = 1 SELECT @here"), never, "{edition:?}, {auth:?}: {sql}");
            }
        }
    }

    /// Nothing that SQL Server 2008, or a database that speaks the T-SQL of an older version, does
    /// not know. This compares names; no server of that version runs the batch in a test.
    #[test]
    fn nothing_newer_than_sql_server_2008_is_asked() {
        // What versions 2012 to 2022 added that such a batch might use, and `APPLY`, which needs
        // compatibility level 90.
        const NEWER: &[&str] = &[
            "THROW", "CONCAT", "CONCAT_WS", "IIF", "CHOOSE", "FORMAT", "TRY_CONVERT", "TRY_CAST", "TRY_PARSE", "PARSE", "STRING_AGG", "STRING_SPLIT", "TRIM",
            "TRANSLATE", "OFFSET", "EOMONTH", "LAG", "LEAD", "GREATEST", "LEAST", "APPLY", "authentication_type", "authentication_type_desc", "containment",
        ];
        for edition in [Some(5), Some(8), Some(3)] {
            for auth in LOGINS {
                let sql = plain(edition, auth);
                let words: Vec<&str> = sql.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
                for new in NEWER {
                    assert!(!words.contains(new), "{new}: {sql}");
                }
            }
        }
    }

    /// Only its own number says that a login only reads: not an answer that did not come, nor one
    /// nobody expects. A lock that was in the way is the run's own error, with its number.
    #[test]
    fn nothing_but_its_own_answer_lets_a_login_through() {
        let read_by = |auth, says, error| Answer { says, error, why: Some("the server: because".into()) }.read(auth);
        let note = || "the server: because".to_string();
        for auth in LOGINS {
            assert_eq!(read_by(auth, Some(READS), None).unwrap(), Rights::ReadOnly);
            assert_eq!(read_by(auth, Some(WRITES), None).unwrap(), Rights::Writes);
            for (says, told) in [
                (Some(UNKNOWN), refusal::RIGHTS_UNKNOWN),
                (Some(UNANSWERED), refusal::RIGHTS_UNANSWERED),
                (Some(5), refusal::RIGHTS_UNANSWERED),
                (Some(-1), refusal::RIGHTS_UNANSWERED),
                (None, refusal::RIGHTS_UNANSWERED),
            ] {
                assert_eq!(read_by(auth, says, None).unwrap(), Rights::Unknown { why: told, note: note() }, "{auth:?}: {says:?}");
            }
            // The user may let an Entra login run all the same, and no other.
            let grouped = if auth.is_entra() { Rights::Grouped { note: note() } } else { Rights::Unknown { why: refusal::RIGHTS_UNKNOWN, note: note() } };
            assert_eq!(read_by(auth, Some(GROUPED), None).unwrap(), grouped, "{auth:?}");
        }
        let read = |says, error| read_by(DbAuth::EntraCli, says, error);
        assert!(matches!(Answer::default().read(DbAuth::Sql), Ok(Rights::Unknown { why: refusal::RIGHTS_UNANSWERED, .. })));
        for n in ENDS {
            let e = read(Some(UNANSWERED), Some(n)).unwrap_err();
            assert!(ends(&e) && e.code == Some(ErrorCode::Number(n)), "{e:?}");
        }
        assert!(!ends(&DbError::new(Stage::Query, "denied").with_number(229)));
    }

    /// The errors that keep a database out of the check are not those that end it, nor those of a
    /// database that opens by itself.
    #[test]
    fn a_database_that_opens_by_itself_is_not_left_out() {
        let shut: Vec<i64> = SHUT.split(", ").map(|n| n.parse().unwrap()).collect();
        for n in ENDS.into_iter().chain([921, 922, 924, 941, 952, 955, 956, 982, 983, 988]) {
            assert!(!shut.contains(&n), "{n}");
        }
        assert!(shut.contains(&954) && shut.is_sorted());
    }
}
