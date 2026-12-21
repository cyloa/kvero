//! SQL Server's Query Store (PLAN-QUERY-STORE.md): the record the server keeps of every query it
//! ran, with its text, plans, time, CPU, reads and waits per interval. Here is what Kvero knows
//! of it without a server: the ready queries it offers ([`Preset`]), what is asked about one
//! query of a result's row ([`OneQuery`]), the scripts it writes for the user to run
//! ([`Script`]), what a server says of its store in words ([`Status`]), the queries of a watch
//! ([`watch`]), and what a statement in a tab reads of the store ([`read`]).
//!
//! Every text names its database, as the session it runs in may be in another one, and none has
//! a `DECLARE`, with which it would be no plain read and a production connection would ask
//! before each run. What a server's version does not have is left out of the text.

pub mod page;
mod read;
mod status;
mod texts;
pub mod watch;

pub use read::{InText, Named, OFFERED, Span, Unit, fragment, parameters_as_declare, range_of, reads, with_range};
pub use status::{Fix, Mode, Status, explain_refusal, is_missing_right};

use crate::driver::Engine;
use crate::sql::{Dialect, string_literal};

/// What of a server decides which text it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Server {
    /// The major version: 13 is SQL Server 2016, 16 is 2022. Azure's says 12 and means nothing.
    pub major: u32,
    /// Azure SQL Database, or the one in Microsoft Fabric: a database by itself, whose logins
    /// have no rights on a server.
    pub azure: bool,
    /// Azure's servers, which always have what the newest version has.
    pub current: bool,
    /// The login may read the sessions' connections and waiting tasks, or the server would
    /// refuse them. Azure SQL Database wants more for these two than for the requests on its
    /// small tiers, and elsewhere one right opens all.
    pub sees_waiting: bool,
    /// Which replica this server is of the database the texts are for, where it is in an
    /// availability group.
    pub replica: Replica,
}

/// Which replica of an availability group a server is of a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replica {
    /// The database is in no availability group, or that is not known (Azure SQL Database).
    Alone,
    Primary,
    /// A readable secondary: it shows the primary's store, and refuses every change to it.
    Secondary,
}

impl Server {
    /// The server whose `ProductMajorVersion` is `major` and `EngineEdition` is `edition`.
    pub fn new(major: u32, edition: u32) -> Server {
        // 5 is Azure SQL Database, 8 a managed instance, 12 a SQL database in Fabric.
        let azure = matches!(edition, 5 | 12);
        Server { major, azure, current: azure || edition == 8, sees_waiting: true, replica: Replica::Alone }
    }

    /// A server nobody asked yet: what every version has.
    pub fn unknown() -> Server {
        Server { major: 13, azure: false, current: false, sees_waiting: true, replica: Replica::Alone }
    }

    /// Whether a query can have variants, one per size of its parameter's result (2022).
    pub fn has_variants(self) -> bool {
        self.current || self.major >= 16
    }

    /// Whether the store keeps what queries wait for, and who forced a plan (2017).
    pub fn has_waits(self) -> bool {
        self.current || self.major >= 14
    }

    /// Whether the store keeps the numbers of each replica apart, by `replica_group_id` (2022).
    pub fn has_replica_groups(self) -> bool {
        self.current || self.major >= 16
    }

    /// Whether the texts tell replicas apart: the store keeps them apart, and the database is
    /// in an availability group. Elsewhere they would only add a column of nothing.
    pub fn replicas_apart(self) -> bool {
        self.has_replica_groups() && self.replica != Replica::Alone
    }

    /// What to check on the primary before enabling capture on readable secondaries.
    fn secondary_setup(self) -> String {
        let mut note = "First make sure Query Store is enabled in READ_WRITE mode on the primary.".to_string();
        if self.major == 16 && !self.current {
            note.push_str(
                "\nOn SQL Server 2022 this preview requires trace flag 12606 on the primary and all readable secondaries. It is unsupported in production.",
            );
        }
        note
    }

