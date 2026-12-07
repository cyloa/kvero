//! A text as a string literal of a SQL dialect, so that what a statement Kvero writes compares or
//! stores is the text itself: the upload's values and catalog questions, the export's SQL rows,
//! and a driver's own catalog queries. Each dialect's reading of a string constant is known here
//! once, beyond the doubled quote: SQL Server's line continuation, MySQL's and PostgreSQL's
//! backslash escapes.

use std::fmt::Write as _;

use super::Dialect;

/// How a MySQL session reads a backslash in a string: as the escape it is by default, as a
/// character under `NO_BACKSLASH_ESCAPES`, or not known (a copy to the clipboard, pasted into any
/// session). A string with a backslash is then written in a form both read alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Backslash {
    Escape,
    Literal,
    #[default]
    Unknown,
}

/// `text` as a string literal of `dialect`, for a session of which nothing is known
/// ([`write_string_literal`] with [`Backslash::Unknown`]).
pub fn string_literal(dialect: Dialect, text: &str) -> String {
    let mut out = String::new();
    write_string_literal(dialect, Backslash::Unknown, text, &mut out);
    out
}

/// `t` as a string literal of `dialect`, appended to `out`: `'` doubled everywhere. SQL Server's
/// literal is `N'…'` for text beyond ASCII, and is cut where a backslash stands before a line
/// break, which its parser would take for a line continuation. MySQL doubles a backslash where
/// the session reads it as an escape (`backslash`); where that is not known, a string with one is
/// written in hex with its character set (`_utf8mb4 X'…'`), which both of MySQL's modes read
/// alike. PostgreSQL writes a string with a backslash as an escape string (`E'a\\b'`), which
/// reads alike whatever the server's `standard_conforming_strings`: with it off, a plain string's
/// backslash is an escape. SQLite reads only the doubled quote.
pub fn write_string_literal(dialect: Dialect, backslash: Backslash, t: &str, out: &mut String) {
    let quoted = |s: &str, out: &mut String| {
        out.push('\'');
        for c in s.chars() {
            if c == '\'' {
                out.push('\'');
            }
            out.push(c);
        }
        out.push('\'');
    };
    match dialect {
        Dialect::Mssql => {
            let n = if t.is_ascii() { "" } else { "N" };
            // Pieces joined with `+` are cut at 8,000 bytes unless one is of a `max` type: a
            // longer text has its first piece cast to one.
            let long = if t.is_ascii() { t.len() > 8000 } else { t.encode_utf16().count() > 4000 };
            let mut rest = t;
            let mut first = true;
            loop {
                let cut = rest.match_indices('\\').map(|(i, _)| i + 1).find(|&i| rest[i..].starts_with(['\n', '\r']));
                let Some(i) = cut else {
                    out.push_str(n);
                    return quoted(rest, out);
                };
                if first && long {
                    out.push_str("CAST(");
                    out.push_str(n);
                    quoted(&rest[..i], out);
                    out.push_str(if n.is_empty() { " AS varchar(max))" } else { " AS nvarchar(max))" });
                } else {
                    out.push_str(n);
                    quoted(&rest[..i], out);
                }
                out.push_str(" + ");
                rest = &rest[i..];
                first = false;
            }
        }
        Dialect::Mysql => match backslash {
            Backslash::Escape => quoted(&t.replace('\\', "\\\\"), out),
            Backslash::Literal => quoted(t, out),
            Backslash::Unknown if !t.contains('\\') => quoted(t, out),
            Backslash::Unknown => hex_string(t, out),
        },
        Dialect::Postgres if t.contains('\\') => {
            out.push('E');
            quoted(&t.replace('\\', "\\\\"), out)
        }
        _ => quoted(t, out),
    }
}

/// `t` as MySQL's string in hex with its character set (`_utf8mb4 X'5C'`), which reads alike
/// with or without `NO_BACKSLASH_ESCAPES`. Its collation is the binary one: compared with a
/// column, the column's wins, as over any literal; among the rows of a VALUES table it would not
/// mix with plain strings, so there the whole column is written so ([`crate::upload::values`]).
pub(crate) fn hex_string(t: &str, out: &mut String) {
    out.push_str("_utf8mb4 X'");
    for b in t.bytes() {
        let _ = write!(out, "{b:02X}");
    }
    out.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(dialect: Dialect, backslash: Backslash, t: &str) -> String {
        let mut out = String::new();
        write_string_literal(dialect, backslash, t, &mut out);
        out
    }

    #[test]
    fn strings_are_quoted_for_each_dialect() {
        let d = |e: Dialect, t: &str| string_literal(e, t);
        assert_eq!(d(Dialect::Postgres, "it's"), "'it''s'");
        // A backslash: an escape string, read alike whatever `standard_conforming_strings` is.
        assert_eq!(d(Dialect::Postgres, "C:\\it's"), "E'C:\\\\it''s'");
        assert_eq!(d(Dialect::Mssql, "Müller"), "N'Müller'");
        assert_eq!(d(Dialect::Mssql, "o'k"), "'o''k'");
        // A backslash before a line break is SQL Server's line continuation: the literal is cut there.
        assert_eq!(d(Dialect::Mssql, "a\\\nb"), "'a\\' + '\nb'");
        assert_eq!(d(Dialect::Mssql, "ä\\\r\nb\\"), "N'ä\\' + N'\r\nb\\'");
        // Pieces of up to 8,000 bytes each would be joined into a value cut at 8,000: a longer text
        // has its first piece of a max type.
        let long = format!("{}\\\n{}", "a".repeat(5000), "b".repeat(5000));
        let l = d(Dialect::Mssql, &long);
        assert!(l.starts_with("CAST('aaa") && l.contains("\\' AS varchar(max)) + '\nbbb"), "{}", &l[..20]);
        let wide = format!("{}\\\n{}", "ä".repeat(2500), "b".repeat(2000));
        assert!(d(Dialect::Mssql, &wide).contains(" AS nvarchar(max)) + N'"));
        assert_eq!(lit(Dialect::Mysql, Backslash::Escape, "a\\b"), "'a\\\\b'");
        assert_eq!(lit(Dialect::Mysql, Backslash::Literal, "a\\b"), "'a\\b'");
        assert_eq!(lit(Dialect::Mysql, Backslash::Unknown, "a\\b"), "_utf8mb4 X'615C62'");
        assert_eq!(lit(Dialect::Mysql, Backslash::Unknown, "plain"), "'plain'");
        assert_eq!(d(Dialect::Mysql, "a\\b"), "_utf8mb4 X'615C62'", "nothing known of the session");
        assert_eq!(d(Dialect::Sqlite, "C:\\it's"), "'C:\\it''s'");
    }
}
