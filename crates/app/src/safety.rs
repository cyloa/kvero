//! What a question before a run says of it: where it runs ([`env_strip`]) and what it does
//! ([`verdict`]), the first rows of a safety question (a write on production, an MCP client's
//! request), and the SQL itself cut to what a dialog holds ([`sql_excerpt`]), as the pin, export
//! and refresh questions show what runs again.

use kvero_core::config::{Connection, Env};
use kvero_core::driver::{Engine, Language};
use kvero_core::query::Outline;
use kvero_ui::theme::{EnvColors, Theme};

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
