//! The queries of a watch (PLAN-QUERY-STORE.md section 5): one look at the requests that run in
//! a database, taken once a second and kept in Local, which Query Store query each statement
//! is, and the two queries on Local that show who ran it.

use super::{Server, fill, texts, without_waiting};
use crate::driver::Engine;

/// One look at the requests that run in `db`: the longest 200, each a row for [`Seen::read`];
/// with `hash`, only those of the query of that hash, which its variants share.
pub fn sample_text(db: &str, hash: Option<i64>, server: Server) -> String {
    let text = fill(texts::SAMPLE, db, server, &[]);
    let text = if server.sees_waiting { text } else { without_waiting(&text) };
    let Some(hash) = hash else { return text };
    let end = "\nORDER BY r.total_elapsed_time DESC";
    debug_assert!(text.ends_with(end));
    let body = text.strip_suffix(end).unwrap_or(&text);
    format!("{body} AND r.query_hash = CONVERT(binary(8), CONVERT(bigint, {hash})){end}")
}

/// What ties a running statement to its Query Store query: its handle alone does not, as a
/// statement in two procedures and in a batch of its own is three queries with one handle.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StatementKey {
    /// The statement's handle and its batch's, as `0x…`.
    handle: String,
    batch: String,
    context_settings: i64,
    /// The procedure it stands in; 0 for a batch of its own.
    object: i64,
}

impl StatementKey {
    /// The query that gives the Query Store query of this statement in `db`: no row where the
    /// store does not have it (yet).
    pub fn query_text(&self, db: &str, server: Server) -> String {
        let with = [
            ("statement_sql_handle", self.handle.as_str()),
            ("statement_context_id", &self.context_settings.to_string()),
            ("objectid", &self.object.to_string()),
            ("sql_handle", self.batch.as_str()),
        ];
        fill(texts::WHICH_QUERY, db, server, &with)
    }
}

/// A request a sample saw: who runs it, what it waits for, and its statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub login: String,
    /// The login the session was opened with, where it runs as another one now.
    pub original_login: Option<String>,
    pub computer: Option<String>,
    pub program: Option<String>,
    pub address: Option<String>,
    /// What the application set with `SET CONTEXT_INFO`, as text.
    pub context: Option<String>,
    pub session: i64,
    /// How long the request has run, which is not the statement's time.
    pub request_ms: i64,
    pub wait: Option<String>,
    pub blocked_by: Option<String>,
    /// `None` where the server does not say which statement it is.
    pub key: Option<StatementKey>,
    pub statement: String,
}

impl Seen {
    /// A row of [`sample_text`], its cells as text; `None` for one without a login or a session.
    pub fn read(row: &[Option<String>]) -> Option<Seen> {
        let cell = |i: usize| row.get(i).cloned().flatten();
        // An unset `CONTEXT_INFO` reads as nothing, or as the zeros it is made of.
        let said = |i: usize| cell(i).map(|s| s.trim_matches(['\0', ' ']).to_string()).filter(|s| !s.is_empty());
        let num = |i: usize| cell(i).and_then(|n| n.parse::<i64>().ok());
        let handle = |i: usize| cell(i).filter(|h| is_handle(h));
        let login = cell(0)?;
        let key = match (handle(10), num(11), handle(12)) {
            (Some(handle), Some(context_settings), Some(batch)) => Some(StatementKey { handle, batch, context_settings, object: num(13).unwrap_or(0) }),
            _ => None,
        };
        Some(Seen {
            original_login: said(1).filter(|o| *o != login),
            login,
            computer: said(2),
            program: said(3),
            address: said(4),
            context: said(5),
            session: num(6)?,
            request_ms: num(7).unwrap_or(0),
            wait: said(8),
            blocked_by: said(9),
            key,
            statement: cell(14).unwrap_or_default(),
        })
    }
}

