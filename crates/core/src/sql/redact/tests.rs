use super::*;
use Dialect::*;

fn r(d: Dialect, sql: &str) -> String {
    redact(d, sql).text
}

/// The error of a run of `sql` for the history, which `kept` is the masked text of.
fn mask_error(error: &str, d: Dialect, sql: &str, kept: &str) -> String {
    let redacted = redact(d, sql);
    assert_eq!(redacted.text, kept);
    redacted.mask_error(error)
}

#[test]
fn quoted_parts_are_masked() {
    assert_eq!(mask_quoted("near 'pw' at line 1"), "near '***' at line 1");
    assert_eq!(mask_quoted("a 'b' c 'd"), "a '***'");
    assert_eq!(mask_quoted("syntax error at or near \"$$pw$$\""), "syntax error at or near '***'");
    assert_eq!(mask_quoted("no quotes"), "no quotes");
}

#[test]
fn errors_of_statements_with_secrets_keep_no_secret() {
    // MySQL's 1064 repeats the statement with its own quotes.
    let sql = "ALTER USER bob IDENTIFIED BY 'S3cret' oops";
    let kept = "ALTER USER bob IDENTIFIED BY '***' oops";
    let error = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server \
                 version for the right syntax to use near 'IDENTIFIED BY 'S3cret' oops' at line 1 (error 1064)";
    let masked = mask_error(error, Dialect::Mysql, sql, kept);
    assert_eq!(
        masked,
        "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server \
         version for the right syntax to use near '***' at line 1 (error 1064)"
    );

    // A value of the statement outside any quotes, after a quoted name.
    let sql = "INSERT INTO users (name, password) VALUES ('bob', E'hunt''er2')";
    let kept = "INSERT INTO users (name, password) VALUES ('***', '***')";
    let error = "new row for relation \"users\" violates check constraint \"pw\"\n\
                 Detail: Failing row contains (1, bob, hunt'er2).";
    let masked = mask_error(error, Dialect::Postgres, sql, kept);
    assert!(!masked.contains("hunt") && !masked.contains("bob"), "{masked}");
    assert!(masked.starts_with("new row for relation '***'\nDetail: Failing row contains (1, ***, ***)."), "{masked}");

    // A dollar-quoted literal, its contents echoed bare.
    let sql = "ALTER ROLE x PASSWORD $pw$hunter2$pw$ VALID UNTIL 'never'";
    let kept = "ALTER ROLE x PASSWORD '***' VALID UNTIL 'never'";
    assert_eq!(mask_error("bad password hunter2", Dialect::Postgres, sql, kept), "bad password ***");

    // An unterminated literal: everything after its quote goes.
    let sql = "PRAGMA key = 'hunter2";
    let kept = "PRAGMA key = '***'";
    assert_eq!(mask_error("unrecognized token: \"'hunter2\"", Dialect::Sqlite, sql, kept), "unrecognized token: '***'");
}

/// What the masking took out comes from the masking itself, not from comparing the two texts:
/// a secret the text also holds where it is not masked is masked in the error too, and so is
/// what the masking took out of a prepared statement's text.
#[test]
fn errors_lose_every_value_the_masking_took_out() {
    let red = redact(Mssql, "CREATE LOGIN x WITH PASSWORD = 'Secr3t'; SELECT 'Secr3t' AS echo");
    assert!(red.changed());
    assert_eq!(red.mask_error("bad password Secr3t"), "bad password ***");
    let red = redact(Mysql, "PREPARE s FROM 'SELECT AES_DECRYPT(enc, \\'k3y-material\\') FROM t'");
    assert_eq!(red.text, "PREPARE s FROM '***'");
    assert_eq!(red.mask_error("key k3y-material is too short"), "key *** is too short");
    // Without a secret the error stays as it is, quotes and all.
    let red = redact(Postgres, "SELECT 'x' FROM missing");
    assert!(!red.changed());
    assert_eq!(red.mask_error("relation \"missing\" does not exist"), "relation \"missing\" does not exist");
}

#[test]
fn postgres() {
    assert_eq!(r(Postgres, "ALTER USER bob PASSWORD 's3cret'"), "ALTER USER bob PASSWORD '***'");
    assert_eq!(
        r(Postgres, "CREATE ROLE app LOGIN ENCRYPTED PASSWORD E'it''s' VALID UNTIL '2030-01-01'"),
        "CREATE ROLE app LOGIN ENCRYPTED PASSWORD '***' VALID UNTIL '2030-01-01'"
    );
    assert_eq!(r(Postgres, "alter role x with password $$p;w$$; select 'keep'"), "alter role x with password '***'; select 'keep'");
    assert_eq!(r(Postgres, "ALTER ROLE x PASSWORD NULL"), "ALTER ROLE x PASSWORD NULL");
    assert_eq!(r(Postgres, "SELECT dblink_connect('host=db user=u password=hunter2'), 'plain'"), "SELECT dblink_connect('***'), 'plain'");
    assert_eq!(
        r(Postgres, "CREATE USER MAPPING FOR bob SERVER s OPTIONS (user 'bob', password 'pw')"),
        "CREATE USER MAPPING FOR bob SERVER s OPTIONS (user 'bob', password '***')"
    );
}

#[test]
fn mssql() {
    assert_eq!(
        r(Mssql, "CREATE LOGIN bob WITH PASSWORD = N'P@ss;word', CHECK_POLICY = OFF\nGO\nSELECT 'x'"),
        "CREATE LOGIN bob WITH PASSWORD = '***', CHECK_POLICY = OFF\nGO\nSELECT 'x'"
    );
    assert_eq!(r(Mssql, "ALTER LOGIN bob WITH PASSWORD = 'new' OLD_PASSWORD = 'old'"), "ALTER LOGIN bob WITH PASSWORD = '***' OLD_PASSWORD = '***'");
    assert_eq!(r(Mssql, "CREATE LOGIN h WITH PASSWORD = 0x0200AB HASHED"), "CREATE LOGIN h WITH PASSWORD = *** HASHED");
    assert_eq!(r(Mssql, "CREATE CREDENTIAL c WITH IDENTITY = 'me', SECRET = 'tok'"), "CREATE CREDENTIAL c WITH IDENTITY = 'me', SECRET = '***'");
    assert_eq!(r(Mssql, "CREATE MASTER KEY ENCRYPTION BY PASSWORD = 'k'"), "CREATE MASTER KEY ENCRYPTION BY PASSWORD = '***'");
    assert_eq!(r(Mssql, "SELECT * FROM OPENROWSET('SQLNCLI', 'Server=s;Uid=u;Pwd=p;', 'SELECT 1')"), "SELECT * FROM OPENROWSET('SQLNCLI', '***', 'SELECT 1')");
}

