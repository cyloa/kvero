//! Whether the login can change anything, for a session that runs an MCP client's SQL
//! ([`Driver::can_write`](crate::driver::Driver::can_write)): the batch that asks the server.
//!
//! A statement of the client's reaches every database the login may open (`other_db.dbo.t`), so
//! the batch asks the server and then each of those databases. It names the permissions that only
//! read and takes every other for one that writes, so one that a later version adds counts as
//! writing until it is known here. At both levels it looks at
//!
//! - the fixed roles, by name;
//! - the rights in effect on the server or the database as a whole (`fn_my_permissions`);
//! - the grants to the login, its users and their roles on anything below that (a table, a
//!   column, a schema, a queue, a user to act as, `xp_cmdshell`), and what they own there;
//! - what the login is kept from seeing. It cannot be asked about, so it counts as writing.
//!
//! The grants are read, rather than `HAS_PERMS_BY_NAME` asked of every object, as that takes
//! about half a second per 5000 tables, waits for every table somebody is altering or filling
//! with `SELECT INTO`, and answers 0, not an error, when that wait times out.
//!
//! The answer is that of the moment it is asked: a right granted between it and the statement
//! after it is missed.

use std::sync::LazyLock;

/// Holds for a permission that does more than read, connect and look at definitions and state.
const WRITES: &str = "permission_name NOT LIKE 'VIEW %' AND permission_name NOT IN ('CONNECT', 'CONNECT SQL', 'CONNECT ANY DATABASE', \
    'CONNECT REPLICATION', 'SELECT', 'SELECT ALL USER SECURABLES', 'REFERENCES', 'SHOWPLAN', 'UNMASK')";

/// The fixed server roles that change something: all but those of SQL Server 2022 that only read
/// or connect (`##MS_…Reader##`, `##MS_DatabaseConnector##`). For a role the server does not know
/// `IS_SRVROLEMEMBER` answers NULL, which counts as no.
const SERVER_ROLES: &[&str] = &[
    "sysadmin", "serveradmin", "securityadmin", "processadmin", "setupadmin", "bulkadmin", "diskadmin", "dbcreator", "##MS_DatabaseManager##",
    "##MS_LoginManager##", "##MS_ServerStateManager##",
];

/// The fixed database roles that change something: all but `db_datareader` and the two denying
/// ones. The last two are those of Azure SQL Database's `master`.
const DATABASE_ROLES: &[&str] =
    &["db_owner", "db_accessadmin", "db_securityadmin", "db_ddladmin", "db_backupoperator", "db_datawriter", "dbmanager", "loginmanager"];

/// Holds where the login may have rights through a group that the grants it sees do not tell of;
/// [`by_effect`] asks then. That is
///
/// - where a group is a user of the database, and the login does not see the grants to it: every
///   user has one, `CONNECT`. Whether a member sees them is not documented;
/// - where the token names no user of the database, or one that is neither SQL Server's own, which
///   is in no group, nor a Windows one, whose groups the token names. What it says of the groups of
///   a Microsoft Entra ID user is not documented.
///
/// What a deny of `VIEW DEFINITION` to such a group hides, and a right on a single column or on
/// one of the rarer kinds of securables, is missed then.
const MAYBE_BY_GROUP: &str = "(EXISTS (SELECT 1 FROM sys.user_token t WHERE t.principal_id > 0 AND t.type LIKE '%GROUP%' \
    AND NOT EXISTS (SELECT 1 FROM sys.database_permissions p WHERE p.class = 0 AND p.grantee_principal_id = t.principal_id)) \
    OR NOT EXISTS (SELECT 1 FROM sys.user_token t WHERE t.principal_id > 0 AND (t.type = 'SQL USER' OR t.type LIKE 'WINDOWS %')))";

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

/// The batch that asks, for a server of `edition` (`SERVERPROPERTY('EngineEdition')`): one row of
/// one column, 0 when the login can change nothing, else 1.
pub fn can_write(edition: Option<i32>) -> &'static str {
    static DATABASE: LazyLock<String> = LazyLock::new(|| batch(&single_database()));
    static MANAGED: LazyLock<String> = LazyLock::new(|| batch(&instance(Reach::Managed)));
    static SERVER: LazyLock<String> = LazyLock::new(|| batch(&instance(Reach::Server)));
    match edition {
        Some(5 | 12) => &DATABASE,
        Some(8) => &MANAGED,
        _ => &SERVER,
    }
}