/// Whether `text` is a handle as the sample writes it, which goes into a query as it stands.
fn is_handle(text: &str) -> bool {
    text.strip_prefix("0x").is_some_and(|hex| !hex.is_empty() && hex.len() <= 128 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The Local table the `n`th watch of `db` keeps its samples in: `watch_shop_1`.
pub fn table_name(db: &str, n: usize) -> String {
    let plain: String = db.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).take(60).collect();
    format!("watch_{plain}_{n}")
}

/// The table with the statements of the watch whose samples are in `table`, each once.
pub fn texts_table(table: &str) -> String {
    format!("{table}_texts")
}

/// Who ran it, minute by minute, from the watch in Local's `table`: a chart.
pub fn over_time_text(table: &str) -> String {
    on_local(texts::WATCHED_OVER_TIME, table)
}

/// Who ran it in all, from the watch in Local's `table`.
pub fn in_total_text(table: &str) -> String {
    on_local(texts::WATCHED_IN_TOTAL, table)
}

/// Both, for one tab: the chart first, whose hint stands on the line under its statement, and
/// over it what a watch cannot see.
pub fn who_ran_text(table: &str) -> String {
    let over_time = over_time_text(table);
    let chart = over_time.replacen("\n-- render", ";\n-- render", 1);
    format!(
        "-- Seen once a second, so the seconds are estimates and a shorter run can be missed.\n\
         -- \"Catch every run\" in the menu of a query's row records each one that finishes.\n\
         {chart}\n\n{};\n",
        in_total_text(table)
    )
}

fn on_local(template: &str, table: &str) -> String {
    template.replace("{table}", &Engine::Sqlite.quote_ident(table))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_reads_no_query_store_and_one_query_by_its_hash() {
        let new = Server::new(16, 3);
        let all = sample_text("shop", None, new);
        assert!(!all.contains("query_store"), "{all}");
        assert!(all.contains("TOP (200)") && all.contains("DB_ID(N'shop')"));
        let one = sample_text("shop", Some(-7), new);
        assert!(one.ends_with("AND r.query_hash = CONVERT(binary(8), CONVERT(bigint, -7))\nORDER BY r.total_elapsed_time DESC"), "{one}");
        let few = sample_text("shop", None, Server { sees_waiting: false, ..Server::new(12, 5) });
        assert!(!few.contains("dm_os_waiting_tasks") && !few.contains("dm_exec_connections") && !few.contains("w.") && !few.contains("c.client"), "{few}");
        assert_eq!(few.matches('(').count(), few.matches(')').count());
    }

    fn row(cells: [&str; 15]) -> Vec<Option<String>> {
        cells.iter().map(|c| Some(c.to_string()).filter(|c| c != "NULL")).collect()
    }

    #[test]
    fn a_row_is_read_with_its_key() {
        let r = row([
            "web_app", "web_app", "PC-1", "shop.exe", "10.0.0.5", "user:17\0\0", "61", "1500", "LCK_M_X", "batch", "0x0A0B", "3", "0x02FF", "NULL", "SELECT 1",
        ]);
        let s = Seen::read(&r).unwrap();
        assert_eq!((s.login.as_str(), s.original_login.as_deref(), s.context.as_deref()), ("web_app", None, Some("user:17")));
        let key = s.key.unwrap();
        let sql = key.query_text("shop", Server::new(15, 3));
        assert!(sql.contains("qt.statement_sql_handle = 0x0A0B AND k.context_settings_id = 3"), "{sql}");
        assert!(sql.contains("k.object_id = 0 AND (k.batch_sql_handle IS NULL OR k.batch_sql_handle = 0x02FF)"), "{sql}");
        assert!(!sql.contains("variant"), "{sql}");
        // Nothing but a handle goes into the next query.
        let odd = row(["a", "b", "NULL", "NULL", "NULL", "NULL", "61", "1", "NULL", "NULL", "0x00; DROP TABLE t", "3", "0x02", "NULL", "x"]);
        let s = Seen::read(&odd).unwrap();
        assert_eq!((s.key, s.original_login.as_deref()), (None, Some("b")));
        assert_eq!(Seen::read(&row(["NULL"; 15])), None);
    }

    #[test]
    fn the_tables_on_local() {
        assert_eq!(table_name("My Shop.v2", 3), "watch_my_shop_v2_3");
        assert_eq!(texts_table("watch_shop_1"), "watch_shop_1_texts");
        assert!(over_time_text("watch_shop_1").contains("FROM watch_shop_1\n"));
        assert!(in_total_text("watch_shop_1").contains("FROM watch_shop_1\n"));
        // One tab runs both, and the first keeps its chart.
        let both = who_ran_text("watch_shop_1");
        let found = crate::query::batches(Engine::Sqlite, &both);
        assert_eq!(found.len(), 2, "{both}");
        let hints = crate::result::chart::Hints::new(Engine::Sqlite, &both).expect("a hint");
        assert!(hints.read(found[0].sql.clone()).is_some() && hints.read(found[1].sql.clone()).is_none(), "{both}");
    }
}
