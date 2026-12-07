//! The mysql client's own commands in a MySQL text: where they end the statements around them,
//! what of a statement is sent, and what the app does for each command. Each case was compared
//! with `mysql --force -vvv` and the server's general log on MySQL 8.4.

use super::*;
use crate::sql::{ClientCommand, NotSent};

fn sqls(d: Dialect, text: &str) -> Vec<&str> {
    Script::new(d, text).statements().map(|s| &text[s.range()]).collect()
}

/// Where each batch of a MySQL text is, client commands included.
fn runs(text: &str) -> Vec<&str> {
    batches(Dialect::Mysql, text).into_iter().map(|b| &text[b.sql]).collect()
}

/// R9: the mysql client runs a line-start `USE db` without a delimiter at its line break,
/// and `\g` and `\G` end a statement as the delimiter does; a `DELIMITER` line after either
/// is a command. Compared with `mysql < file` on MySQL 8.4.
#[test]
fn mysql_use_lines_and_go_commands_end_statements() {
    let text = "CREATE DATABASE IF NOT EXISTS r9;\nUSE r9\nDELIMITER //\nCREATE PROCEDURE p1() BEGIN SELECT 1 AS one; SELECT 2 AS two; END//\nDELIMITER ;\nSELECT 'after use' AS x\\G\nDELIMITER //\nCREATE PROCEDURE p2() BEGIN SELECT 3 AS three; SELECT 4 AS four; END//\nDELIMITER ;\nSELECT 'g' AS y\\g\nuse r9\nSELECT 'after lower use' AS z;\nSELECT 5 AS five\\g SELECT 6 AS six;\nCALL p1();\n";
    assert_eq!(
        sqls(Dialect::Mysql, text),
        [
            "CREATE DATABASE IF NOT EXISTS r9",
            "USE r9",
            "CREATE PROCEDURE p1() BEGIN SELECT 1 AS one; SELECT 2 AS two; END",
            "SELECT 'after use' AS x",
            "CREATE PROCEDURE p2() BEGIN SELECT 3 AS three; SELECT 4 AS four; END",
            "SELECT 'g' AS y",
            "use r9",
            "SELECT 'after lower use' AS z",
            "SELECT 5 AS five",
            "SELECT 6 AS six",
            "CALL p1()",
        ]
    );
    let at = |w: &str| statement_at(Dialect::Mysql, text, text.find(w).unwrap()).map(|r| &text[r]);
    assert_eq!(at("USE r9"), Some("USE r9"));
    assert_eq!(at("'after lower"), Some("SELECT 'after lower use' AS z"));
    // A `USE` inside a statement, or on a line with the delimiter, is SQL as before.
    assert_eq!(sqls(Dialect::Mysql, "SELECT 1\nuse r9\n;"), ["SELECT 1\nuse r9"]);
    assert_eq!(sqls(Dialect::Mysql, "USE r9; SELECT 1\n;"), ["USE r9", "SELECT 1"]);
    // Only MySQL has these client commands.
    assert_eq!(sqls(Dialect::Postgres, "use r9\nselect 1;"), ["use r9\nselect 1"]);
}