#[test]
fn mysql() {
    assert_eq!(r(Mysql, "CREATE USER 'bob'@'%' IDENTIFIED BY 'pw'"), "CREATE USER 'bob'@'%' IDENTIFIED BY '***'");
    assert_eq!(r(Mysql, "ALTER USER bob IDENTIFIED WITH 'mysql_native_password' BY \"pw\""), "ALTER USER bob IDENTIFIED WITH 'mysql_native_password' BY '***'");
    assert_eq!(r(Mysql, "SET PASSWORD = 'pw'"), "SET PASSWORD = '***'");
    assert_eq!(r(Mysql, "SET PASSWORD FOR 'bob'@'localhost' = PASSWORD('pw')"), "SET PASSWORD FOR 'bob'@'localhost' = PASSWORD('***')");
    assert_eq!(
        r(Mysql, "CHANGE REPLICATION SOURCE TO SOURCE_USER = 'r', SOURCE_PASSWORD = 'pw'"),
        "CHANGE REPLICATION SOURCE TO SOURCE_USER = 'r', SOURCE_PASSWORD = '***'"
    );
    // DELIMITER and comments are the lexer's: only the password goes.
    assert_eq!(
        r(Mysql, "DELIMITER //\n-- PASSWORD 'not a secret'\nCREATE USER u IDENTIFIED BY 'pw'//"),
        "DELIMITER //\n-- PASSWORD 'not a secret'\nCREATE USER u IDENTIFIED BY '***'//"
    );
}

#[test]
fn sqlite() {
    assert_eq!(r(Sqlite, "PRAGMA key = 'k'; SELECT 'a'"), "PRAGMA key = '***'; SELECT 'a'");
    assert_eq!(r(Sqlite, "ATTACH 'f.db' AS f KEY 'k'"), "ATTACH 'f.db' AS f KEY '***'");
    // A key column elsewhere is not a secret.
    assert_eq!(r(Sqlite, "SELECT key FROM t WHERE key = 'a'"), "SELECT key FROM t WHERE key = 'a'");
}

/// The forms that reached the history unmasked before.
#[test]
fn secrets_in_less_common_places() {
    assert_eq!(r(Mysql, "ALTER USER bob IDENTIFIED BY 'new' REPLACE 'old'"), "ALTER USER bob IDENTIFIED BY '***' REPLACE '***'");
    assert_eq!(r(Mssql, "EXEC sp_password NULL, 'new', 'sa'"), "EXEC sp_password NULL, '***', '***'");
    assert_eq!(r(Mssql, "EXEC master..sp_addlogin 'bob', 'pw'"), "EXEC master..sp_addlogin '***', '***'");
    assert_eq!(r(Mssql, "EXEC sp_setapprole 'role', 'pw'; SELECT 'keep'"), "EXEC sp_setapprole '***', '***'; SELECT 'keep'");
    // Quoted names call the same procedures.
    assert_eq!(r(Mssql, "EXEC [sys].[sp_addlogin] 'bob', 'pw'"), "EXEC [sys].[sp_addlogin] '***', '***'");
    assert_eq!(r(Mssql, "EXEC \"sp_password\" NULL, 'new', 'sa'"), "EXEC \"sp_password\" NULL, '***', '***'");
    assert_eq!(r(Mssql, "EXEC [master].[sys].[SP_ADDLOGIN] N'bob', N'pw'"), "EXEC [master].[sys].[SP_ADDLOGIN] '***', '***'");
    assert_eq!(r(Mssql, "EXEC [sp_who] 'keep'"), "EXEC [sp_who] 'keep'");
    assert_eq!(
        r(Mssql, "DECLARE @x int; EXEC sp_addlinkedsrvlogin @rmtsrvname = 'srv', @rmtpassword = 'pw'"),
        "DECLARE @x int; EXEC sp_addlinkedsrvlogin @rmtsrvname = '***', @rmtpassword = '***'"
    );
    assert_eq!(r(Mssql, "EXEC dbo.connect @user = 'u', @passwd = N'pw'"), "EXEC dbo.connect @user = 'u', @passwd = '***'");
    assert_eq!(r(Mssql, "BACKUP DATABASE d TO DISK = 'x.bak' WITH MEDIAPASSWORD = 'pw'"), "BACKUP DATABASE d TO DISK = 'x.bak' WITH MEDIAPASSWORD = '***'");
    assert_eq!(
        r(Mssql, "SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'pw', 'SELECT 1')"),
        "SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'***', 'SELECT 1')"
    );
    assert_eq!(
        r(Postgres, "SELECT dblink_connect('postgresql://bob:pw@db/x'), 'http://example.com:80/'"),
        "SELECT dblink_connect('***'), 'http://example.com:80/'"
    );
    assert_eq!(
        r(Postgres, "CREATE SUBSCRIPTION s CONNECTION 'postgres://rep:pw@primary/db' PUBLICATION p"),
        "CREATE SUBSCRIPTION s CONNECTION '***' PUBLICATION p"
    );
    assert_eq!(
        r(Mysql, "CREATE TABLE f (id int) ENGINE=FEDERATED CONNECTION='mysql://u:pw@h:3306/db/t'"),
        "CREATE TABLE f (id int) ENGINE=FEDERATED CONNECTION='***'"
    );
    // MySQL runs the content of executable comments, and mysqldump writes users there.
    assert_eq!(r(Mysql, "/*!80000 CREATE USER u IDENTIFIED BY 'hunter2' */; SELECT 'keep'"), "/*!80000 CREATE USER u IDENTIFIED BY '***' */; SELECT 'keep'");
    // The controls still work.
    assert_eq!(r(Mssql, "ALTER LOGIN bob WITH PASSWORD = N'n3w'"), "ALTER LOGIN bob WITH PASSWORD = '***'");
    assert_eq!(r(Postgres, "CREATE USER u PASSWORD 'x'"), "CREATE USER u PASSWORD '***'");
    assert_eq!(r(Mysql, "SET PASSWORD = 'x'"), "SET PASSWORD = '***'");
}