/// `sql` with a wait of 3 s at most for each lock, so that somebody else's open transaction does
/// not hold the client's run up for as long as it likes. It is set outside the scope `sql` runs
/// in, as entering that can wait too. The wait is without limit again after it; where the batch
/// failed or was cancelled before that, the next one, which comes before anything of the
/// client's, sees to it.
fn batch(sql: &str) -> String {
    format!("SET LOCK_TIMEOUT 3000; EXEC sys.sp_executesql {}; SET LOCK_TIMEOUT -1", literal(&format!("SET NOCOUNT ON; {sql}")))
}

/// Asks a session that reaches its own database only. The logins are in another one there
/// (`master`), and the server's rights come from its fixed roles alone.
fn single_database() -> String {
    format!("DECLARE @yes int; SET @yes = {}; IF @yes = 0 BEGIN {} END; SELECT @yes", yes_if(&on_server()), in_database(Reach::Database))
}

/// Asks a whole server: the server's own rights, then each database, up to the first where the
/// login can write. One that does not answer leaves the answer at yes, or is the batch's error.
/// Left out are:
///
/// - a database the server does not let the login into ([`CLOSED`]): no statement of the client's
///   gets there either. `HAS_DBACCESS` does not serve, as it says no, too, when it waited in vain
///   for a lock;
/// - `tempdb` (2), where every login may make temporary tables, and nothing of what is there
///   outlasts the server's next start.
fn instance(reach: Reach) -> String {
    format!(
        "DECLARE @yes int, @id int = 0, @name sysname, @there nvarchar(300); \
         SET @yes = {}; \
         WHILE @yes = 0 \
         BEGIN \
         SET @name = NULL; \
         SELECT TOP (1) @id = database_id, @name = name FROM sys.databases WHERE database_id > @id AND database_id <> 2 ORDER BY database_id; \
         IF @name IS NULL BREAK; \
         SELECT @yes = 1, @there = QUOTENAME(@name) + N'.sys.sp_executesql'; \
         BEGIN TRY \
         EXEC @there {}, N'@yes int OUTPUT', @yes OUTPUT; \
         END TRY \
         BEGIN CATCH \
         IF ERROR_NUMBER() NOT IN ({CLOSED}) THROW; \
         SET @yes = 0; \
         END CATCH; \
         END; \
         SELECT @yes",
        yes_if(&[on_server(), beside_server(reach)].concat()),
        literal(&in_database(reach))
    )
}

/// The errors that say a database cannot be entered: it is gone (911), the login has no user in
/// it (916), it is being recovered (921, 922), open to its owners or to one session only (923,
/// 924), damaged (926, 945), being restored (927) or offline (942), or it is a copy in an
/// availability group that is not read (976, 978, 983).
const CLOSED: &str = "911, 916, 921, 922, 923, 924, 926, 927, 942, 945, 976, 978, 983";

/// What says that the login can change something on the server as a whole.
fn on_server() -> Vec<String> {
    let mut any: Vec<String> = SERVER_ROLES.iter().map(|r| format!("IS_SRVROLEMEMBER('{r}') = 1")).collect();
    any.push("HAS_PERMS_BY_NAME(NULL, NULL, 'CONTROL SERVER') = 1".into());
    any.push(format!("EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'SERVER') WHERE {WRITES})"));
    any
}