    /// Whether the right to look is the newer, smaller one (2022).
    fn has_performance_state(self) -> bool {
        self.current || self.major >= 16
    }
}

/// The store's replica groups by their number, as the texts name them: the four rows SQL Server
/// 2025 lists in `sys.query_store_replicas` (measured: the same on every replica, before and
/// after a failover). A group is a role, not a server: the secondaries of a database share one.
const REPLICA_GROUPS: [(i64, &str); 4] = [(1, "primary"), (2, "secondary"), (3, "geo secondary"), (4, "geo HA secondary")];

/// The number of the replica group a text calls `name` ([`REPLICA_GROUPS`], or `group 7`).
pub fn replica_group(name: &str) -> Option<i64> {
    let name = name.trim();
    match REPLICA_GROUPS.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)) {
        Some((id, _)) => Some(*id),
        None => name.strip_prefix("group ")?.parse().ok(),
    }
}

/// The name of the replica group in column `replica_group_id` of `alias`, in SQL.
fn replica_name(alias: &str) -> String {
    let column = format!("{alias}.replica_group_id");
    let whens: String = REPLICA_GROUPS.iter().map(|(id, name)| format!(" WHEN {id} THEN '{name}'")).collect();
    format!("CASE {column}{whens} ELSE 'group ' + CAST({column} AS varchar(20)) END")
}

/// Whether the server keeps no store for a database of this name: its `master` and `tempdb`.
pub fn keeps_none(database: &str) -> bool {
    ["master", "tempdb"].iter().any(|d| database.eq_ignore_ascii_case(d))
}

/// A ready query over a database's store, as the tree and the key's list offer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    Load,
    LoadByQuery,
    /// Only where replicas are told apart ([`Server::replicas_apart`]).
    LoadByReplica,
    Slowest,
    SlowestByCpu,
    SlowestByReads,
    SlowestByAverage,
    Slower,
    MoreThanOnePlan,
    SometimesSlow,
    Waits,
    WaitLongest,
    Failed,
    FirstSeen,
    ManyTexts,
    Forced,
    Recording,
    WhoNow,
}

impl Preset {
    /// All of them, in the order they are offered: when, what, why, who.
    pub const ALL: [Preset; 18] = [
        Preset::Load,
        Preset::LoadByQuery,
        Preset::LoadByReplica,
        Preset::Slowest,
        Preset::SlowestByCpu,
        Preset::SlowestByReads,
        Preset::SlowestByAverage,
        Preset::Slower,
        Preset::MoreThanOnePlan,
        Preset::SometimesSlow,
        Preset::Waits,
        Preset::WaitLongest,
        Preset::Failed,
        Preset::FirstSeen,
        Preset::ManyTexts,
        Preset::Forced,
        Preset::Recording,
        Preset::WhoNow,
    ];

