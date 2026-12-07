use super::*;
use TokenKind::*;

/// The tokens but whitespace, the line break that ends a client command line included.
fn kinds(d: Dialect, src: &str) -> Vec<(TokenKind, &str)> {
    tokenize(d, src).into_iter().filter(|t| !matches!(t.kind, Whitespace | CommandEnd)).map(|t| (t.kind, t.text(src))).collect()
}

#[test]
fn tokens_per_dialect() {
    type Expected<'a> = &'a [(TokenKind, &'a str)];
    let cases: &[(Dialect, &str, Expected)] = &[
        (Dialect::Postgres, "select 'it''s', E'a\\'b'", &[(Word, "select"), (String, "'it''s'"), (Comma, ","), (String, "E'a\\'b'")]),
        (Dialect::Postgres, "$$a;b$$ $f$x$$y$f$ $1", &[(String, "$$a;b$$"), (String, "$f$x$$y$f$"), (Variable, "$1")]),
        (Dialect::Postgres, "/* a /* b */ c */x", &[(BlockComment, "/* a /* b */ c */"), (Word, "x")]),
        (Dialect::Postgres, "a::int[1]", &[(Word, "a"), (Operator, ":"), (Operator, ":"), (Word, "int"), (Operator, "["), (Number, "1"), (Operator, "]")]),
        (Dialect::Postgres, "\"Wei\"\"rd\" U&\"x\"", &[(QuotedIdent, "\"Wei\"\"rd\""), (QuotedIdent, "U&\"x\"")]),
        (
            Dialect::Mysql,
            "SELECT \"a\\\"b\", `c``d` # hi",
            &[(Word, "SELECT"), (String, "\"a\\\"b\""), (Comma, ","), (QuotedIdent, "`c``d`"), (LineComment, "# hi")],
        ),
        (Dialect::Mysql, "1--2\n-- c", &[(Number, "1"), (Operator, "-"), (Operator, "-"), (Number, "2"), (LineComment, "-- c")]),
        (Dialect::Mysql, "@x := @@global.max_connections", &[(Variable, "@x"), (Operator, ":"), (Operator, "="), (Variable, "@@global.max_connections")]),
        (Dialect::Mysql, "/* a /* b */ c", &[(BlockComment, "/* a /* b */"), (Word, "c")]),
        (
            Dialect::Mssql,
            "SELECT [a]]b], N'x', @v, #tmp, 0xFF",
            &[
                (Word, "SELECT"),
                (QuotedIdent, "[a]]b]"),
                (Comma, ","),
                (String, "N'x'"),
                (Comma, ","),
                (Variable, "@v"),
                (Comma, ","),
                (Word, "#tmp"),
                (Comma, ","),
                (Number, "0xFF"),
            ],
        ),
        (
            Dialect::Sqlite,
            "x = ?1 or :n or $v or 1.5e-3",
            &[(Word, "x"), (Operator, "="), (Variable, "?1"), (Word, "or"), (Variable, ":n"), (Word, "or"), (Variable, "$v"), (Word, "or"), (Number, "1.5e-3")],
        ),
        (Dialect::Sqlite, "X'00ff' [col]", &[(String, "X'00ff'"), (QuotedIdent, "[col]")]),
        (Dialect::Postgres, "größe+·x", &[(Word, "größe"), (Operator, "+"), (Operator, "·"), (Word, "x")]),
        (Dialect::Postgres, "'open", &[(String, "'open")]),
        // A byte order mark is whitespace, wherever an editor left it.
        (Dialect::Postgres, "\u{feff}select 1", &[(Word, "select"), (Number, "1")]),
        (Dialect::Mssql, "\u{feff}\u{feff} x", &[(Word, "x")]),
        // MySQL runs the content of executable comments; it is code, not comment.
        (
            Dialect::Mysql,
            "/*!40103 SET a='*/' */; /*M!100100 b*/ /*+ hint */",
            &[
                (BlockComment, "/*!40103"),
                (Word, "SET"),
                (Word, "a"),
                (Operator, "="),
                (String, "'*/'"),
                (BlockComment, "*/"),
                (Delimiter, ";"),
                (BlockComment, "/*M!100100"),
                (Word, "b"),
                (BlockComment, "*/"),
                (BlockComment, "/*+ hint */"),
            ],
        ),
        (Dialect::Postgres, "/*! x */", &[(BlockComment, "/*! x */")]),
    ];
    for (d, src, want) in cases {
        assert_eq!(&kinds(*d, src), want, "{d:?}: {src}");
    }
}

/// Each string and quoted name records how it is written, as its dialect reads it; every other
/// token, and the rest of a literal that lexing line by line goes on with, records none.
#[test]
fn literals_record_how_they_are_written() {
    let (plain, escapes) = (|prefix| Quoting::Plain { prefix }, |prefix| Quoting::Escapes { prefix });
    let cases: &[(Dialect, &str, Quoting)] = &[
        (Dialect::Postgres, "'a'", plain(0)),
        (Dialect::Postgres, "e'a'", escapes(1)),
        (Dialect::Postgres, "N'a'", plain(1)),
        (Dialect::Postgres, "b'01'", plain(1)),
        (Dialect::Postgres, "u&'a'", Quoting::Unicode),
        (Dialect::Postgres, "U&\"a\"", Quoting::Unicode),
        (Dialect::Postgres, "$t$a$t$", Quoting::Dollar),
        (Dialect::Postgres, "\"a\"", plain(0)),
        (Dialect::Postgres, "$1", Quoting::None),
        (Dialect::Mysql, "'a'", escapes(0)),
        (Dialect::Mysql, "\"a\"", escapes(0)),
        (Dialect::Mysql, "n'a'", escapes(1)),
        (Dialect::Mysql, "X'41'", plain(1)),
        (Dialect::Mysql, "`a`", plain(0)),
        (Dialect::Mssql, "N'a'", plain(1)),
        (Dialect::Mssql, "[a]", plain(0)),
        (Dialect::Mssql, "E'a'", Quoting::None),
        (Dialect::Sqlite, "x'41'", plain(1)),
    ];
    for (d, src, want) in cases {
        assert_eq!(tokenize(*d, src)[0].quoting, *want, "{d:?}: {src}");
    }
    let mut lx = Lexer::new(Dialect::Postgres, "E'a");
    assert_eq!(lx.next().map(|t| t.quoting), Some(escapes(1)));
    let rest = Lexer::with_state(Dialect::Postgres, "b'", lx.into_state()).next().unwrap();
    assert_eq!((rest.kind, rest.quoting), (String, Quoting::None));
}

#[test]
fn go_lines_and_delimiter_commands() {
    let src = "select 1\n  go 3 -- again\nselect 2\nGOTO x\nselect 'a\ngo'\n";
    let go: Vec<&str> = tokenize(Dialect::Mssql, src).into_iter().filter(|t| t.kind == BatchSeparator).map(|t| t.text(src)).collect();
    assert_eq!(go, ["go 3"]);

    let ks = kinds(Dialect::Mysql, "DELIMITER $$\nEND$$");
    assert_eq!(ks, [(DelimiterCommand, "DELIMITER $$"), (Word, "END"), (Delimiter, "$$")]);

    let src = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\ndelimiter ;\nSELECT 2;";
    let ks = kinds(Dialect::Mysql, src);
    assert_eq!(ks[0], (DelimiterCommand, "DELIMITER //"));
    assert!(ks.contains(&(Operator, ";")));
    assert!(ks.contains(&(Delimiter, "//")));
    assert!(ks.contains(&(DelimiterCommand, "delimiter ;")));
    assert_eq!(ks.last(), Some(&(Delimiter, ";")));

    // Inside a statement a line that starts with `delimiter` is SQL, as to the mysql client
    // (B21); a comment before the command opens no statement.
    let src = "UPDATE import_settings SET\n  delimiter = ';';\nDELETE FROM jobs WHERE done = 1 AND id = 5;";
    let ks = kinds(Dialect::Mysql, src);
    assert!(!ks.iter().any(|(k, _)| *k == DelimiterCommand), "{ks:?}");
    assert!(ks.contains(&(Word, "delimiter")) && ks.contains(&(String, "';'")));
    let ks = kinds(Dialect::Mysql, "-- next\nDELIMITER //\nSELECT 1//");
    assert_eq!(ks[1], (DelimiterCommand, "DELIMITER //"));
    assert_eq!(ks.last(), Some(&(Delimiter, "//")));

    // R9: a `USE db` line and `\g` or `\G` end the statement for the mysql client, so the
    // `DELIMITER` line after them is a command, also when lexed line by line.
    for src in ["USE shop\nDELIMITER //\nSELECT 1; END//", "SELECT 1\\G\nDELIMITER //\nSELECT 1; END//", "SELECT 1\\g\n\n  DELIMITER //\nEND//"] {
        let ks = kinds(Dialect::Mysql, src);
        assert!(ks.contains(&(DelimiterCommand, "DELIMITER //")), "{src:?}: {ks:?}");
        assert_eq!(ks.last(), Some(&(Delimiter, "//")), "{src:?}");
        let mut state = LexState::default();
        let mut commands = 0;
        for line in src.split('\n') {
            let mut lx = Lexer::with_state(Dialect::Mysql, line, state);
            commands += lx.by_ref().filter(|t| t.kind == DelimiterCommand).count();
            state = lx.into_state();
        }
        assert_eq!(commands, 1, "{src:?} line by line");
    }
    assert!(kinds(Dialect::Mysql, "SELECT 1\\G").contains(&(Delimiter, "\\G")));
    // The argument of a client command is raw text up to the line break, or for a
    // backslash command up to the delimiter; `\d` is `DELIMITER`.
    assert_eq!(
        kinds(Dialect::Mysql, "source it's.sql\n\\u db;\n\\d //\nSELECT 1//"),
        [
            (CommandName, "source"),
            (CommandArgument, "it's.sql"),
            (CommandName, "\\u"),
            (CommandArgument, "db"),
            (Delimiter, ";"),
            (DelimiterCommand, "\\d //"),
            (Word, "SELECT"),
            (Number, "1"),
            (Delimiter, "//")
        ]
    );
    // Inside a statement `\c` drops it, `\d x` sets the delimiter and takes the line through
    // it, and `\u db;` takes its argument through the delimiter, which then ends nothing. Each
    // is one token with its argument, which the statement leaves out; so is one without an
    // argument, also where more follows it with no statement open.
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1 \\c SELECT 2;"),
        [(Word, "SELECT"), (Number, "1"), (ClearCommand, "\\c"), (Word, "SELECT"), (Number, "2"), (Delimiter, ";")]
    );
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1 \\d // ; 2//"),
        [(Word, "SELECT"), (Number, "1"), (ClientCommand, "\\d //"), (Operator, ";"), (Number, "2"), (Delimiter, "//")]
    );
    assert_eq!(kinds(Dialect::Mysql, "SELECT 1 \\u db; 2;"), [(Word, "SELECT"), (Number, "1"), (ClientCommand, "\\u db;"), (Number, "2"), (Delimiter, ";")]);
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1 \\W\\p 2;"),
        [(Word, "SELECT"), (Number, "1"), (ClientCommand, "\\W"), (ClientCommand, "\\p"), (Number, "2"), (Delimiter, ";")]
    );
    assert_eq!(kinds(Dialect::Mysql, "\\W SELECT 1;"), [(ClientCommand, "\\W"), (Word, "SELECT"), (Number, "1"), (Delimiter, ";")]);
    assert_eq!(kinds(Dialect::Mysql, "\\W\nSELECT 1;")[0], (CommandName, "\\W"));
    // `\q` ends the statement wherever it stands: the client sends it and stops.
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1 \\q SELECT 2;"),
        [(Word, "SELECT"), (Number, "1"), (QuitCommand, "\\q"), (Word, "SELECT"), (Number, "2"), (Delimiter, ";")]
    );
    assert_eq!(kinds(Dialect::Mysql, "\\q\nSELECT 1;")[0], (QuitCommand, "\\q"));
    assert_eq!(kinds(Dialect::Mysql, "'\\q' \\q")[0], (String, "'\\q'"));
    // Where no statement is open, after a terminator, as at a line start; a `\d` without a
    // delimiter after it keeps the one there was.
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1; \\d // SELECT 2//"),
        [(Word, "SELECT"), (Number, "1"), (Delimiter, ";"), (DelimiterCommand, "\\d //"), (Word, "SELECT"), (Number, "2"), (Delimiter, "//")]
    );
    assert_eq!(kinds(Dialect::Mysql, "SELECT 1 \\d\nSELECT 2;").last(), Some(&(Delimiter, ";")));
    // In a string, a quoted name or a comment they are text.
    assert!(!kinds(Dialect::Mysql, "SELECT '\\c', `\\c` -- \\c\n/* \\d // */;").iter().any(|(k, _)| matches!(k, ClearCommand | DelimiterCommand)));
    // `\N` is NULL, and elsewhere a backslash is no terminator.
    assert!(!kinds(Dialect::Mysql, "SELECT \\N").iter().any(|(k, _)| *k == Delimiter));
    assert!(!kinds(Dialect::Postgres, "SELECT 1\\g").iter().any(|(k, _)| *k == Delimiter));
}

