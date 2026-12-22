//! What a question before a run says of it: where it runs ([`env_strip`]) and what it does
//! ([`verdict`]), the first rows of a safety question (a write on production, an MCP client's
//! request); its statements without a `WHERE` ([`no_where`]), which are asked about on every
//! connection; and the SQL itself cut to what a dialog holds ([`sql_excerpt`]), as the pin,
//! export and refresh questions show what runs again.

use kvero_core::config::{Connection, Env};
use kvero_core::driver::{Engine, Language};
use kvero_core::query::{self, Outline, Unfiltered};
use kvero_ui::theme::{EnvColors, Theme};
use kvero_ui::widgets::code_box::CodeLine;

use crate::card::{EnvStrip, Verdict};
use crate::colors::look_as;

/// The lines of `sql` a dialog shows of it: the first few, each cut to a length a dialog
/// holds, with `…` for what is left out.
pub fn sql_excerpt(sql: &str) -> String {
    const LINES: usize = 6;
    const CHARS: usize = 110;
    let lines: Vec<&str> = sql.trim().lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let mut out: Vec<String> = lines
        .iter()
        .take(LINES)
        .map(|l| if l.chars().count() > CHARS { format!("{}…", l.chars().take(CHARS).collect::<String>()) } else { l.to_string() })
        .collect();
    if lines.len() > LINES {
        out.push(format!("… and {} more lines", lines.len() - LINES));
    }
    out.join("\n")
}

/// The first row of a safety question (a write on production, an MCP client's request): the
/// environment `env` as a word, the connection's name and its database (a SQLite file by its
/// name). A solid block on production, a tint elsewhere, neutral without an environment.
pub fn env_strip(theme: &Theme, c: &Connection, env: Option<Env>) -> EnvStrip {
    let neutral = EnvColors { env: theme.sel_blur, on: theme.fg, tint: theme.sel_blur, text: theme.fg_muted, inactive: theme.sel_blur };
    let look = look_as(theme, c, env);
    EnvStrip {
        word: look.word.map(str::to_string),
        connection: c.name.clone(),
        database: look.place,
        colors: look.colors.unwrap_or(neutral),
        solid: look.solid,
    }
}

/// What a text does, as a safety question says it before the text: "writes" or "reads", the
/// tables it names, and the verbs and count of the statements that run ("DELETE, 1
/// statement"), as core outlines them ([`outline`](kvero_core::query::outline): in T-SQL, looked
/// through `IF`, `WHILE` and blocks); for KQL, the table each query starts from and the count of
/// queries. `hot` when it writes where that is confirmed (production).
pub fn verdict(engine: Engine, o: &Outline, writes: bool, hot: bool) -> Verdict {
    let (one, many) = match engine.language() {
        Language::Sql => ("statement", "statements"),
        Language::Kql => ("query", "queries"),
    };
    let count = if o.count == 1 { format!("1 {one}") } else { format!("{} {many}", o.count) };
    let detail = if o.verbs.is_empty() { count } else { format!("{}, {count}", o.verbs.join(", ")) };
    Verdict { word: if writes { "writes" } else { "reads" }.into(), tables: o.tables.clone(), detail, hot }
}

/// What a question says of the statements `slips` of a text that have no `WHERE`
/// ([`query::unfiltered`]), a line each: which table loses or changes every row, or, where
/// something else may limit the statement, only that it has none. `statements` are where the
/// text's statements are ([`Outline::ranges`]): of several, the line names the one by the number
/// the card gives it. Past the first few, the rest are counted.
pub fn no_where(slips: &[Unfiltered], statements: &[std::ops::Range<usize>]) -> Vec<String> {
    const LINES: usize = 3;
    let mut out: Vec<String> = slips
        .iter()
        .take(LINES)
        .map(|u| {
            let number = statements.iter().position(|s| s.contains(&u.range.start)).filter(|_| statements.len() > 1);
            let place = number.map_or(String::new(), |n| format!(" in statement {}", n + 1));
            let does = if u.verb == "DELETE" { "deletes" } else { "changes" };
            match &u.table {
                Some(t) if u.every_row => format!("The {}{place} has no WHERE: it {does} every row of {t}", u.verb),
                Some(t) => format!("The {} on {t}{place} has no WHERE", u.verb),
                None => format!("The {}{place} has no WHERE", u.verb),
            }
        })
        .collect();
    match slips.len().saturating_sub(LINES) {
        0 => {}
        1 => out.push("1 more statement has no WHERE".into()),
        n => out.push(format!("{n} more statements have no WHERE")),
    }
    out
}

/// [`no_where`] for a question that shows `sql` without numbers.
pub fn no_where_in(engine: Engine, sql: &str) -> Vec<String> {
    no_where(&query::unfiltered(engine, sql), &[])
}

/// Marks the lines of `code`, the text the statements `slips` stand in, that hold one of them.
pub fn mark_slips(code: &mut [CodeLine], slips: &[Unfiltered]) {
    let mut at = 0;
    for l in code {
        let end = at + l.text.len();
        l.alert = slips.iter().any(|u| u.range.start <= end && at < u.range.end);
        at = end + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(engine: Engine, sql: &str) -> Vec<String> {
        no_where(&query::unfiltered(engine, sql), &query::outline(engine, sql).ranges)
    }

    /// One statement is named by its verb, one of several by its number too. Every row is claimed
    /// only where nothing else limits the statement, and a long list is cut.
    #[test]
    fn what_is_said_of_a_statement_without_a_where() {
        let pg = Engine::Postgres;
        assert_eq!(lines(pg, "DELETE FROM orders"), ["The DELETE has no WHERE: it deletes every row of orders"]);
        assert_eq!(lines(pg, "SELECT 1;\nUPDATE orders SET n = 1"), ["The UPDATE in statement 2 has no WHERE: it changes every row of orders"]);
        assert_eq!(lines(pg, "DELETE FROM orders USING lines"), ["The DELETE on orders has no WHERE"]);
        assert_eq!(lines(pg, "SELECT 1; DELETE FROM a USING b"), ["The DELETE on a in statement 2 has no WHERE"]);
        assert_eq!(lines(Engine::Mssql, "UPDATE OPENQUERY(s, 'q') SET n = 1"), ["The UPDATE has no WHERE"]);
        assert_eq!(lines(pg, "SELECT 1"), [""; 0]);
        let four = lines(pg, "DELETE FROM a; DELETE FROM b; DELETE FROM c; DELETE FROM d");
        assert_eq!((four.len(), four[3].as_str()), (4, "1 more statement has no WHERE"));
        let many = lines(pg, &"DELETE FROM a;".repeat(9));
        assert_eq!((many.len(), many[3].as_str()), (4, "6 more statements have no WHERE"));
    }

    /// The lines of the statement are marked, from its first to its last, and no others.
    #[test]
    fn the_lines_of_a_slip_are_marked() {
        let sql = "SELECT 1;\n\nUPDATE orders\nSET n = 1;\nDELETE FROM a WHERE b = 1;\nDELETE FROM c";
        let mut code = crate::highlight::card_lines(Engine::Sqlite, sql, &[]);
        mark_slips(&mut code, &query::unfiltered(Engine::Sqlite, sql));
        assert_eq!(code.iter().map(|l| l.alert).collect::<Vec<_>>(), [false, false, true, true, false, true]);
    }
}