    /// What it is called, in the lists and as its tab's name.
    pub fn title(self) -> &'static str {
        match self {
            Preset::Load => "Load over time",
            Preset::LoadByQuery => "Which queries make the load",
            Preset::LoadByReplica => "Load by replica",
            Preset::Slowest => "Slowest queries",
            Preset::SlowestByCpu => "Slowest queries by CPU",
            Preset::SlowestByReads => "Slowest queries by reads",
            Preset::SlowestByAverage => "Slowest queries by average",
            Preset::Slower => "Queries that got slower",
            Preset::MoreThanOnePlan => "Queries with more than one plan",
            Preset::SometimesSlow => "Queries that are sometimes slow",
            Preset::Waits => "What queries wait for",
            Preset::WaitLongest => "Queries that wait the longest",
            Preset::Failed => "Timeouts and errors",
            Preset::FirstSeen => "Queries seen for the first time",
            Preset::ManyTexts => "One query, many texts",
            Preset::Forced => "Forced plans",
            Preset::Recording => "Is Query Store recording?",
            Preset::WhoNow => "Who runs what now",
        }
    }

    /// The question it answers, beside its title.
    pub fn answers(self) -> &'static str {
        match self {
            Preset::Load => "When was the server busy?",
            Preset::LoadByQuery => "Which eight queries was that, hour by hour?",
            Preset::LoadByReplica => "How much of it ran on secondary replicas?",
            Preset::Slowest => "What takes the most time in total?",
            Preset::SlowestByCpu => "What uses the most CPU in total?",
            Preset::SlowestByReads => "What reads the most pages in total?",
            Preset::SlowestByAverage => "What takes the longest each time?",
            Preset::Slower => "The last 2 hours against the 7 days before",
            Preset::MoreThanOnePlan => "Where does the choice of plan cost time?",
            Preset::SometimesSlow => "Longest at least three times the average: parameters, locks",
            Preset::Waits => "Locks, reads, log, network, waiting for a CPU",
            Preset::WaitLongest => "Which query waits, and for what?",
            Preset::Failed => "Runs the client gave up on, or that failed",
            Preset::FirstSeen => "What did a release bring?",
            Preset::ManyTexts => "Which queries should have parameters?",
            Preset::Forced => "Does forcing still work?",
            Preset::Recording => "State, size, how far back it goes",
            Preset::WhoNow => "Login, program, computer, query, wait and who blocks it",
        }
    }

    /// Whether the key's list shows it, by what is known of the store: "Load by replica" only
    /// where the database is known to be in an availability group, as everywhere else it is
    /// refused for good. The others are greyed where they are refused, and say why.
    pub fn listed(self, status: Option<&Status>) -> bool {
        self != Preset::LoadByReplica || status.is_some_and(|s| s.server.replicas_apart())
    }

    /// Whether its result opens as a chart.
    pub fn has_chart(self) -> bool {
        matches!(self, Preset::Load | Preset::LoadByQuery | Preset::LoadByReplica | Preset::Waits)
    }

    /// Its text for database `db` on `server`.
    pub fn text(self, db: &str, server: Server) -> String {
        let ordered = |by: &str| {
            let total = "ORDER BY s.total_ms DESC";
            debug_assert!(texts::SLOWEST.contains(total));
            texts::SLOWEST.replace(total, by)
        };
        let by;
        let template = match self {
            Preset::Load => texts::LOAD,
            Preset::LoadByQuery => texts::LOAD_BY_QUERY,
            // All of it is about replicas: it keeps its lines, and is refused where they are not
            // told apart (`Status::refuses`).
            Preset::LoadByReplica => return fill_as(texts::LOAD_BY_REPLICA, db, server, &[], true),
            Preset::Slowest => texts::SLOWEST,
            Preset::SlowestByCpu => {
                by = ordered("ORDER BY s.cpu_ms DESC");
                &by
            }
            Preset::SlowestByReads => {
                by = ordered("ORDER BY s.pages DESC");
                &by
            }
            Preset::SlowestByAverage => {
                by = ordered("ORDER BY s.total_ms / s.runs DESC");
                &by
            }
            Preset::Slower => texts::SLOWER,
            Preset::MoreThanOnePlan => texts::MORE_THAN_ONE_PLAN,
            Preset::SometimesSlow => texts::SOMETIMES_SLOW,
            Preset::Waits => texts::WAITS,
            Preset::WaitLongest => texts::WAIT_LONGEST,
            Preset::Failed => texts::FAILED,
            Preset::FirstSeen => texts::FIRST_SEEN,
            Preset::ManyTexts => texts::MANY_TEXTS,
            Preset::Forced if server.replicas_apart() => texts::FORCED_BY_REPLICA,
            Preset::Forced => texts::FORCED,
            Preset::Recording => texts::RECORDING,
            Preset::WhoNow => return who(db, None, server),
        };
        fill(template, db, server, &[])
    }
}

/// What is asked about one query of the store, from a row of a result that names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OneQuery {
    History,
    Plans,
    WhoNow,
    LastSessions,
    /// What the event session of [`Script::Catch`] caught.
    Caught,
}