/// Beside [`on_server`], on a whole server: that the login does not see every database, or is
/// denied `VIEW ANY DEFINITION` (itself, so that it does not even see itself, or through a role,
/// where the deny shows); another login it can act as or change, and a server role it can change
/// (not a group, which nobody can act as, and which may answer for a login that is in it); a grant
/// on anything of the server's, or any it may pass on; and an endpoint it owns.
fn beside_server(reach: Reach) -> Vec<String> {
    const MINE: &str = "(SELECT principal_id FROM sys.server_principals WHERE principal_id = SUSER_ID() \
        OR type = 'R' AND IS_SRVROLEMEMBER(name) = 1 OR type IN ('G', 'X') AND IS_MEMBER(name) = 1)";
    let mut any = vec![
        "ISNULL(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW ANY DATABASE'), 0) = 0".into(),
        "(SUSER_ID() IS NOT NULL AND NOT EXISTS (SELECT 1 FROM sys.server_principals WHERE principal_id = SUSER_ID()))".into(),
        format!(
            "EXISTS (SELECT 1 FROM sys.server_permissions WHERE class = 100 AND state = 'D' AND permission_name = 'VIEW ANY DEFINITION' \
             AND grantee_principal_id IN {MINE})"
        ),
        "EXISTS (SELECT 1 FROM sys.server_principals p WHERE p.principal_id <> ISNULL(SUSER_ID(), 0) AND p.type NOT IN ('G', 'X') AND (\
         HAS_PERMS_BY_NAME(QUOTENAME(p.name), CASE p.type WHEN 'R' THEN 'SERVER ROLE' ELSE 'LOGIN' END, 'ALTER') = 1 \
         OR p.type <> 'R' AND HAS_PERMS_BY_NAME(QUOTENAME(p.name), 'LOGIN', 'IMPERSONATE') = 1))"
            .into(),
        format!(
            "EXISTS (SELECT 1 FROM sys.server_permissions WHERE (state = 'W' OR state = 'G' AND class <> 100 AND {WRITES}) \
             AND grantee_principal_id IN {MINE})"
        ),
    ];
    if reach == Reach::Server {
        any.push(format!("EXISTS (SELECT 1 FROM sys.endpoints WHERE principal_id IN {MINE})"));
    }
    any
}