/// B16: the passphrase or key of an encryption function, which takes it by position.
#[test]
fn encryption_function_arguments() {
    assert_eq!(
        r(Mssql, "SELECT DECRYPTBYPASSPHRASE('pass phrase', enc) FROM t WHERE n = 'keep'"),
        "SELECT DECRYPTBYPASSPHRASE('***', enc) FROM t WHERE n = 'keep'"
    );
    assert_eq!(r(Mssql, "SELECT EncryptByPassPhrase(N'pp', N'data')"), "SELECT EncryptByPassPhrase('***', '***')");
    assert_eq!(r(Mssql, "SELECT DECRYPTBYKEYAUTOCERT(CERT_ID('c'), N'cert pw', enc) FROM t"), "SELECT DECRYPTBYKEYAUTOCERT(CERT_ID('***'), '***', enc) FROM t");
    assert_eq!(r(Postgres, "SELECT pgp_sym_decrypt(enc, 'pw') FROM t"), "SELECT pgp_sym_decrypt(enc, '***') FROM t");
    assert_eq!(
        r(Postgres, "SELECT public.\"pgp_pub_decrypt\"(enc, dearmor(k), 'pw'), 'keep' FROM t"),
        "SELECT public.\"pgp_pub_decrypt\"(enc, dearmor(k), '***'), 'keep' FROM t"
    );
    assert_eq!(r(Postgres, "SELECT encrypt('data', 'key', 'aes')"), "SELECT encrypt('***', '***', '***')");
    assert_eq!(r(Postgres, "SELECT crypt('pw', gen_salt('bf'))"), "SELECT crypt('***', gen_salt('***'))");
    assert_eq!(r(Mysql, "SELECT AES_DECRYPT(enc, '…') FROM t"), "SELECT AES_DECRYPT(enc, '***') FROM t");
    assert_eq!(r(Mysql, "SELECT AES_ENCRYPT('x', UNHEX(SHA2('pw', 256))), 'keep'"), "SELECT AES_ENCRYPT('***', UNHEX(SHA2('***', ***))), 'keep'");
    assert_eq!(r(Mysql, "SELECT aes_decrypt(enc, 0x6b6579) FROM t"), "SELECT aes_decrypt(enc, ***) FROM t");
    // Elsewhere `decode` is a text encoding, and its literals are no secret.
    assert_eq!(r(Postgres, "SELECT decode('aGk=', 'base64')"), "SELECT decode('aGk=', 'base64')");
}

/// R1: the functions and options the review found, and a secret that reaches its function
/// through a variable.
#[test]
fn secrets_the_fix_review_found() {
    assert_eq!(
        r(Mssql, "SELECT name FROM sys.sql_logins WHERE PWDCOMPARE('pw', password_hash) = 1"),
        "SELECT name FROM sys.sql_logins WHERE PWDCOMPARE('***', password_hash) = 1"
    );
    assert_eq!(r(Mssql, "SELECT PWDENCRYPT(N'pw'), 'keep'"), "SELECT PWDENCRYPT('***'), 'keep'");
    assert_eq!(
        r(Mssql, "CREATE SYMMETRIC KEY k WITH KEY_SOURCE = 'ks', IDENTITY_VALUE = 'iv', ALGORITHM = AES_256 ENCRYPTION BY CERTIFICATE c"),
        "CREATE SYMMETRIC KEY k WITH KEY_SOURCE = '***', IDENTITY_VALUE = '***', ALGORITHM = AES_256 ENCRYPTION BY CERTIFICATE c"
    );
    assert_eq!(
        r(Mssql, "DECLARE @pp nvarchar(100) = N'pass phrase'; SELECT DECRYPTBYPASSPHRASE(@pp, enc), 'keep' FROM t"),
        "DECLARE @pp nvarchar(100) = '***'; SELECT DECRYPTBYPASSPHRASE(@pp, enc), 'keep' FROM t"
    );
    // Without `;`, in another order, with another case, and with other variables around.
    assert_eq!(
        r(
            Mssql,
            "DECLARE @n int = 1, @PP AS varchar(max)\nSELECT DecryptByPassPhrase(@pp, enc) FROM t WHERE n = 'keep'\nSET @pp = 'pass' + 'phrase'\nSET @n = 2"
        ),
        "DECLARE @n int = 1, @PP AS varchar(max)\nSELECT DecryptByPassPhrase(@pp, enc) FROM t WHERE n = 'keep'\nSET @pp = '***' + '***'\nSET @n = 2"
    );
    assert_eq!(r(Mssql, "SELECT @pp = N'pw'; SELECT PWDCOMPARE(@pp, h) FROM l"), "SELECT @pp = '***'; SELECT PWDCOMPARE(@pp, h) FROM l");
    assert_eq!(r(Mysql, "SET @k = 'key'; SELECT AES_DECRYPT(enc, @k) FROM t"), "SET @k = '***'; SELECT AES_DECRYPT(enc, @k) FROM t");
    assert_eq!(
        r(Mysql, "SET @k := 'key', @n = 'keep'; SELECT AES_DECRYPT(enc, UNHEX(SHA2(@k, 256))) FROM t"),
        "SET @k := '***', @n = 'keep'; SELECT AES_DECRYPT(enc, UNHEX(SHA2(@k, ***))) FROM t"
    );
    assert_eq!(r(Mysql, "SELECT 'key' INTO @k; SELECT AES_DECRYPT(enc, @k)"), "SELECT '***' INTO @k; SELECT AES_DECRYPT(enc, @k)");
    // A variable built from another one: both literals are the key.
    assert_eq!(
        r(Mysql, "SET @base = 'a'; SET @k = CONCAT(@base, 'b'); SELECT AES_DECRYPT(enc, @k)"),
        "SET @base = '***'; SET @k = CONCAT(@base, '***'); SELECT AES_DECRYPT(enc, @k)"
    );
    assert_eq!(
        r(Mysql, "SET @priv = '-----BEGIN PRIVATE KEY-----'; SELECT asymmetric_decrypt('RSA', enc, @priv)"),
        "SET @priv = '***'; SELECT asymmetric_decrypt('***', enc, @priv)"
    );
    for pragma in ["hexkey", "textkey", "hexrekey", "textrekey", "HEXKEY"] {
        assert_eq!(r(Sqlite, &format!("PRAGMA {pragma} = '2DD29CA8'")), format!("PRAGMA {pragma} = '***'"));
    }
    assert_eq!(r(Sqlite, "PRAGMA key = \"x'2DD29CA8'\""), "PRAGMA key = ***");
    // A password procedure or a password parameter that takes a variable.
    assert_eq!(r(Mssql, "DECLARE @pw sysname = N'pw'; EXEC sp_addlogin @login, @pw"), "DECLARE @pw sysname = '***'; EXEC sp_addlogin @login, @pw");
    assert_eq!(r(Mssql, "SET @pw = 'pw'\nEXEC dbo.connect @passwd = @pw"), "SET @pw = '***'\nEXEC dbo.connect @passwd = @pw");
    // A variable that no secret function takes keeps its value.
    assert_eq!(r(Mysql, "SET @n = 'keep'; SELECT @n, AES_DECRYPT(enc, @k)"), "SET @n = 'keep'; SELECT @n, AES_DECRYPT(enc, @k)");
    assert_eq!(r(Mssql, "DECLARE @n nvarchar(9) = N'keep'; SELECT @n"), "DECLARE @n nvarchar(9) = N'keep'; SELECT @n");
}