impl OneQuery {
    /// What its item of the row's menu is called.
    pub fn title(self) -> &'static str {
        match self {
            OneQuery::History => "History of this query",
            OneQuery::Plans => "Its plans",
            OneQuery::WhoNow => "Who runs it now",
            OneQuery::LastSessions => "Open sessions that sent it last",
            OneQuery::Caught => "What was caught",
        }
    }

    /// The name of the tab it opens for query `query`.
    pub fn tab_name(self, query: i64) -> String {
        match self {
            OneQuery::History => format!("Query {query}: history"),
            OneQuery::Plans => format!("Query {query}: plans"),
            OneQuery::WhoNow => format!("Query {query}: who runs it"),
            OneQuery::LastSessions => format!("Query {query}: who sent it last"),
            OneQuery::Caught => format!("Query {query}: caught"),
        }
    }

    /// Its text for query `query` of database `db` on `server`.
    pub fn text(self, db: &str, query: i64, server: Server) -> String {
        let query_text = query.to_string();
        let with = [("query", query_text.as_str())];
        match self {
            OneQuery::History => fill(texts::HISTORY, db, server, &with),
            OneQuery::Plans if server.replicas_apart() => fill(texts::PLANS_BY_REPLICA, db, server, &with),
            OneQuery::Plans => fill(texts::PLANS, db, server, &with),
            OneQuery::WhoNow => who(db, Some(query), server),
            OneQuery::LastSessions => fill(texts::LAST_SESSIONS, db, server, &with),
            OneQuery::Caught => {
                let name = session_name(db, query);
                let text = fill(texts::CAUGHT, db, server, &[("session_name", &national(&name))]);
                if server.azure { text.replace("sys.dm_xe_session", "sys.dm_xe_database_session") } else { text }
            }
        }
    }
}

/// What an empty answer to `sql` means where it is not what it looks like: no open session sent
/// the query's text last, which does not say that nobody ran it.
pub fn explain_nobody(sql: &str) -> Option<&'static str> {
    (sql.contains("most_recent_sql_handle") && reads(sql).is_some()).then_some(
        "Cannot tell who ran it: no open session sent this text last. A statement inside a procedure is never found this way, \
         nor one whose session has sent something else since or is closed.",
    )
}

/// A script that changes the server: written into a tab, for the user to read and run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    /// Switches the store on.
    SwitchOn,
    /// Lets a store set to read only record again.
    Record,
    /// Gives the store `mb` megabytes.
    MoreRoom { mb: i64 },
    /// The event session that catches every run of query `query`, whose hash is `hash`.
    Catch { query: i64, hash: i64 },
    /// Forces plan `plan` of query `query`; for the replica group `replica` where it is given
    /// and not the primary's (1), which is the one without.
    Force { query: i64, plan: i64, replica: Option<i64> },
    /// Ends that, for the same replica group: each group's forcing ends on its own (measured).
    StopForcing { query: i64, plan: i64, replica: Option<i64> },
}

impl Script {
    /// The name of the tab it is written into.
    pub fn tab_name(self) -> String {
        match self {
            Script::SwitchOn => "Switch Query Store on".to_string(),
            Script::Record => "Let Query Store record".to_string(),
            Script::MoreRoom { .. } => "More room for Query Store".to_string(),
            Script::Catch { query, .. } => format!("Query {query}: catch every run"),
            Script::Force { query, replica, .. } => format!("Query {query}: force a plan{}", for_group(replica)),
            Script::StopForcing { query, replica, .. } => format!("Query {query}: stop forcing{}", for_group(replica)),
        }
    }

    /// Its text for database `db` on `server`. A secondary replica refuses every change to the
    /// store (errors 1468 and 12446, measured), so there the text says to run it on the primary;
    /// switching on there means switching on for the secondaries, which the primary does.
    pub fn text(self, db: &str, server: Server) -> String {
        let text = self.statement(db, server);
        match self {
            _ if server.replica != Replica::Secondary => text,
            // An event session belongs to the server, which a secondary is too.
            Script::Catch { .. } => text,
            Script::SwitchOn => {
                let setup = server.secondary_setup().replace('\n', "\n-- ");
                format!("-- Run this on the primary replica to enable recording on readable secondaries.\n-- {setup}\n{text}")
            }
            _ => format!("-- This server is a secondary replica of the database, which refuses this: run it on the primary replica.\n{text}"),
        }
    }