/// The line break that ends a mysql client command line is a token of its own, the `\n`
/// alone, so every pass sees where that statement ends. A line inside a statement or with
/// the delimiter on it has none, and neither has another dialect.
#[test]
fn client_command_lines_end_with_a_token() {
    let ends = |d: Dialect, src: &str| -> Vec<usize> { tokenize(d, src).into_iter().filter(|t| t.kind == CommandEnd).map(|t| t.start).collect() };
    let src = "USE shop \r\n  status\n\nSELECT 1\nuse x\n;";
    assert_eq!(ends(Dialect::Mysql, src), [src.find('\n').unwrap(), src.find("status").unwrap() + "status".len()]);
    let all: Vec<(TokenKind, &str)> = tokenize(Dialect::Mysql, src).into_iter().take(6).map(|t| (t.kind, t.text(src))).collect();
    assert_eq!(all, [(Word, "USE"), (Whitespace, " "), (Word, "shop"), (Whitespace, " \r"), (CommandEnd, "\n"), (Whitespace, "  ")]);
    assert!(ends(Dialect::Mysql, "USE shop; SELECT 1\nSELECT 2").is_empty());
    assert!(ends(Dialect::Mysql, "source /tmp/a.sql").is_empty(), "no line break, no token");
    assert!(ends(Dialect::Postgres, "use shop\nselect 1").is_empty());
}