/// R1: a secret that reaches its function through a prepared statement's parameters, or
/// through a PostgreSQL setting read with `current_setting`.
#[test]
fn secrets_through_prepared_statements_and_settings() {
    let cases: &[(Dialect, &str, &str)] = &[
        (
            Mysql,
            "SET @k = 'key'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t'; EXECUTE s USING @k;",
            "SET @k = '***'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t'; EXECUTE s USING @k;",
        ),
        // The statement's text in a variable, other names and case.
        (
            Mysql,
            "SET @q = 'SELECT AES_ENCRYPT(?, ?)';\nSET @d = 'data', @K = 'key';\nprepare S from @q;\nexecute s using @d, @k;",
            "SET @q = 'SELECT AES_ENCRYPT(?, ?)';\nSET @d = '***', @K = '***';\nprepare S from @q;\nexecute s using @d, @k;",
        ),
        (
            Mysql,
            "SET @pw = 'hunter2'; PREPARE c FROM 'CREATE USER u IDENTIFIED BY ?'; EXECUTE c USING @pw",
            "SET @pw = '***'; PREPARE c FROM 'CREATE USER u IDENTIFIED BY ?'; EXECUTE c USING @pw",
        ),
        // A secret written into the statement's text itself.
        (Mysql, "PREPARE s FROM 'SELECT AES_DECRYPT(enc, ''key'')'; EXECUTE s", "PREPARE s FROM '***'; EXECUTE s"),
        (Mysql, "SET @q = \"SELECT AES_DECRYPT(enc, 'key')\"; PREPARE s FROM @q", "SET @q = '***'; PREPARE s FROM @q"),
        // The statement's text reads a variable itself.
        (
            Mysql,
            "SET @k = 'key'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, @k) FROM t'; EXECUTE s",
            "SET @k = '***'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, @k) FROM t'; EXECUTE s",
        ),
        // MariaDB runs a text at once.
        (
            Mysql,
            "SET @k = 'key'; EXECUTE IMMEDIATE 'SELECT AES_DECRYPT(enc, ?)' USING @k",
            "SET @k = '***'; EXECUTE IMMEDIATE 'SELECT AES_DECRYPT(enc, ?)' USING @k",
        ),
        (
            Postgres,
            "SET my.key = 'secret'; SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t",
            "SET my.key = '***'; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
        (
            Postgres,
            "SELECT set_config('app.pw', 'sec' || 'ret', false);\nSELECT crypt(current_setting('APP.PW'), salt) FROM u;\nSET LOCAL app.pw TO 'other'",
            "SELECT set_config('app.pw', '***' || '***', false);\nSELECT crypt(current_setting('***'), salt) FROM u;\nSET LOCAL app.pw TO '***'",
        ),
        // The setting's name dollar-quoted, where it is read and where it is set.
        (
            Postgres,
            "SET my.key = 'secret'; SELECT pgp_sym_decrypt(enc, current_setting($$my.key$$)) FROM t",
            "SET my.key = '***'; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
        (
            Postgres,
            "SELECT set_config($k$app.pw$k$, 'secret', false);\nSELECT crypt(current_setting('app.pw'), salt) FROM u",
            "SELECT set_config($k$app.pw$k$, '***', false);\nSELECT crypt(current_setting('***'), salt) FROM u",
        ),
        (
            Postgres,
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, $1) FROM t; EXECUTE p('pw')",
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, $1) FROM t; EXECUTE p('***')",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
    // What no secret function takes keeps its value.
    for (d, sql) in [
        (Mysql, "SET @n = 'keep'; PREPARE s FROM 'SELECT * FROM t WHERE n = ?'; EXECUTE s USING @n"),
        (Mysql, "SET @q = 'SELECT ?'; PREPARE s FROM @q; SET @n = 'keep'; EXECUTE s USING @n"),
        (Postgres, "SET my.other = 'keep'; SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t"),
        (Postgres, "PREPARE p(text) AS SELECT * FROM t WHERE n = $1; EXECUTE p('keep')"),
    ] {
        let got = r(d, sql);
        assert!(got.contains("'keep'"), "{d:?}: {got}");
    }
}

/// R1: an execute's argument is masked only when the prepared text puts its parameter where a
/// secret goes. Where the text cannot tell (a parameter compared with a column the secret
/// function takes, or read through a subquery's column) or cannot be read whole (built from
/// pieces), the argument is masked as before.
#[test]
fn only_the_parameters_in_secret_places_are_masked() {
    let cases: &[(Dialect, &str, &str)] = &[
        // The key is masked; the id, compared with a column, and the row count are not.
        (
            Mysql,
            "SET @k = 'key', @id = 'keep'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t WHERE id = ? LIMIT ?'; EXECUTE s USING @k, @id, @n",
            "SET @k = '***', @id = 'keep'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t WHERE id = ? LIMIT ?'; EXECUTE s USING @k, @id, @n",
        ),
        // The key second, the text in a variable.
        (
            Mysql,
            "SET @q = 'SELECT * FROM t WHERE name = ? AND PWDCOMPARE(?, h) = 1';\nSET @n = 'keep', @p = 'pw';\nPREPARE s FROM @q;\nEXECUTE s USING @n, @p",
            "SET @q = 'SELECT * FROM t WHERE name = ? AND PWDCOMPARE(?, h) = 1';\nSET @n = 'keep', @p = '***';\nPREPARE s FROM @q;\nEXECUTE s USING @n, @p",
        ),
        (
            Mysql,
            "SET @k = 'key', @c = 'keep'; EXECUTE IMMEDIATE 'SELECT AES_DECRYPT(enc, ?) FROM t WHERE c NOT IN (?, 1)' USING @k, @c",
            "SET @k = '***', @c = 'keep'; EXECUTE IMMEDIATE 'SELECT AES_DECRYPT(enc, ?) FROM t WHERE c NOT IN (?, 1)' USING @k, @c",
        ),
        // MariaDB takes literals as arguments too.
        (
            Mysql,
            "EXECUTE IMMEDIATE 'SELECT AES_ENCRYPT(?, ?) FROM t WHERE n LIKE ?' USING 'data', 'key', 'keep%'",
            "EXECUTE IMMEDIATE 'SELECT AES_ENCRYPT(?, ?) FROM t WHERE n LIKE ?' USING '***', '***', 'keep%'",
        ),
        (
            Mysql,
            "SET @pw = 'pw', @old = 'old', @u = 'keep'; PREPARE c FROM 'ALTER USER u IDENTIFIED BY ? REPLACE ?'; EXECUTE c USING @pw, @old",
            "SET @pw = '***', @old = '***', @u = 'keep'; PREPARE c FROM 'ALTER USER u IDENTIFIED BY ? REPLACE ?'; EXECUTE c USING @pw, @old",
        ),
        (
            Postgres,
            "PREPARE p(int, text, int) AS SELECT pgp_sym_decrypt(enc, $2) FROM t WHERE id = $1 OFFSET $3; EXECUTE p(42, 'pw', 10)",
            "PREPARE p(int, text, int) AS SELECT pgp_sym_decrypt(enc, $2) FROM t WHERE id = $1 OFFSET $3; EXECUTE p(42, '***', 10)",
        ),
        // Arguments that are expressions are counted at their commas.
        (
            Postgres,
            "PREPARE p AS SELECT crypt($2, salt) FROM u WHERE name ILIKE $1; EXECUTE p(lower('Keep'), concat('p', 'w'))",
            "PREPARE p AS SELECT crypt($2, salt) FROM u WHERE name ILIKE $1; EXECUTE p(lower('Keep'), concat('***', '***'))",
        ),
        // On the safe side: compared with the column the function takes, or reaching it through
        // a subquery's column.
        (
            Mysql,
            "SET @k = 'key'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, k) FROM t WHERE k = ?'; EXECUTE s USING @k",
            "SET @k = '***'; PREPARE s FROM 'SELECT AES_DECRYPT(enc, k) FROM t WHERE k = ?'; EXECUTE s USING @k",
        ),
        (
            Postgres,
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, s.k) FROM t, (SELECT $1 AS k) s; EXECUTE p('pw')",
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, s.k) FROM t, (SELECT $1 AS k) s; EXECUTE p('***')",
        ),
        (
            Postgres,
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, k) FROM t WHERE lower(k) = $1; EXECUTE p('pw')",
            "PREPARE p(text) AS SELECT pgp_sym_decrypt(enc, k) FROM t WHERE lower(k) = $1; EXECUTE p('***')",
        ),
        // A text built from pieces cannot be read whole: every argument stays masked.
        (
            Mysql,
            "SET @q = CONCAT('SELECT AES_DECRYPT(enc, ', '?) FROM t WHERE id = ?'); PREPARE s FROM @q; SET @k = 'key', @id = 'id'; EXECUTE s USING @k, @id",
            "SET @q = CONCAT('SELECT AES_DECRYPT(enc, ', '?) FROM t WHERE id = ?'); PREPARE s FROM @q; SET @k = '***', @id = '***'; EXECUTE s USING @k, @id",
        ),
        // A form not known here: every parameter may be the secret.
        (
            Mysql,
            "SET @a = 'a', @b = 'b'; PREPARE s FROM 'SELECT password FROM u WHERE a = ? AND b = ?'; EXECUTE s USING @a, @b",
            "SET @a = '***', @b = '***'; PREPARE s FROM 'SELECT password FROM u WHERE a = ? AND b = ?'; EXECUTE s USING @a, @b",
        ),
        // Newly masked: a parameter that sets a setting a secret function then reads.
        (
            Postgres,
            "PREPARE p(text) AS SELECT set_config('my.key', $1, false); EXECUTE p('pw'); SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t",
            "PREPARE p(text) AS SELECT set_config('my.key', $1, false); EXECUTE p('***'); SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
}

/// R1: a PostgreSQL setting that a statement reads where a secret function can take it through
/// a column (a CTE's, a subquery's) is traced too, and what the text sets it to is masked. A
/// setting read by a statement without a secret function keeps its value.
#[test]
fn settings_that_reach_a_secret_function_through_a_column() {
    let cases: &[(Dialect, &str, &str)] = &[
        (
            Postgres,
            "SET my.key = 'secret'; WITH c AS (SELECT current_setting('my.key') AS k) SELECT pgp_sym_decrypt(enc, c.k) FROM t, c",
            "SET my.key = '***'; WITH c AS (SELECT current_setting('my.key') AS k) SELECT pgp_sym_decrypt(enc, c.k) FROM t, c",
        ),
        (
            Postgres,
            "SELECT set_config('app.pw', 'secret', false);\nSELECT crypt(s.pw, salt) FROM u, (SELECT current_setting('app.pw') AS pw) s",
            "SELECT set_config('app.pw', '***', false);\nSELECT crypt(s.pw, salt) FROM u, (SELECT current_setting('app.pw') AS pw) s",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
    let sql = "SET my.key = 'keep'; SELECT current_setting('my.key'); SELECT pgp_sym_decrypt(enc, 'k') FROM t";
    assert_eq!(r(Postgres, sql), "SET my.key = 'keep'; SELECT current_setting('my.key'); SELECT pgp_sym_decrypt(enc, '***') FROM t");
}

/// Where redaction cut or read a text differently from the other passes before they shared
/// the statement model and the literal decoder.
#[test]
fn statements_and_literals_as_every_pass_reads_them() {
    let cases: &[(Dialect, &str, &str)] = &[
        // A mysql client command line ends at its line break, so the PREPARE after it is a
        // statement of its own and its parameters are found.
        (
            Mysql,
            "USE shop\nPREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t'; SET @k = 'key'; EXECUTE s USING @k",
            "USE shop\nPREPARE s FROM 'SELECT AES_DECRYPT(enc, ?) FROM t'; SET @k = '***'; EXECUTE s USING @k",
        ),
        // SQLite carries out a pragma behind EXPLAIN while it prepares it.
        (Sqlite, "EXPLAIN PRAGMA key = 'k'", "EXPLAIN PRAGMA key = '***'"),
        // A trigger's body is one statement with it: a password keyword anywhere in it masks
        // every literal of the trigger, not only those after the body's last `;`.
        (
            Sqlite,
            "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 'x'; SELECT password FROM u; END; SELECT 'keep'",
            "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT '***'; SELECT password FROM u; END; SELECT 'keep'",
        ),
        // A setting's name in an escape string, read as the server reads it.
        (
            Postgres,
            "SET my.key = 'secret'; SELECT pgp_sym_decrypt(enc, current_setting(E'my\\.key')) FROM t",
            "SET my.key = '***'; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
}

#[test]
fn unknown_forms_mask_every_literal_of_the_statement() {
    assert_eq!(r(Postgres, "SELECT password FROM users WHERE name = 'bob'; SELECT 'other'"), "SELECT password FROM users WHERE name = '***'; SELECT 'other'");
    assert_eq!(r(Mysql, "ALTER USER 'bob'@'%' IDENTIFIED BY RANDOM PASSWORD"), "ALTER USER '***'@'***' IDENTIFIED BY RANDOM PASSWORD");
    // An unterminated literal is still one token, and masked.
    assert_eq!(r(Mssql, "ALTER LOGIN x WITH PASSWORD = 'abc"), "ALTER LOGIN x WITH PASSWORD = '***'");
}

#[test]
fn text_without_secrets_is_unchanged() {
    for (d, sql) in [
        (Postgres, "SELECT 'password' AS label, $1 FROM t -- PASSWORD 'x'"),
        (Mssql, "SELECT [password] FROM t /* IDENTIFIED BY 'x' */"),
        (Mysql, "SELECT `password` FROM t"),
        (Sqlite, "SELECT \"password\" FROM t"),
    ] {
        assert_eq!(r(d, sql), sql);
    }
}

/// B78: SQL written inside a literal that the server runs (a `DO` block, a function body,
/// PL/pgSQL's `EXECUTE`, SQL Server's `EXEC('…')`) is masked as the SQL it holds, its quoting
/// undone and written again, so the history keeps readable SQL without the secret.
#[test]
fn secrets_in_sql_the_server_runs_from_a_literal() {
    let cases: &[(Dialect, &str, &str)] = &[
        (Postgres, "DO $$ BEGIN CREATE ROLE app LOGIN PASSWORD 'hunter2'; END $$", "DO $$ BEGIN CREATE ROLE app LOGIN PASSWORD '***'; END $$"),
        (
            Postgres,
            "DO $do$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'app') THEN CREATE ROLE app LOGIN PASSWORD 'hunter2'; END IF; END $do$;",
            "DO $do$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'app') THEN CREATE ROLE app LOGIN PASSWORD '***'; END IF; END $do$;",
        ),
        (
            Postgres,
            "DO LANGUAGE plpgsql $body$ BEGIN ALTER ROLE app PASSWORD 'hunter2'; END $body$",
            "DO LANGUAGE plpgsql $body$ BEGIN ALTER ROLE app PASSWORD '***'; END $body$",
        ),
        (
            Postgres,
            "CREATE FUNCTION f() RETURNS bytea AS $$ SELECT pgp_sym_decrypt(enc, 'k3y-material') FROM t $$ LANGUAGE sql",
            "CREATE FUNCTION f() RETURNS bytea AS $$ SELECT pgp_sym_decrypt(enc, '***') FROM t $$ LANGUAGE sql",
        ),
        // A body in plain quotes, its quotes doubled again.
        (
            Postgres,
            "CREATE OR REPLACE PROCEDURE p() LANGUAGE sql AS 'SELECT pgp_sym_decrypt(enc, ''k3y'') FROM t'",
            "CREATE OR REPLACE PROCEDURE p() LANGUAGE sql AS 'SELECT pgp_sym_decrypt(enc, ''***'') FROM t'",
        ),
        // The standard body is code to the lexer.
        (
            Postgres,
            "CREATE FUNCTION f() RETURNS bytea LANGUAGE sql BEGIN ATOMIC SELECT pgp_sym_decrypt(enc, 'k3y') FROM t; END",
            "CREATE FUNCTION f() RETURNS bytea LANGUAGE sql BEGIN ATOMIC SELECT pgp_sym_decrypt(enc, '***') FROM t; END",
        ),
        // PL/pgSQL builds a statement and runs it: the template stays, what fills it goes.
        (
            Postgres,
            "DO $$ BEGIN EXECUTE format('CREATE ROLE app LOGIN PASSWORD %L', 'hunter2'); END $$",
            "DO $$ BEGIN EXECUTE format('CREATE ROLE app LOGIN PASSWORD %L', '***'); END $$",
        ),
        // What the body's variables hold, when a secret function takes them or a text run with
        // `EXECUTE` is built from them.
        (
            Postgres,
            "DO $$ DECLARE pw CONSTANT text := 'hunter2'; n int = 1; BEGIN EXECUTE format('CREATE ROLE app LOGIN PASSWORD %L', pw); END $$",
            "DO $$ DECLARE pw CONSTANT text := '***'; n int = 1; BEGIN EXECUTE format('CREATE ROLE app LOGIN PASSWORD %L', pw); END $$",
        ),
        (
            Postgres,
            "CREATE FUNCTION f() RETURNS bytea LANGUAGE plpgsql AS $f$ DECLARE k t.key%TYPE; BEGIN k := 'k3y'; SELECT 'other' INTO STRICT k; RETURN pgp_sym_decrypt(enc, k) FROM t; END $f$",
            "CREATE FUNCTION f() RETURNS bytea LANGUAGE plpgsql AS $f$ DECLARE k t.key%TYPE; BEGIN k := '***'; SELECT '***' INTO STRICT k; RETURN pgp_sym_decrypt(enc, k) FROM t; END $f$",
        ),
        (
            Postgres,
            "SELECT dblink_exec('dbname=x', 'ALTER ROLE app PASSWORD ''hunter2''')",
            "SELECT dblink_exec('dbname=x', 'ALTER ROLE app PASSWORD ''***''')",
        ),
        (Mssql, "EXEC('SELECT DECRYPTBYPASSPHRASE(''pass phrase'', enc) FROM t')", "EXEC('SELECT DECRYPTBYPASSPHRASE(''***'', enc) FROM t')"),
        (
            Mssql,
            "EXECUTE (N'SELECT DECRYPTBYPASSPHRASE(N''pass phrase'', enc) FROM ' + @table)",
            "EXECUTE (N'SELECT DECRYPTBYPASSPHRASE(''***'', enc) FROM ' + @table)",
        ),
        // A text built from pieces around a variable: the variable is the secret.
        (
            Mssql,
            "DECLARE @pp nvarchar(50) = N'pass phrase'\nEXECUTE (N'SELECT DECRYPTBYPASSPHRASE(''' + @pp + N''', enc) FROM t')",
            "DECLARE @pp nvarchar(50) = '***'\nEXECUTE (N'SELECT DECRYPTBYPASSPHRASE(''***''' + @pp + '***')",
        ),
        // The text in a variable, and a literal two quotings deep.
        (
            Mssql,
            "DECLARE @sql nvarchar(max) = N'SELECT DECRYPTBYPASSPHRASE(''pass phrase'', enc) FROM t'; EXEC(@sql)",
            "DECLARE @sql nvarchar(max) = N'SELECT DECRYPTBYPASSPHRASE(''***'', enc) FROM t'; EXEC(@sql)",
        ),
        (
            Mssql,
            "EXEC('EXEC(''SELECT DECRYPTBYPASSPHRASE(N''''pass phrase'''', enc) FROM t'')')",
            "EXEC('EXEC(''SELECT DECRYPTBYPASSPHRASE(''''***'''', enc) FROM t'')')",
        ),
        // A literal with `password =` in it is masked whole, as a connection string is: the
        // masking does not tell the two apart.
        (Mssql, "EXEC('ALTER LOGIN app WITH PASSWORD = ''hunter2''')", "EXEC('***')"),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
    // Text that holds no secret stays as it is.
    for (d, sql) in [
        (Postgres, "DO $$ BEGIN RAISE NOTICE 'keep'; END $$"),
        (Postgres, "CREATE FUNCTION f() RETURNS text AS $$ SELECT 'keep' $$ LANGUAGE sql"),
        (Postgres, "DO $$ BEGIN EXECUTE format('SELECT %L', 'keep'); END $$"),
        (Postgres, "PREPARE p(text) AS SELECT $1; EXECUTE p('keep')"),
        (Mssql, "EXEC('SELECT ''keep''')"),
        (Mssql, "EXEC(N'SELECT * FROM ' + @table + N' WHERE n = ''keep''')"),
    ] {
        assert_eq!(r(d, sql), sql, "{d:?}");
    }
    // An error that quotes the body loses the secret too.
    let red = redact(Postgres, "DO $$ BEGIN CREATE ROLE app LOGIN PASSWORD 'hunter2'; END $$");
    assert_eq!(red.mask_error("role hunter2 failed"), "role *** failed");
}

/// B78: `sp_executesql` runs its statement with the parameters its definition declares. What
/// it passes for a parameter is masked when the statement hands that parameter to a secret
/// function or puts it after a password keyword, by name or by position, as R1 does for
/// prepared statements; a parameter only compared with another column keeps its value.
#[test]
fn secrets_passed_to_sp_executesql() {
    let cases: &[(Dialect, &str, &str)] = &[
        (
            Mssql,
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t', N'@pp nvarchar(100)', @pp = N'pass phrase'",
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t', N'@pp nvarchar(100)', @pp = '***'",
        ),
        (
            Mssql,
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t WHERE id = @id', N'@id int, @pp nvarchar(100)', @id = 7, @pp = N'pass phrase'",
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t WHERE id = @id', N'@id int, @pp nvarchar(100)', @id = 7, @pp = '***'",
        ),
        // By position, qualified, with a return status.
        (
            Mssql,
            "DECLARE @rc int; EXEC @rc = sys.sp_executesql N'SELECT * FROM t WHERE n = @n AND PWDCOMPARE(@p, h) = 1', N'@n sysname, @p decimal(10, 2)', N'keep', N'pw'",
            "DECLARE @rc int; EXEC @rc = sys.sp_executesql N'SELECT * FROM t WHERE n = @n AND PWDCOMPARE(@p, h) = 1', N'@n sysname, @p decimal(10, 2)', N'keep', '***'",
        ),
        // Compared with the column the function takes: on the safe side.
        (
            Mssql,
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(k, enc) FROM t WHERE k = @k', N'@k nvarchar(100)', @k = N'pass phrase'",
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(k, enc) FROM t WHERE k = @k', N'@k nvarchar(100)', @k = '***'",
        ),
        // A password keyword, and a variable passed on. The statement holds `password =`, so it
        // is masked whole, as a connection string would be.
        (
            Mssql,
            "DECLARE @secret sysname = N'hunter2'\nEXEC sp_executesql N'ALTER LOGIN app WITH PASSWORD = @pw', N'@pw sysname', @pw = @secret",
            "DECLARE @secret sysname = '***'\nEXEC sp_executesql '***', N'@pw sysname', @pw = @secret",
        ),
        (
            Mssql,
            "EXEC sp_executesql N'CREATE CREDENTIAL c WITH IDENTITY = ''me'', SECRET = @s', N'@s nvarchar(max), @n int', N'tok3n', 1",
            "EXEC sp_executesql N'CREATE CREDENTIAL c WITH IDENTITY = ''***'', SECRET = @s', N'@s nvarchar(max), @n int', '***', 1",
        ),
        // The statement in a variable.
        (
            Mssql,
            "DECLARE @sql nvarchar(max) = N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t WHERE id = @id'\nEXEC sp_executesql @sql, N'@pp nvarchar(100), @id int', N'pass phrase', 7",
            "DECLARE @sql nvarchar(max) = N'SELECT DECRYPTBYPASSPHRASE(@pp, enc) FROM t WHERE id = @id'\nEXEC sp_executesql @sql, N'@pp nvarchar(100), @id int', '***', 7",
        ),
        // A statement built from pieces cannot be read whole: every argument goes.
        (
            Mssql,
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(' + N'@pp, enc) FROM t WHERE id = @id', N'@pp nvarchar(100), @id int', N'pass phrase', 7",
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(' + '***', N'@pp nvarchar(100), @id int', '***', ***",
        ),
        // A secret written into the statement itself.
        (
            Mssql,
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(N''pass phrase'', enc) FROM t WHERE id = @id', N'@id int', @id = 7",
            "EXEC sp_executesql N'SELECT DECRYPTBYPASSPHRASE(''***'', enc) FROM t WHERE id = @id', N'@id int', @id = 7",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
    let sql = "EXEC sp_executesql N'SELECT * FROM t WHERE n = @n', N'@n sysname', @n = N'keep'";
    assert_eq!(r(Mssql, sql), sql);
}

/// B82: a function named for a password takes one (MySQL's `VALIDATE_PASSWORD_STRENGTH`), and
/// PostgreSQL takes a setting's value as a bare word or a list as well as a literal.
#[test]
fn password_functions_and_settings_given_as_words() {
    let cases: &[(Dialect, &str, &str)] = &[
        (Mysql, "SELECT VALIDATE_PASSWORD_STRENGTH('MyS3cret!'), 'keep'", "SELECT VALIDATE_PASSWORD_STRENGTH('***'), 'keep'"),
        (Postgres, "SELECT check_password_strength('MyS3cret!')", "SELECT check_password_strength('***')"),
        (
            Postgres,
            "SET my.key = hunter2; SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t",
            "SET my.key = ***; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
        (
            Postgres,
            "SET SESSION my.key TO \"hunter2\"; SET LOCAL my.key TO -42; SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t",
            "SET SESSION my.key TO ***; SET LOCAL my.key TO -***; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t",
        ),
        (
            Postgres,
            "SET my.key = hunter2, 'more'; SELECT crypt(current_setting('my.key'), salt) FROM u",
            "SET my.key = ***, '***'; SELECT crypt(current_setting('***'), salt) FROM u",
        ),
        // The setting of a function, followed by its other clauses.
        (
            Postgres,
            "CREATE FUNCTION f() RETURNS bytea SET my.key = hunter2 LANGUAGE sql AS $$ SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t $$",
            "CREATE FUNCTION f() RETURNS bytea SET my.key = *** LANGUAGE sql AS $$ SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t $$",
        ),
    ];
    for (d, sql, want) in cases {
        assert_eq!(r(*d, sql), *want, "{d:?}: {sql}");
    }
    let sql = "SET my.other = keep; SET my.key = DEFAULT; SELECT pgp_sym_decrypt(enc, current_setting('my.key')) FROM t";
    assert_eq!(r(Postgres, sql), "SET my.other = keep; SET my.key = DEFAULT; SELECT pgp_sym_decrypt(enc, current_setting('***')) FROM t");
    // T-SQL `--` ends at a lone CR; PostgreSQL `U&"..."` escapes decode; MySQL `ANSI_QUOTES` calls.
    assert_eq!(r(Mssql, "SELECT 1 --\rALTER LOGIN sa WITH PASSWORD = 'secret'"), "SELECT 1 --\rALTER LOGIN sa WITH PASSWORD = '***'");
    assert_eq!(r(Postgres, "SELECT U&\"\\0070gp_sym_decrypt\"(enc, 'my_secret')"), "SELECT U&\"\\0070gp_sym_decrypt\"(enc, '***')");
    assert_eq!(r(Mysql, "SELECT \"aes_decrypt\"(enc, 'my_secret')"), "SELECT \"aes_decrypt\"(enc, '***')");
}