    /// The statement of [`Script::text`].
    fn statement(self, db: &str, server: Server) -> String {
        let ids = |query: i64, plan: i64| (query.to_string(), plan.to_string());
        match self {
            Script::SwitchOn if server.replica == Replica::Secondary => fill(texts::SWITCH_ON_FOR_SECONDARY, db, server, &[]),
            Script::SwitchOn => fill(texts::SWITCH_ON, db, server, &[]),
            Script::Record => fill(texts::RECORD, db, server, &[]),
            Script::MoreRoom { mb } => fill(texts::MORE_ROOM, db, server, &[("mb", &mb.to_string())]),
            Script::Catch { query, hash } => {
                let session = Engine::Mssql.quote(&session_name(db, query));
                let text = fill(texts::CATCH, db, server, &[("query", &query.to_string()), ("hash", &hash.to_string()), ("session", &session)]);
                if server.azure { text.replace(" ON SERVER", " ON DATABASE") } else { text }
            }
            Script::Force { query, plan, replica } => {
                let (query, plan) = ids(query, plan);
                fill(texts::FORCE, db, server, &[("query", &query), ("plan", &plan)]) + &group_argument(replica)
            }
            Script::StopForcing { query, plan, replica } => {
                let (query, plan) = ids(query, plan);
                fill(texts::UNFORCE, db, server, &[("query", &query), ("plan", &plan)]) + &group_argument(replica)
            }
        }
    }
}

/// A replica group other than the primary's: the one forcing is for.
fn other_group(replica: Option<i64>) -> Option<i64> {
    replica.filter(|&g| g != 1)
}

/// The argument of a forcing procedure that names replica group `replica`, where it is not the
/// primary's.
fn group_argument(replica: Option<i64>) -> String {
    other_group(replica).map(|g| format!(", @replica_group_id = {g}")).unwrap_or_default()
}

/// The end of a script's tab name for replica group `replica`: " for the secondary".
fn for_group(replica: Option<i64>) -> String {
    match other_group(replica) {
        Some(g) => match REPLICA_GROUPS.iter().find(|(id, _)| *id == g) {
            Some((_, name)) => format!(" for the {name}"),
            None => format!(" for group {g}"),
        },
        None => String::new(),
    }
}

/// The query that gives a query's hash (as a `bigint`) and how many variants it has.
pub fn hash_text(db: &str, query: i64, server: Server) -> String {
    fill(texts::HASH, db, server, &[("query", &query.to_string())])
}

/// What [`hash_text`] gives of a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryHash {
    /// Its `query_hash` as a `bigint`, which its variants share.
    pub hash: i64,
    /// How many variants the server made of it; more than none for a variant too.
    pub variants: i64,
}

impl QueryHash {
    /// The answer's rows, as text; `None` for a query the store does not have.
    pub fn read(rows: &[Vec<Option<String>>]) -> Option<QueryHash> {
        let row = rows.first()?;
        let num = |i: usize| row.get(i).and_then(|c| c.as_deref()).and_then(|n| n.parse::<i64>().ok());
        Some(QueryHash { hash: num(0)?, variants: num(1).unwrap_or(0) })
    }
}

/// "Who runs what now" in `db`, or who runs `query` there, in any of its variants: for the number
/// of a variant too, as the runs are told as the query's, and a watch sees them all.
fn who(db: &str, query: Option<i64>, server: Server) -> String {
    let text = fill(texts::WHO, db, server, &[]);
    let text = if server.sees_waiting { text } else { without_waiting(&text) };
    match query {
        Some(q) => {
            let end = "\nORDER BY r.total_elapsed_time DESC";
            debug_assert!(text.ends_with(end));
            let body = text.strip_suffix(end).unwrap_or(&text);
            let number = q.to_string();
            let its = if server.has_variants() { fill(texts::ITS_QUERY, db, server, &[("query", &number)]) } else { number };
            format!("{body} AND q.query_id = {its}{end}")
        }
        None => text,
    }
}