/// B90 and B91: a named command that the delimiter ends is a command's name, its argument and
/// the delimiter after it, where a statement would start: at a line start, after
/// another statement, after a comment. Inside an executable comment a backslash command's
/// argument ends at the comment's `*/`, which closes the comment, and the delimiter after it
/// ends the statement.
#[test]
fn client_commands_ended_by_the_delimiter_or_a_comment() {
    assert_eq!(kinds(Dialect::Mysql, "status;"), [(CommandName, "status"), (Delimiter, ";")]);
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1; /* c */ help contents ;"),
        [(Word, "SELECT"), (Number, "1"), (Delimiter, ";"), (BlockComment, "/* c */"), (CommandName, "help"), (CommandArgument, "contents"), (Delimiter, ";")]
    );
    assert_eq!(kinds(Dialect::Mysql, "SELECT 2, status;")[3], (Word, "status"));
    assert_eq!(kinds(Dialect::Mysql, "go;")[0], (Word, "go"));
    assert_eq!(
        kinds(Dialect::Mysql, "SELECT 1 /*!99999 \\u other */;\nSELECT 2;"),
        [
            (Word, "SELECT"),
            (Number, "1"),
            (BlockComment, "/*!99999"),
            (ClientCommand, "\\u other "),
            (BlockComment, "*/"),
            (Delimiter, ";"),
            (Word, "SELECT"),
            (Number, "2"),
            (Delimiter, ";")
        ]
    );
}