/// R9: the mysql client's other named commands and its backslash commands, at a line start
/// with no statement open, end at the line break as `USE` does, and are batches of their own,
/// not statements. What a command takes as its argument is no SQL: a quote in a file name opens
/// no string. Compared with `mysql < file` on MySQL 8.4.
#[test]
fn mysql_client_commands_end_at_the_line_break() {
    let text = "source /tmp/it's.sql\nDELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nstatus\nSELECT 1;\n\\u shop\nSELECT 2;\nWarnings\n  tee /tmp/out -- all\nSELECT 3;\n\\. x.sql\n\\d //\nSELECT 4//\n\\d ;\nexit\nhelp contents\n\\W\n\\R it's>\nSELECT 5;\n";
    assert_eq!(sqls(Dialect::Mysql, text), ["CREATE PROCEDURE p() BEGIN SELECT 1; END", "SELECT 1", "SELECT 2", "SELECT 3", "SELECT 4", "SELECT 5"]);
    assert_eq!(
        runs(text),
        [
            "source /tmp/it's.sql",
            "CREATE PROCEDURE p() BEGIN SELECT 1; END",
            "status",
            "SELECT 1",
            "\\u shop",
            "SELECT 2",
            "Warnings",
            "tee /tmp/out -- all",
            "SELECT 3",
            "\\. x.sql",
            "SELECT 4",
            "exit",
            "help contents",
            "\\W",
            "\\R it's>",
            "SELECT 5",
        ]
    );
    let at = |w: &str| statement_at(Dialect::Mysql, text, text.find(w).unwrap()).map(|r| &text[r]);
    assert_eq!(at("SELECT 1;\n"), Some("SELECT 1"));
    assert_eq!(at("status"), Some("status"));
    assert_eq!(at("tee"), Some("tee /tmp/out -- all"));
    // A command that takes no argument is SQL when it has one, as it is inside a statement.
    // On a line with the delimiter it is a command only where the delimiter ends it (B90).
    assert_eq!(sqls(Dialect::Mysql, "status x\nSELECT 1;"), ["status x\nSELECT 1"]);
    assert_eq!(sqls(Dialect::Mysql, "SELECT 1\nstatus\n;"), ["SELECT 1\nstatus"]);
    assert_eq!(sqls(Dialect::Mysql, "prompt a;b\nSELECT 1;"), ["b\nSELECT 1"]);
    assert_eq!(sqls(Dialect::Mysql, "SELECT 1; status\nSELECT 2;"), ["SELECT 1", "status\nSELECT 2"]);
    assert_eq!(sqls(Dialect::Postgres, "status\nselect 1;"), ["status\nselect 1"]);
}

/// R9, the rest: the mysql client acts on a backslash command also inside a statement. `\G`
/// ends it, `\c` drops what came before it (also a statement on the lines above), `\d x`
/// sets the delimiter, which the statement then ends with, and a command with an argument
/// takes it through the delimiter, so the statement goes on. In strings and comments they
/// are text. Compared with `mysql --force -vvv` on MySQL 8.4, which sent exactly these.
#[test]
fn mysql_backslash_commands_inside_statements() {
    let text = "SELECT 1 AS a \\G\nSELECT 2 AS b \\c SELECT 3 AS c;\nSELECT 4 AS d\n\\c\nSELECT 5 AS e;\nSELECT 6 AS f \\d //\nSELECT 7 AS g//\n\\d ;\nSELECT 8 AS h \\u mysql; SELECT 9 AS i;\nSELECT 10 AS j; \\d // SELECT 11 AS k//\n\\d ;\nSELECT '\\c' AS p, \"\\c\" AS q, `a\\cb` AS r;\nSELECT 12 /* \\c */ AS s -- \\c\n;\nSELECT 13 AS t \\c\\G\nSELECT 14 AS u;";
    assert_eq!(
        sqls(Dialect::Mysql, text),
        [
            "SELECT 1 AS a",
            "SELECT 3 AS c",
            "SELECT 5 AS e",
            "SELECT 6 AS f \\d //\nSELECT 7 AS g",
            "SELECT 8 AS h \\u mysql; SELECT 9 AS i",
            "SELECT 10 AS j",
            "SELECT 11 AS k",
            "SELECT '\\c' AS p, \"\\c\" AS q, `a\\cb` AS r",
            "SELECT 12 /* \\c */ AS s -- \\c",
            "SELECT 14 AS u",
        ]
    );
    // What `\c` dropped is never sent: Ctrl+Enter on it runs a statement next to it.
    let at = |w: &str| statement_at(Dialect::Mysql, text, text.find(w).unwrap()).map(|r| &text[r]);
    assert_eq!(at("SELECT 2"), Some("SELECT 3 AS c"));
    assert_eq!(at("SELECT 3"), Some("SELECT 3 AS c"));
    assert_eq!(at("SELECT 4"), Some("SELECT 3 AS c"));
    assert_eq!(at("SELECT 7"), Some("SELECT 6 AS f \\d //\nSELECT 7 AS g"));
    assert_eq!(at("SELECT 11"), Some("SELECT 11 AS k"));
    // A command that takes no argument changes nothing of where the statement ends; it is
    // left out of what is sent (`mysql_client_commands_are_not_sent`).
    assert_eq!(sqls(Dialect::Mysql, "SELECT 1 \\W SELECT 2; SELECT 3;"), ["SELECT 1 \\W SELECT 2", "SELECT 3"]);
    assert_eq!(sqls(Dialect::Postgres, "select 1 \\c select 2;"), ["select 1 \\c select 2"]);
}