/// A text over the running requests without the two views that a login of Azure SQL Database
/// may not read on the small tiers: no address, and who blocks a parallel query is not known.
fn without_waiting(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_waiting = false;
    for line in text.lines() {
        if line.contains("sys.dm_exec_connections") {
            continue;
        }
        // The waiting tasks are a subquery over a few lines, closed by its alias.
        if line.starts_with("OUTER APPLY (SELECT TOP (1) o.blocking_session_id") {
            in_waiting = true;
        }
        if in_waiting {
            in_waiting = !line.ends_with(") AS w");
            continue;
        }
        out.push(
            line.replace("c.client_net_address AS address", "CAST(NULL AS varchar(48)) AS address")
                .replace("COALESCE(w.wait_type, r.wait_type)", "r.wait_type")
                .replace("COALESCE(w.blocking_session_id, NULLIF(r.blocking_session_id, 0))", "NULLIF(r.blocking_session_id, 0)"),
        );
    }
    out.join("\n")
}

/// The longest name the server takes.
const NAME_CHARS: usize = 128;

/// The name of the event session that catches query `query` of `db`. On one line, as the script
/// names it in a comment too.
fn session_name(db: &str, query: i64) -> String {
    let end = format!(" query {query}");
    let room = NAME_CHARS - "kvero ".len() - end.len();
    let db: String = db.chars().map(|c| if c.is_control() { ' ' } else { c }).take(room).collect();
    format!("kvero {db}{end}")
}

/// `text` as a string of SQL Server's that keeps every character.
fn national(text: &str) -> String {
    let s = string_literal(Dialect::Mssql, text);
    if s.starts_with('\'') { format!("N{s}") } else { s }
}

/// `template` for database `db` on `server`: `{db}` is its name quoted, `{name}` its name as a
/// string, the others what `with` says. The template is read once from its start, so a brace in
/// a name is the name's. Where queries have no variants, the lines that read them are left out,
/// and a query is its own parent; where the store does not say who forced a plan, that column
/// is. Where replicas are not told apart ([`Server::replicas_apart`]) the lines about them are
/// left out: those that name a replica or the secondaries.
fn fill(template: &str, db: &str, server: Server, with: &[(&str, &str)]) -> String {
    fill_as(template, db, server, with, server.replicas_apart())
}

/// [`fill`], keeping the lines about replicas where `replicas` says so. `{replica rs}` is the
/// name of the replica group in `rs.replica_group_id`.
fn fill_as(template: &str, db: &str, server: Server, with: &[(&str, &str)], replicas: bool) -> String {
    let about_replicas = |l: &str| l.contains("replica") || l.contains("secondaries");
    let kept = |l: &&str| (server.has_variants() || !l.contains("query_store_query_variant")) && (replicas || !about_replicas(l));
    let mut t = String::with_capacity(template.len() + 64);
    for (i, line) in template.lines().filter(kept).enumerate() {
        if i > 0 {
            t.push('\n');
        }
        t.push_str(line);
    }
    if !server.has_variants() {
        for own in ["p.query_id", "k.query_id"] {
            t = t.replace(&format!("COALESCE(v.parent_query_id, {own})"), own);
        }
    }
    if !server.has_waits() {
        t = t.replace(" p.plan_forcing_type_desc AS forced_by,", "");
    }
    let mut out = String::with_capacity(t.len() + 64);
    let mut rest = t.as_str();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(len) = rest[open..].find('}') else { break };
        let key = &rest[open + 1..open + len];
        match key {
            "db" => out.push_str(&Engine::Mssql.quote(db)),
            "name" => out.push_str(&national(db)),
            _ if key.starts_with("replica ") => out.push_str(&replica_name(&key["replica ".len()..])),
            _ => match with.iter().find(|(k, _)| *k == key) {
                Some((_, v)) => out.push_str(v),
                None => debug_assert!(false, "nothing is given for {{{key}}}"),
            },
        }
        rest = &rest[open + len + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