/// Sets `@yes` to whether the login can change something in the current database, or is kept from
/// seeing what it can.
fn in_database(reach: Reach) -> String {
    const MINE: &str = "(SELECT principal_id FROM sys.user_token)";
    let mut any: Vec<String> = DATABASE_ROLES.iter().map(|r| format!("IS_MEMBER('{r}') = 1")).collect();
    // Whoever is here may connect: an answer without that is none.
    any.push("NOT EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'DATABASE') WHERE permission_name = 'CONNECT')".into());
    any.push(format!("EXISTS (SELECT 1 FROM sys.fn_my_permissions(NULL, 'DATABASE') WHERE {WRITES})"));
    // Denied `VIEW DEFINITION` on the database, a user sees no grant to itself, not even its
    // `CONNECT`. On a schema the deny shows, and hides who owns the objects in it.
    any.push(
        "EXISTS (SELECT 1 FROM sys.user_token t WHERE t.principal_id > 0 AND t.type NOT LIKE '%GROUP%' AND t.type NOT LIKE '%ROLE%' \
         AND NOT EXISTS (SELECT 1 FROM sys.database_permissions p WHERE p.class = 0 AND p.grantee_principal_id = t.principal_id))"
            .into(),
    );
    any.push(format!(
        "EXISTS (SELECT 1 FROM sys.database_permissions WHERE class IN (0, 3) AND state = 'D' AND permission_name = 'VIEW DEFINITION' \
         AND grantee_principal_id IN {MINE})"
    ));
    // The grants, a harmless one too when the login may pass it on, but not
    // - `EXECUTE` on a type or an XML schema, which lets a variable or a column be of it;
    // - what the server grants everyone on its own objects (0 is `public`, 2 `guest`);
    // - one that a deny, or `db_denydatawriter`, takes back. An object that is being altered has
    //   no right at all, not even the one granted, which tells the two apart. A deny on a column
    //   takes the right back from the object as a whole, but leaves it on the other columns.
    any.push(format!(
        "EXISTS (SELECT 1 FROM sys.database_permissions g CROSS APPLY (SELECT \
         CASE g.class WHEN 1 THEN 'OBJECT' WHEN 3 THEN 'SCHEMA' END AS class_name, \
         CASE g.class WHEN 1 THEN QUOTENAME(OBJECT_SCHEMA_NAME(g.major_id)) + '.' + QUOTENAME(OBJECT_NAME(g.major_id)) \
         WHEN 3 THEN QUOTENAME(SCHEMA_NAME(g.major_id)) END AS name) t \
         WHERE (g.state = 'W' OR g.state = 'G' AND g.class <> 0 AND {WRITES}) AND g.grantee_principal_id IN {MINE} \
         AND NOT (g.class IN (6, 10) AND g.permission_name = 'EXECUTE') \
         AND NOT (g.class = 1 AND g.grantee_principal_id IN (0, 2) AND (g.major_id < 0 OR ISNULL(OBJECTPROPERTY(g.major_id, 'IsMSShipped'), 0) = 1)) \
         AND NOT (t.name IS NOT NULL AND ISNULL(HAS_PERMS_BY_NAME(t.name, t.class_name, 'ANY'), 0) = 1 AND ISNULL(CASE g.minor_id \
         WHEN 0 THEN HAS_PERMS_BY_NAME(t.name, t.class_name, g.permission_name) \
         ELSE HAS_PERMS_BY_NAME(t.name, t.class_name, g.permission_name, COL_NAME(g.major_id, g.minor_id), 'COLUMN') END, 1) = 0 \
         AND NOT EXISTS (SELECT 1 FROM sys.database_permissions d WHERE d.class = 1 AND d.major_id = g.major_id AND d.minor_id > g.minor_id \
         AND d.state = 'D' AND d.grantee_principal_id IN {MINE})))"
    ));
    // What its principals own. `guest` and the members of a fixed role own the schema of that
    // name, which is empty. The objects are read past the locks of those being made or altered.
    any.push(format!("EXISTS (SELECT 1 FROM sys.schemas s WHERE {OWN_SCHEMA} AND s.principal_id IN {MINE})"));
    any.push(format!("EXISTS (SELECT 1 FROM sys.objects WITH (READUNCOMMITTED) WHERE principal_id IN {MINE})"));
    any.push(format!("EXISTS (SELECT 1 FROM sys.database_principals WHERE owning_principal_id IN {MINE})"));
    any.extend(owned(reach).map(|view| format!("EXISTS (SELECT 1 FROM sys.{view} WHERE principal_id IN {MINE})")));
    format!("SET @yes = {}; IF @yes = 0 AND {MAYBE_BY_GROUP} SET @yes = {}", yes_if(&any), yes_if(&by_effect()))
}

/// What says that the login can change something in the current database, by the rights in effect
/// on each schema, object, user and role it sees; a right on one makes it visible.
fn by_effect() -> Vec<String> {
    // `CONTROL` implies them.
    let rights = |name: &str, class: &str| {
        let all = ["INSERT", "UPDATE", "DELETE", "EXECUTE", "RECEIVE", "ALTER", "TAKE OWNERSHIP"];
        all.map(|r| format!("HAS_PERMS_BY_NAME({name}, '{class}', '{r}') = 1")).join(" OR ")
    };
    vec![
        format!("EXISTS (SELECT 1 FROM sys.schemas s WHERE {OWN_SCHEMA} AND ({}))", rights("QUOTENAME(s.name)", "SCHEMA")),
        // Not constraints and triggers, which have no rights of their own.
        format!(
            "EXISTS (SELECT 1 FROM sys.objects o WHERE o.is_ms_shipped = 0 \
             AND o.type IN ('U', 'V', 'P', 'PC', 'X', 'RF', 'FN', 'IF', 'TF', 'FS', 'FT', 'AF', 'SO', 'SQ', 'SN') AND ({}))",
            rights("QUOTENAME(SCHEMA_NAME(o.schema_id)) + '.' + QUOTENAME(o.name)", "OBJECT")
        ),
        "EXISTS (SELECT 1 FROM sys.database_principals p WHERE p.principal_id <> ISNULL(USER_ID(), 0) AND CASE \
         WHEN p.type = 'R' THEN HAS_PERMS_BY_NAME(QUOTENAME(p.name), 'ROLE', 'ALTER') \
         WHEN p.type IN ('S', 'U', 'E') THEN HAS_PERMS_BY_NAME(QUOTENAME(p.name), 'USER', 'IMPERSONATE') END = 1)"
            .into(),
    ]
}