#[test]
fn state_carries_across_lines() {
    let lines = ["select $body$ one", "two $body$, /* open", "still */ x"];
    let mut state = LexState::default();
    let mut all = Vec::new();
    for line in lines {
        let mut lx = Lexer::with_state(Dialect::Postgres, line, state);
        all.extend(lx.by_ref().map(|t| (t.kind, t.text(line).to_string())));
        state = lx.into_state();
    }
    assert!(state.is_normal());
    assert!(all.contains(&(String, "two $body$".to_string())));
    assert!(all.contains(&(BlockComment, "still */".to_string())));

    // An executable comment spans the lines of a mysqldump trigger.
    let first = "/*!50003 CREATE TRIGGER t BEFORE INSERT ON x";
    let mut lx = Lexer::new(Dialect::Mysql, first);
    assert_eq!(lx.by_ref().last().map(|t| t.text(first)), Some("x"));
    let state = lx.into_state();
    assert!(!state.is_normal(), "inside the executable comment");
    let second = "FOR EACH ROW SET NEW.a = 1 */;";
    let mut lx = Lexer::with_state(Dialect::Mysql, second, state);
    let toks: Vec<(TokenKind, &str)> = lx.by_ref().filter(|t| t.kind != Whitespace).map(|t| (t.kind, t.text(second))).collect();
    assert_eq!(toks[1], (Word, "EACH"));
    assert_eq!(&toks[toks.len() - 2..], [(BlockComment, "*/"), (Delimiter, ";")]);
    assert!(lx.into_state().is_normal());
}