/// R9: what is sent of each statement is what the mysql client sends: it takes its backslash
/// commands, with their arguments, out of the statement they stand in, and so does the run.
/// Each expected text is what `mysql --force -vvv` on MySQL 8.4 echoed as sent, but that the
/// client also sends the blanks before a statement's first token (`\\W SELECT 1` sends
/// ` SELECT 1`), which no statement here starts with. `\\N` is NULL and `\\z` no command:
/// both stay. In strings and comments a backslash is text.
#[test]
fn mysql_client_commands_are_not_sent() {
    let cases: &[(&str, &[&str])] = &[
        ("SELECT 6 \\d //\nSELECT 7//\n\\d ;\n", &["SELECT 6 \nSELECT 7"]),
        ("SELECT 1 \\u mysql; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1\\u mysql;SELECT 2;", &["SELECT 1SELECT 2"]),
        ("SELECT 1 \\u   mysql   ; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\u mysql\nSELECT 2;", &["SELECT 1 \nSELECT 2"]),
        ("SELECT 1 \\u mysql;\nSELECT 2;", &["SELECT 1 \nSELECT 2"]),
        ("SELECT 1 \\u mysql\\g\nSELECT 2;", &["SELECT 1 \nSELECT 2"]),
        ("SELECT 1 \\. /nonexistent; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\C utf8mb4; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\T /tmp/t.out\n, 2;", &["SELECT 1 \n, 2"]),
        ("SELECT 1 \\R x; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\! echo hi; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\P cat; SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\d // SELECT 2//\n\\d ;\n", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\d ;\nSELECT 2;", &["SELECT 1 \nSELECT 2"]),
        ("SELECT 1 \\d //\nSELECT 2 \\u mysql; SELECT 3//\n\\d ;\nSELECT 4;", &["SELECT 1 \nSELECT 2 \n\nSELECT 4"]),
        ("DELIMITER //\nSELECT 1 \\u mysql; SELECT 2//\n, 3//\nDELIMITER ;\n", &["SELECT 1 \n, 3"]),
        // Without an argument.
        ("SELECT 1 \\p SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\W SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\w SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\s SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\t SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\n SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\# SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\x SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\e SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\W \\p SELECT 2;", &["SELECT 1   SELECT 2"]),
        ("SELECT 1 \\W\\p SELECT 2;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1 \\p\\p SELECT 2\\p;", &["SELECT 1  SELECT 2"]),
        ("SELECT 1\n\\W\nSELECT 2;", &["SELECT 1\n\nSELECT 2"]),
        ("SELECT 1, \x27a\x27 \\p, 3;", &["SELECT 1, \x27a\x27 , 3"]),
        ("SELECT 1 \\e\n;", &["SELECT 1"]),
        ("SELECT 1 \\x;", &["SELECT 1"]),
        ("SELECT 1 \\W\\G", &["SELECT 1"]),
        ("SELECT 7 \\W\nSELECT 8;", &["SELECT 7 \nSELECT 8"]),
        ("\\W SELECT 1;", &["SELECT 1"]),
        ("\\p SELECT 2;", &["SELECT 2"]),
        ("SELECT 0; \\W SELECT 3;", &["SELECT 0", "SELECT 3"]),
        ("  \\W SELECT 4;", &["SELECT 4"]),
        ("/* c */ \\W SELECT 10;", &["/* c */  SELECT 10"]),
        // What the client leaves to the server, and what is text.
        ("SELECT 1 \\N, 2;", &["SELECT 1 \\N, 2"]),
        ("SELECT 1 \\z SELECT 2;", &["SELECT 1 \\z SELECT 2"]),
        ("SELECT 1 -- x \\W\n, 2 /* \\W */ \\W;", &["SELECT 1 -- x \\W\n, 2 /* \\W */"]),
        ("SELECT \x27\\W\x27, `\\u x;`;", &["SELECT \x27\\W\x27, `\\u x;`"]),
    ];
    for (text, want) in cases {
        // The statements; what the commands do is `client_commands_are_carried_out`'s.
        let sent: Vec<String> = batches(Dialect::Mysql, text).iter().filter(|b| b.command.is_none()).map(|b| b.text(text).into_owned()).collect();
        assert_eq!(&sent, want, "{text:?}");
    }
    // Ctrl+Enter sends the same: the commands are found with the whole text in view, so a
    // `\\u` in a `DELIMITER //` block takes its argument through the `//`.
    let text = "DELIMITER //\nSELECT 1 \\u mysql; SELECT 2//\n, 3//\nDELIMITER ;\nSELECT 4 \\W;";
    let at = |w: &str| run_at(Dialect::Mysql, text, text.find(w).unwrap()).pop().map(|b| b.text(text).into_owned());
    assert_eq!(at(", 3").as_deref(), Some("SELECT 1 \n, 3"));
    assert_eq!(at("SELECT 4").as_deref(), Some("SELECT 4"));
    // Another dialect has no such commands.
    assert_eq!(batches(Dialect::Postgres, "select 1 \\W;")[0].text("select 1 \\W;"), "select 1 \\W");
}

/// An error's position in what was sent maps back to the text as written, past what was left
/// out before it.
#[test]
fn positions_in_the_sent_text_map_back() {
    let text = "SELECT 0;\nSELECT 1 \\u db; 2 \\W x";
    let all = batches(Dialect::Mysql, text);
    let b = all.iter().filter(|b| b.command.is_none()).nth(1).expect("the second statement");
    let sent = b.text(text);
    assert_eq!(sent, "SELECT 1  2  x");
    for (i, c) in sent.char_indices().filter(|(_, c)| *c != ' ') {
        assert_eq!(text[b.original(i)..].chars().next(), Some(c), "byte {i} of {sent:?}");
    }
    assert_eq!(b.original(0), 10);
    // An error of the `USE` sent for `\u db` points at the command.
    let using = all.iter().find(|b| b.command.is_some()).expect("the \\u");
    assert_eq!((using.text(text).as_ref(), using.original(4)), ("USE `db`", text.find("\\u").unwrap()));
}

/// What each step of a MySQL run is: the SQL sent, or `# ` and the message for a client
/// command that sends nothing.
fn steps(text: &str) -> Vec<String> {
    let said = |b: &Batch| format!("# {}", b.command.as_ref().and_then(ClientCommand::message).unwrap_or_default());
    batches(Dialect::Mysql, text).iter().map(|b| b.sent(text).map_or_else(|| said(b), |s| s.into_owned())).collect()
}

/// R9, the rest: what the app does for each mysql client command, as a line of its own and
/// inside a statement. `\u db` sends `USE` for the database where the client switches to it,
/// for one inside a statement before that statement (the client acts on it as it reads it:
/// `SELECT 1 \u shop` + `, DATABASE()` sent `SELECT 1 \n, DATABASE()` after `Init DB shop` in the
/// general log). `\q`, `quit` and `exit` end the run, `\q` inside a statement after the statement
/// so far, which the client sends before it stops. Every other command is not sent, and a
/// message says so: those of the client's display and files, `charset`, which would leave the
/// connection in a character set the driver does not read, and `system` and `source`, which
/// run a program or read a file the app never runs or reads because SQL text asks it to.
#[test]
fn client_commands_are_carried_out() {
    let not_sent = |name: &str| format!("# `{name}` is a mysql client command; it was not sent.");
    let text = "\\u shop\nSELECT 1;\nuse other\nSELECT 2 AS c \\u shop\n, DATABASE() AS d;\n\\u `my shop`\nstatus\n\\W\nwarnings\nnowarning\n\\p\n\\x\nprompt foo>\npager cat\nnopager\ntee /tmp/t.out\nnotee\n\\#\nrehash\n\\e\nhelp contents\n\\h\n";
    let mut want = vec![
        "USE `shop`".to_string(),
        "SELECT 1".into(),
        "use other".into(),
        "USE `shop`".into(),
        "SELECT 2 AS c \n, DATABASE() AS d".into(),
        "USE `my shop`".into(),
    ];
    want.extend(
        ["status", "\\W", "warnings", "nowarning", "\\p", "\\x", "prompt", "pager", "nopager", "tee", "notee", "\\#", "rehash", "\\e", "help", "\\h"]
            .map(not_sent),
    );
    assert_eq!(steps(text), want);
    // A charset, a program or a file is not sent either, with what was not done.
    let text = "charset latin1\n\\C latin1\nsystem ls\n\\! ls\nsource /tmp/x.sql\n\\. /tmp/x.sql\nSELECT 3 \\! echo hi\n;";
    assert_eq!(
        steps(text),
        [
            "# `charset` is a mysql client command; it was not sent: the connection stays utf8mb4, which results are read in.",
            "# `\\C` is a mysql client command; it was not sent: the connection stays utf8mb4, which results are read in.",
            "# `system` is a mysql client command; it was not sent, and no program was run.",
            "# `\\!` is a mysql client command; it was not sent, and no program was run.",
            "# `source` is a mysql client command; it was not sent, and no file was read.",
            "# `\\.` is a mysql client command; it was not sent, and no file was read.",
            "# `\\!` is a mysql client command; it was not sent, and no program was run.",
            "SELECT 3",
        ]
    );
    // `\q` ends the statement it stands in, which is sent before the run stops.
    let quit = |name: &str| format!("# `{name}` is a mysql client command that ends the script; nothing after it was run.");
    assert_eq!(steps("SELECT 1;\nquit\nSELECT 2;"), ["SELECT 1".to_string(), quit("quit"), "SELECT 2".into()]);
    assert_eq!(steps("SELECT 1;\nEXIT\n"), ["SELECT 1".to_string(), quit("EXIT")]);
    assert_eq!(steps("SELECT 1 AS k \\q\nSELECT 3 AS l;"), ["SELECT 1 AS k".to_string(), quit("\\q"), "SELECT 3 AS l".into()]);
    assert_eq!(steps("\\q"), [quit("\\q")]);
    // A `\u` without a name, or with the delimiter after it, as the user meant it; a `USE` typed
    // out, also without `;`, is SQL as before. `\d`, `\c` and `\g` keep their own handling.
    assert_eq!(steps("\\u\nSELECT 1;"), ["# `\\u` is a mysql client command; it was not sent: it needs a database name.", "SELECT 1"]);
    assert_eq!(steps("\\u shop;\nSELECT 1 \\u other; , 2;"), ["USE `shop`", "USE `other`", "SELECT 1  , 2"]);
    assert_eq!(steps("DELIMITER //\n\\u shop//\nSELECT 1 \\u other//, 2//"), ["USE `shop`", "USE `other`", "SELECT 1 , 2"]);
    assert_eq!(steps("SELECT 1 \\d //\n, 2//\n\\d ;\nSELECT 3 \\c\nSELECT 4\\g"), ["SELECT 1 \n, 2", "SELECT 4"]);
    // In a statement that `\c` drops, the client still acted on `\u` as it read it.
    assert_eq!(steps("SELECT 1 \\u shop\n\\c SELECT 2;"), ["USE `shop`", "SELECT 2"]);
    // Another dialect has no client commands.
    assert_eq!(batches(Dialect::Postgres, "\\u shop\nselect 1;").iter().filter(|b| b.command.is_some()).count(), 0);
}

/// Ctrl+Enter on a command line runs that command, and on a statement the commands inside it
/// first, with ranges in the text as written.
#[test]
fn ctrl_enter_runs_commands_too() {
    let text = "SELECT 1;\n\\u shop\nSELECT 2 \\u other\n, 3;\n\\W\n";
    let at = |w: &str| run_at(Dialect::Mysql, text, text.find(w).unwrap());
    let shop = at("shop");
    assert_eq!((shop.len(), &text[shop[0].sql.clone()], shop[0].command.clone()), (1, "\\u shop", Some(ClientCommand::Use("shop".into()))));
    let two = at("SELECT 2");
    assert_eq!(two.iter().map(|b| &text[b.sql.clone()]).collect::<Vec<_>>(), ["\\u other", "SELECT 2 \\u other\n, 3"]);
    assert_eq!(two[1].text(text), "SELECT 2 \n, 3");
    let w = at("\\W");
    assert_eq!(w[0].command, Some(ClientCommand::NotSent { name: "\\W".into(), why: NotSent::Client }));
    assert_eq!(statement_at(Dialect::Mysql, text, text.find("shop").unwrap()).map(|r| &text[r]), Some("\\u shop"));
    // Counted from the statement's start, as the run of that statement alone needs them.
    let start = two[1].sql.start;
    let from: Vec<Batch> = two.iter().map(|b| b.from(start)).collect();
    let sql = &text[two[1].sql.clone()];
    assert_eq!((&sql[from[0].sql.clone()], from[1].text(sql).as_ref()), ("\\u other", "SELECT 2 \n, 3"));
}

/// B90: a named command that the delimiter ends is the client's, as on a line of its own. At
/// each delimiter the client looks up the statement it ends, past whitespace and comments, and
/// runs a command there instead of sending it: `status;`, `help contents;`, `source f;`, in any
/// case, with the delimiter in effect, after another statement on its line; `quit;` and `exit;`
/// end the run. What stays SQL, which the client sends too: a command that takes no argument
/// with one (`quit foo;`), `go;` and `ego;` (the client sends the statement, which is their
/// name), one whose delimiter is on the next line, a name inside a statement, a longer word, a
/// delimiter in quotes or a comment after the name, and `use db;` as before. Each case was
/// compared with `mysql --force -vvv` on MySQL 8.4.
#[test]
fn named_commands_ended_by_the_delimiter_are_carried_out() {
    let not_sent = |name: &str| format!("# `{name}` is a mysql client command; it was not sent.");
    let quit = |name: &str| format!("# `{name}` is a mysql client command that ends the script; nothing after it was run.");
    let text = "status;\nhelp contents;\nsource /tmp/x.sql;\nSELECT 1; STATUS ;\n/* c */ warnings;\n-- c\nnotee;\nDELIMITER //\nstatus//\nhelp contents //\nDELIMITER ;\nquit;\nSELECT 4;\nexit;\n";
    assert_eq!(
        steps(text),
        [
            not_sent("status"),
            not_sent("help"),
            "# `source` is a mysql client command; it was not sent, and no file was read.".into(),
            "SELECT 1".into(),
            not_sent("STATUS"),
            not_sent("warnings"),
            not_sent("notee"),
            not_sent("status"),
            not_sent("help"),
            quit("quit"),
            "SELECT 4".into(),
            quit("exit"),
        ]
    );
    // Commands, not statements: Ctrl+Enter runs the command, and the MCP check sees each.
    let script = Script::new(Dialect::Mysql, text);
    assert_eq!(script.statements().count(), 2);
    assert_eq!(script.commands().iter().filter(|c| c.line).count(), 10);
    assert_eq!(statement_at(Dialect::Mysql, text, text.find("contents").unwrap()).map(|r| &text[r]), Some("help contents"));
    let text = "quit foo;\ngo;\nego;\nSELECT 2; status\n;\nSELECT 3, status;\nstatusx;\nsource '/tmp/a;b.sql';\nhelp -- x;\n;\nuse db;\n";
    assert_eq!(steps(text), ["quit foo", "go", "ego", "SELECT 2", "status", "SELECT 3, status", "statusx", "source '/tmp/a;b.sql'", "help -- x;", "use db"]);
}

/// B91: a backslash command inside an executable comment takes its argument up to the
/// comment's `*/`, which then closes the comment, as the client discards it: `SELECT 1 /*!99999
/// \u other */;` sends `SELECT 1 /*!99999 */` and ends at its `;` (mysql 8.4 switched to `other`,
/// sent that, then `SELECT 2`). Through the delimiter, the argument took the `*/` and the next
/// statement with it.
#[test]
fn client_command_in_an_executable_comment_ends_at_the_comment() {
    let text = "SELECT 1 /*!99999 \\u other */;\nSELECT 2;\n";
    assert_eq!(steps(text), ["USE `other`", "SELECT 1 /*!99999 */", "SELECT 2"]);
    // Where it starts the statement, one without an argument, and a comment that closes on
    // the next line.
    assert_eq!(steps("/*!99999 \\u shop */;\nSELECT 1;"), ["USE `shop`", "SELECT 1"]);
    assert_eq!(steps("/*!99999 \\W */ SELECT 1;\nSELECT 2;"), ["# `\\W` is a mysql client command; it was not sent.", "/*!99999  */ SELECT 1", "SELECT 2"]);
    let text = "SELECT 1 /*!99999 \\. x.sql\n*/;\nSELECT 2;";
    assert_eq!(steps(text)[1..], ["SELECT 1 /*!99999 \n*/", "SELECT 2"]);
}