/// The catalog views of what else in a database has an owner of its own.
fn owned(reach: Reach) -> impl Iterator<Item = &'static str> {
    let everywhere = ["types", "xml_schema_collections", "certificates", "symmetric_keys", "asymmetric_keys", "fulltext_catalogs"];
    let instance = ["assemblies", "routes"].into_iter().filter(move |_| reach != Reach::Database);
    let server = ["services", "service_contracts", "service_message_types", "remote_service_bindings"].into_iter();
    everywhere.into_iter().chain(instance).chain(server.filter(move |_| reach == Reach::Server))
}

/// Holds for a schema `s` other than those of `guest`, the server itself and the fixed roles.
const OWN_SCHEMA: &str = "(s.schema_id = 1 OR s.schema_id BETWEEN 5 AND 16383)";

/// 1 when any of `conditions` holds, else 0.
fn yes_if(conditions: &[String]) -> String {
    format!("CASE WHEN {} THEN 1 ELSE 0 END", conditions.join(" OR "))
}

/// `sql` as a literal for `sp_executesql`, which takes `N'…'` only.
fn literal(sql: &str) -> String {
    format!("N'{}'", sql.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Azure SQL Database, and a SQL database in Fabric, are asked about their own database only:
    /// they do not reach another, and `HAS_PERMS_BY_NAME` knows no logins there. Every other
    /// edition, and one the server did not tell, is asked as a whole server. None is asked for a
    /// catalog view that Microsoft does not document for it.
    #[test]
    fn the_edition_decides_what_is_asked() {
        let of_a_server = ["sys.endpoints", "sys.services", "sys.service_contracts", "sys.service_message_types", "sys.remote_service_bindings"];
        let of_an_instance = ["sys.databases", "sys.server_principals", "sys.server_permissions", "'LOGIN'", "'SERVER ROLE'", "sys.assemblies", "sys.routes"];
        for (editions, instance, server) in
            [(&[Some(5), Some(12)][..], false, false), (&[Some(8)], true, false), (&[None, Some(1), Some(2), Some(3), Some(4), Some(9)], true, true)]
        {
            for edition in editions {
                let sql = can_write(*edition);
                for part in of_an_instance {
                    assert_eq!(sql.contains(part), instance, "{part} for {edition:?}: {sql}");
                }
                for part in of_a_server {
                    assert_eq!(sql.contains(part), server, "{part} for {edition:?}: {sql}");
                }
                assert!(sql.contains("sys.certificates") && !sql.contains("sys.login_token"), "{edition:?}: {sql}");
            }
        }
    }

    /// Each batch names the writing roles, looks at the rights on the server and in a database,
    /// and bounds the wait for a lock.
    #[test]
    fn each_batch_asks_the_server_and_the_database() {
        for sql in [can_write(Some(5)), can_write(Some(8)), can_write(Some(3))] {
            // The texts in it are in a literal, or in a literal in one: their quotes are doubled
            // once or twice.
            let plain = sql.replace("''''", "'").replace("''", "'");
            for role in SERVER_ROLES {
                assert!(plain.contains(&format!("IS_SRVROLEMEMBER('{role}') = 1")), "{role}: {plain}");
            }
            for role in DATABASE_ROLES {
                assert!(plain.contains(&format!("IS_MEMBER('{role}') = 1")), "{role}: {plain}");
            }
            for part in ["'CONTROL SERVER') = 1", "fn_my_permissions(NULL, 'SERVER')", "fn_my_permissions(NULL, 'DATABASE')", "sys.database_permissions"] {
                assert!(plain.contains(part), "{part}: {plain}");
            }
            assert!(!plain.contains("db_datareader") && !plain.contains("Reader##"), "{plain}");
            assert!(sql.starts_with("SET LOCK_TIMEOUT 3000; ") && sql.ends_with("; SET LOCK_TIMEOUT -1"), "{sql}");
        }
    }
}
