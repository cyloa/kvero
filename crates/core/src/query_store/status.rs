//! What a server says of a database's Query Store, in words: whether it records, how far back it
//! goes, what this login may read of it, and what a refusal of the server means.

use super::{OneQuery, Preset, Replica, Script, Server, fill, fill_as, texts};

/// Whether the store records, and if not, why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The server is older than SQL Server 2016, which brought the store.
    Absent,
    Off,
    Recording,
    /// Set to read only.
    ReadOnly,
    /// It should record and does not: the bits of `readonly_reason`, several at once.
    Stopped(i64),
    /// The server found it damaged.
    Error,
    /// A secondary replica that records its runs into the primary's store
    /// (`READ_CAPTURE_SECONDARY`).
    SecondaryOnly,
    /// A state no documentation names.
    Other(String),
}

/// The bits of `readonly_reason`, in the order they are told, and what each means. The store
/// reaching its own size is told apart, with the sizes ([`Status::line`]).
const REASONS: [(i64, &str); 7] = [
    (1, "the database is read only"),
    (2, "the database is in single-user mode"),
    (4, "the database is in emergency mode"),
    (8, "this is a secondary replica"),
    (0x2_0000, "more different queries than its memory takes"),
    (0x4_0000, "too many different queries at once, for the moment"),
    (0x8_0000, "the database is at its largest size"),
];

/// The bit of `readonly_reason` for a store that is full.
const FULL: i64 = 0x1_0000;

/// The bit of `readonly_reason` for a secondary replica: there whether it records or not, with
/// the primary's store on (measured on 2025). Where it is missing, [`Status::group`] still tells.
const SECONDARY: i64 = 8;

/// The script that helps where the store does not record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fix {
    /// The line that offers it.
    pub label: &'static str,
    pub script: Script,
}

/// What a server says of one database's store, and of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// The database it is about, by its name, which every text needs.
    pub database: String,
    pub mode: Mode,
    pub used_mb: i64,
    pub max_mb: i64,
    /// It records the queries it knows and no new ones (`QUERY_CAPTURE_MODE = NONE`).
    pub no_new: bool,
    pub server: Server,
    /// The login may read the store.
    pub may_read: bool,
    /// The login sees what other sessions run.
    pub may_see_others: bool,
    /// How many hours back the oldest interval starts; `None` while there is none, and where the
    /// login may not read it.
    pub oldest_hours: Option<i64>,
    /// When the newest interval ended, UTC, as `2026-12-18 14:00`.
    pub newest: Option<String>,
    /// How many minutes an interval is long, over which the store adds up a plan's runs.
    pub interval_minutes: Option<u32>,
}

impl Status {
    /// The query that asks for `db`'s state, the version and this login's rights
    /// ([`Status::read`] reads its row); every login may ask it.
    pub fn state_text(db: &str) -> String {
        fill(texts::STATE, db, Server::unknown(), &[])
    }

    /// The query that asks how far `db`'s store reaches ([`Status::reach`] reads its row);
    /// refused without the right to read the store.
    pub fn reach_text(db: &str) -> String {
        fill(texts::REACH, db, Server::unknown(), &[])
    }

    /// Whether which replica this server is is still to be asked with [`Status::group_text`]: a
    /// primary never says so in its state, and a secondary not always. Azure SQL Database is not
    /// asked, as nothing has run there yet.
    pub fn asks_group(&self) -> bool {
        self.mode != Mode::Absent && self.server.has_replica_groups() && !self.server.azure && self.server.replica == Replica::Alone
    }

    /// The query that asks which replica of an availability group this server is of `db`
    /// ([`Status::group`] reads its row); every login that sees the database may ask it.
    pub fn group_text(db: &str) -> String {
        fill_as(texts::GROUP, db, Server::unknown(), &[], true)
    }

    /// Takes in the row of [`Status::group_text`]. What the state said stands; an answer the
    /// server could not give leaves the database alone.
    pub fn group(&mut self, row: &[Option<String>]) {
        if self.server.replica != Replica::Alone {
            return;
        }
        self.server.replica = match row.first().and_then(Option::as_deref) {
            Some("1") => Replica::Primary,
            Some("2") => Replica::Secondary,
            _ => Replica::Alone,
        };
    }

    /// Whether this server is a secondary replica of the database.
    fn on_secondary(&self) -> bool {
        self.server.replica == Replica::Secondary
    }

    /// A server that has no Query Store, asked about `database`.
    pub fn absent(database: &str) -> Status {
        Status {
            database: database.to_string(),
            mode: Mode::Absent,
            used_mb: 0,
            max_mb: 0,
            no_new: false,
            server: Server::unknown(),
            may_read: false,
            may_see_others: false,
            oldest_hours: None,
            newest: None,
            interval_minutes: None,
        }
    }

    /// The row of [`Status::state_text`] for `database`, its cells as text.
    pub fn read(database: &str, row: &[Option<String>]) -> Status {
        let text = |i: usize| row.get(i).and_then(Option::as_deref).unwrap_or_default();
        let num = |i: usize| text(i).parse::<i64>().unwrap_or(0);
        let small = |i: usize| u32::try_from(num(i)).unwrap_or(0);
        let mut server = Server::new(small(7), small(8));
        let (state, wanted) = (text(0), text(1));
        // A secondary that records says so in its state too. Azure SQL Database stays alone, as
        // the texts for replicas have not run there (PLAN-QUERY-STORE.md section 14).
        if !server.azure && (num(2) & SECONDARY != 0 || state == "READ_CAPTURE_SECONDARY") {
            server.replica = Replica::Secondary;
        }
        let mode = match state {
            "OFF" => Mode::Off,
            "READ_WRITE" => Mode::Recording,
            "READ_ONLY" if wanted == "READ_ONLY" || num(2) == 0 => Mode::ReadOnly,
            "READ_ONLY" => Mode::Stopped(num(2)),
            "ERROR" => Mode::Error,
            "READ_CAPTURE_SECONDARY" => Mode::SecondaryOnly,
            other => Mode::Other(other.to_string()),
        };
        let may_read = num(9) == 1;
        Status {
            database: database.to_string(),
            mode,
            used_mb: num(3),
            max_mb: num(4),
            no_new: text(5) == "NONE",
            server,
            may_read,
            // Azure SQL Database knows no rights on a server: the one on the database shows
            // every session of it.
            may_see_others: if server.azure { may_read } else { num(10) == 1 },
            oldest_hours: None,
            newest: None,
            interval_minutes: Some(small(11)).filter(|m| *m > 0),
        }
    }

    /// Takes in the row of [`Status::reach_text`].
    pub fn reach(&mut self, row: &[Option<String>]) {
        let cell = |i: usize| row.get(i).cloned().flatten();
        self.oldest_hours = cell(0).and_then(|h| h.parse().ok());
        self.newest = cell(1);
    }

    /// The state on one line: "Recording, 30 days".
    pub fn line(&self) -> String {
        match &self.mode {
            Mode::Absent => "Needs SQL Server 2016 or later".to_string(),
            Mode::Off if self.on_secondary() => "Off for secondary replicas".to_string(),
            Mode::Off => "Off".to_string(),
            Mode::Error => "Not recording: damaged".to_string(),
            Mode::ReadOnly => "Set to read only".to_string(),
            Mode::Stopped(reason) => {
                let mut said: Vec<String> = Vec::new();
                if reason & FULL != 0 {
                    said.push(format!("full ({} of {} MB)", thousands(self.used_mb), thousands(self.max_mb)));
                }
                said.extend(REASONS.iter().filter(|(bit, _)| reason & bit != 0).map(|(_, why)| why.to_string()));
                if said.is_empty() {
                    said.push(format!("reason {reason}"));
                }
                // That it does not record comes first, then why: the tree cuts the end off.
                format!("Not recording: {}{}", said.join("; "), self.newest.as_ref().map(|t| format!(", since {t} UTC")).unwrap_or_default())
            }
            Mode::Other(state) => format!("State {state}"),
            // What is recorded cannot be read: said before how it is recorded.
            Mode::Recording | Mode::SecondaryOnly if !self.may_read => "No right to read it".to_string(),
            Mode::Recording if self.no_new => format!("Recording no new queries, {}", self.reaches()),
            Mode::Recording => format!("Recording, {}", self.reaches()),
            Mode::SecondaryOnly => format!("Recording, a secondary replica, {}", self.reaches()),
        }
    }

    /// Whether it stopped recording though it is to record: the tree marks its line.
    pub fn warns(&self) -> bool {
        matches!(self.mode, Mode::Stopped(_) | Mode::Error)
    }

    /// How far back it goes.
    fn reaches(&self) -> String {
        match self.oldest_hours {
            None => "nothing yet".to_string(),
            Some(h) if h < 2 => "since the last hour".to_string(),
            Some(h) if h < 48 => format!("{h} hours"),
            Some(h) => format!("{} days", h / 24),
        }
    }

    /// What there is to say beyond the line, if anything: what the state means, and what helps.
    pub fn more(&self) -> Option<String> {
        let state = match &self.mode {
            Mode::Off if self.on_secondary() && !self.server.has_replica_groups() => {
                Some("This server is a secondary replica of the database. Secondary replicas record nothing before SQL Server 2022.".to_string())
            }
            Mode::Off if self.on_secondary() => {
                Some(format!("This server is a secondary replica. Enable recording for readable secondaries on the primary. {}", self.server.secondary_setup()))
            }
            Mode::SecondaryOnly => Some(
                "This server is a secondary replica: it shows the primary's store, with the numbers of every replica. Its own runs show \
                 once they have gone to the primary and back, up to two minutes later, and in trials some never came. Every change to \
                 the store, forcing a plan too, is made on the primary."
                    .to_string(),
            ),
            Mode::Recording if self.server.replicas_apart() => Some(
                "The database is in an availability group. \"Load by replica\", the slowest queries' percent_on_secondaries, a query's \
                 history and its plans tell the replicas apart; the other questions add them together."
                    .to_string(),
            ),
            Mode::Off if self.oldest_hours.is_some() => Some("Nothing new is recorded. What was recorded before can still be read.".to_string()),
            Mode::Off => Some("The server keeps no record of this database's queries until Query Store is switched on.".to_string()),
            Mode::Stopped(r) if r & 0x4_0000 != 0 && r & FULL == 0 => {
                Some("It records again by itself once what it holds in memory is written to disk. More room does not help.".to_string())
            }
            Mode::Error => Some(
                "The server's advice: run sys.sp_query_store_consistency_check in this database (SQL Server 2017 and later), and if that does not \
                 help, clear the store, which loses what it recorded."
                    .to_string(),
            ),
            _ => None,
        };
        let rights = (!matches!(self.mode, Mode::Absent)).then(|| self.missing_rights()).flatten();
        match (state, rights) {
            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
            (a, b) => a.or(b),
        }
    }

    /// The rights this login lacks, and how an administrator gives them.
    fn missing_rights(&self) -> Option<String> {
        if !self.may_read {
            let right = database_right(self.server);
            return Some(format!("Reading it needs {right}, which an administrator gives in this database: GRANT {right} TO [user]"));
        }
        if !self.may_see_others {
            let right = server_right(self.server);
            return Some(format!("Seeing who runs a query needs {right}, which an administrator gives: GRANT {right} TO [login]"));
        }
        None
    }

    /// The script that would make it record, where there is one.
    pub fn fix(&self) -> Option<Fix> {
        match self.mode {
            Mode::Off if self.on_secondary() && !self.server.has_replica_groups() => None,
            Mode::Off if self.on_secondary() => Some(Fix { label: "Write the script for the primary", script: Script::SwitchOn }),
            Mode::Off => Some(Fix { label: "Write the script that switches it on", script: Script::SwitchOn }),
            Mode::ReadOnly => Some(Fix { label: "Write the script that lets it record", script: Script::Record }),
            Mode::Stopped(r) if r & FULL != 0 => {
                let mb = self.max_mb.saturating_mul(2).max(1000);
                Some(Fix { label: "Write the script for more room", script: Script::MoreRoom { mb } })
            }
            _ => None,
        }
    }

    /// Whether something it keeps from the user can be otherwise a moment later: the store was
    /// switched on and has recorded since, or an administrator gave a right. What the server's
    /// version lacks stays.
    pub fn may_change(&self) -> bool {
        let rights = self.may_read && self.may_see_others && self.server.sees_waiting;
        self.mode != Mode::Absent && (self.mode != Mode::Recording || self.oldest_hours.is_none() || !rights)
    }

    /// Why this server cannot run `preset` for this login, if it cannot.
    pub fn refuses(&self, preset: Preset) -> Option<String> {
        if self.mode == Mode::Absent {
            return Some("needs SQL Server 2016 or later".to_string());
        }
        if !self.may_read {
            return Some(format!("needs the right {}", database_right(self.server)));
        }
        match preset {
            Preset::WhoNow => (!self.may_see_others).then(|| format!("needs the right {}", server_right(self.server))),
            Preset::Recording => None,
            Preset::Waits | Preset::WaitLongest if !self.server.has_waits() => Some("needs SQL Server 2017 or later".to_string()),
            Preset::LoadByReplica if !self.server.has_replica_groups() => Some("needs SQL Server 2022 or later".to_string()),
            Preset::LoadByReplica if !self.server.replicas_apart() => Some("the database is in no availability group".to_string()),
            _ if self.oldest_hours.is_none() => Some("nothing is recorded yet".to_string()),
            _ => None,
        }
    }

    /// Why this login cannot watch who runs one query, or all that runs in the database: all of
    /// it needs no right to read the store.
    pub fn refuses_watch(&self, one: bool) -> Option<String> {
        match self.mode {
            Mode::Absent => self.refuses(Preset::WhoNow),
            _ if one => self.refuses(Preset::WhoNow),
            _ => (!self.may_see_others).then(|| format!("needs the right {}", server_right(self.server))),
        }
    }

    /// Why the server or the login cannot answer `which` about one query, if it cannot.
    pub fn refuses_one(&self, which: OneQuery) -> Option<String> {
        match which {
            OneQuery::WhoNow => self.refuses(Preset::WhoNow),
            OneQuery::LastSessions => self.refuses(Preset::WhoNow).or_else(|| {
                let shown = self.server.sees_waiting;
                (!shown).then(|| "needs the server's administrator, or the role ##MS_ServerStateReader##".to_string())
            }),
            OneQuery::History | OneQuery::Plans | OneQuery::Caught => self.refuses(Preset::Recording),
        }
    }
}

/// The right to read the store of a database.
fn database_right(server: Server) -> &'static str {
    if server.has_performance_state() { "VIEW DATABASE PERFORMANCE STATE" } else { "VIEW DATABASE STATE" }
}

/// The right to see what other sessions run.
fn server_right(server: Server) -> &'static str {
    match server {
        Server { azure: true, .. } => "VIEW DATABASE STATE",
        s if s.has_performance_state() => "VIEW SERVER PERFORMANCE STATE",
        _ => "VIEW SERVER STATE",
    }
}

/// Whether the server's error `number` says that the login lacks a right, or is no user of the
/// database: asking again changes nothing, unlike after a deadlock or a lock that was held.
pub fn is_missing_right(number: i64) -> bool {
    matches!(number, 229 | 230 | 262 | 297 | 300 | 916)
}

/// What the server's refusal `number` with `message` means, for a statement that reads the store
/// or who runs a query: the missing right, and how an administrator gives it. The message names
/// the right as this version calls it. `None` for any other error.
pub fn explain_refusal(number: i64, message: &str, azure: bool) -> Option<String> {
    let right = |fallback: &str| {
        let words = ["VIEW DATABASE PERFORMANCE STATE", "VIEW DATABASE STATE", "VIEW SERVER PERFORMANCE STATE", "VIEW SERVER STATE"];
        words.into_iter().find(|w| message.contains(w)).unwrap_or(fallback).to_string()
    };
    match number {
        262 | 300 if azure && right("").contains("SERVER") => Some(
            "Your login may not see other sessions' addresses and what they wait for here. On this tier of Azure SQL Database it needs to be the \
             server's administrator, or a member of the role ##MS_ServerStateReader##."
                .to_string(),
        ),
        262 => {
            let right = right("VIEW DATABASE STATE");
            Some(format!("Your login may not read this database's Query Store. An administrator gives the right in the database: GRANT {right} TO [user]"))
        }
        300 => {
            let right = right("VIEW SERVER STATE");
            Some(format!(
                "Your login sees its own sessions only, so who runs a query cannot be told. An administrator gives the right: GRANT {right} TO [login]"
            ))
        }
        _ => None,
    }
}

/// `n` with a comma between its thousands.
fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: &str, wanted: &str, reason: i64, edition: i64, rights: [Option<i64>; 2]) -> Vec<Option<String>> {
        let major = if edition == 5 { 12 } else { 16 };
        let s = |v: String| Some(v);
        vec![
            s(state.into()),
            s(wanted.into()),
            s(reason.to_string()),
            s("1000".into()),
            s("1000".into()),
            s("AUTO".into()),
            s("30".into()),
            s(major.to_string()),
            s(edition.to_string()),
            rights[0].map(|r| r.to_string()),
            rights[1].map(|r| r.to_string()),
        ]
    }

    fn status(state: &str, wanted: &str, reason: i64) -> Status {
        let mut s = Status::read("shop", &row(state, wanted, reason, 3, [Some(1), Some(1)]));
        s.reach(&[Some("726".into()), Some("2026-12-18 14:00".into())]);
        s
    }

    #[test]
    fn each_state_in_words() {
        let line = |state: &str, wanted: &str, reason: i64| status(state, wanted, reason).line();
        assert_eq!(line("READ_WRITE", "READ_WRITE", 0), "Recording, 30 days");
        assert_eq!(line("OFF", "OFF", 0), "Off");
        assert_eq!(line("READ_ONLY", "READ_ONLY", 0), "Set to read only");
        assert_eq!(line("READ_ONLY", "READ_WRITE", 65536), "Not recording: full (1,000 of 1,000 MB), since 2026-12-18 14:00 UTC");
        // The reason is a set of bits.
        assert_eq!(line("READ_ONLY", "READ_WRITE", 9), "Not recording: the database is read only; this is a secondary replica, since 2026-12-18 14:00 UTC");
        assert!(line("READ_ONLY", "READ_WRITE", 262144).starts_with("Not recording: too many different queries at once, for the moment, since"));
        assert!(line("READ_ONLY", "READ_WRITE", 1 << 30).starts_with("Not recording: reason 1073741824, "));
        assert_eq!(line("ERROR", "READ_WRITE", 0), "Not recording: damaged");
        // Marked where it should record and does not: not where it is switched off.
        let warns = |state: &str, wanted: &str, reason: i64| status(state, wanted, reason).warns();
        assert!(warns("READ_ONLY", "READ_WRITE", 65536) && warns("ERROR", "READ_WRITE", 0));
        assert!(!warns("READ_WRITE", "READ_WRITE", 0) && !warns("OFF", "OFF", 0) && !warns("READ_ONLY", "READ_ONLY", 0));
        assert_eq!(Status::absent("shop").line(), "Needs SQL Server 2016 or later");
    }

    #[test]
    fn how_far_back_it_goes() {
        let mut s = status("READ_WRITE", "READ_WRITE", 0);
        for (hours, want) in
            [(None, "Recording, nothing yet"), (Some(0), "Recording, since the last hour"), (Some(30), "Recording, 30 hours"), (Some(48), "Recording, 2 days")]
        {
            s.oldest_hours = hours;
            assert_eq!(s.line(), want);
        }
    }

    /// A secondary says so in `readonly_reason`, whether it records or not, and in its state where
    /// it records; the primary is found by the question of the group, asked only where it can tell
    /// something.
    #[test]
    fn a_replica_of_an_availability_group() {
        let off = status("OFF", "OFF", 8);
        assert_eq!(off.server.replica, Replica::Secondary);
        assert_eq!(off.line(), "Off for secondary replicas");
        let note = off.more().unwrap();
        assert!(note.contains("READ_WRITE") && note.contains("trace flag 12606") && note.contains("unsupported in production"), "{note}");
        let fix = off.fix().unwrap();
        assert_eq!(fix.label, "Write the script for the primary");
        assert!(fix.script.text("shop", off.server).contains("FOR SECONDARY SET QUERY_STORE = ON"));
        let mut older = off.clone();
        older.server.major = 15;
        assert_eq!((older.fix(), older.more().unwrap().contains("nothing before SQL Server 2022")), (None, true));

        let recording = status("READ_CAPTURE_SECONDARY", "READ_CAPTURE_SECONDARY", 8);
        assert_eq!(recording.line(), "Recording, a secondary replica, 30 days");
        assert!(recording.more().unwrap().contains("shows the primary's store"));
        assert!(!recording.asks_group());
        let without_bit = status("READ_CAPTURE_SECONDARY", "READ_CAPTURE_SECONDARY", 0);
        assert_eq!((without_bit.server.replica, without_bit.asks_group()), (Replica::Secondary, false));
        // What the state said stands.
        let mut said = status("OFF", "OFF", 8);
        said.group(&[Some("1".into())]);
        assert_eq!(said.server.replica, Replica::Secondary);

        let mut primary = status("READ_WRITE", "READ_WRITE", 0);
        assert!(primary.asks_group());
        assert_eq!(primary.refuses(Preset::LoadByReplica).as_deref(), Some("the database is in no availability group"));
        assert_eq!(primary.more(), None);
        primary.group(&[Some("0".into())]);
        assert_eq!(primary.server.replica, Replica::Alone);
        primary.group(&[Some("1".into())]);
        assert_eq!(primary.server.replica, Replica::Primary);
        assert_eq!(primary.refuses(Preset::LoadByReplica), None);
        assert!(primary.more().unwrap().contains("Load by replica"));
        assert!(Status::group_text("my ]shop").ends_with("WHERE d.name = N'my ]shop'"), "{}", Status::group_text("my ]shop"));
        assert!(Status::group_text("shop").contains("AS role"), "every line is kept: {}", Status::group_text("shop"));

        // A secondary whose state does not say so is found by the question too, and its scripts
        // go to the primary.
        let mut secondary = status("OFF", "OFF", 0);
        assert!(secondary.asks_group());
        secondary.group(&[Some("2".into())]);
        assert_eq!((secondary.server.replica, secondary.line().as_str()), (Replica::Secondary, "Off for secondary replicas"));
        assert!(secondary.fix().unwrap().script.text("shop", secondary.server).starts_with("-- Run this on the primary replica"));
        let force = Script::Force { query: 42, plan: 7, replica: None }.text("shop", secondary.server);
        assert!(force.starts_with("-- This server is a secondary replica"), "{force}");
        // An answer the server could not give leaves it alone.
        let mut unsure = status("READ_WRITE", "READ_WRITE", 0);
        unsure.group(&[None]);
        unsure.group(&[]);
        assert_eq!(unsure.server.replica, Replica::Alone);

        // Before 2022 the store has no groups to ask about, and Azure SQL Database is not asked.
        let mut old = status("READ_WRITE", "READ_WRITE", 0);
        old.server.major = 15;
        assert!(!old.asks_group());
        assert_eq!(old.refuses(Preset::LoadByReplica).as_deref(), Some("needs SQL Server 2022 or later"));
        let azure = Status::read("shop", &row("READ_WRITE", "READ_WRITE", 0, 5, [Some(1), Some(1)]));
        assert!(!azure.asks_group());
        // Nor is one of its replicas told apart by its state: the texts for replicas have not
        // run there.
        for (state, reason) in [("READ_ONLY", 8), ("READ_CAPTURE_SECONDARY", 8), ("READ_CAPTURE_SECONDARY", 0)] {
            let replica = Status::read("shop", &row(state, "READ_WRITE", reason, 5, [Some(1), Some(1)]));
            assert_eq!((replica.server.replica, replica.server.replicas_apart(), replica.asks_group()), (Replica::Alone, false, false), "{state} {reason}");
            assert!(!Preset::Slowest.text("shop", replica.server).contains("secondaries"));
        }
    }

    /// A script is offered only where it helps: more room not for a store whose memory is full.
    #[test]
    fn a_script_where_one_helps() {
        let fix = |state: &str, wanted: &str, reason: i64| status(state, wanted, reason).fix().map(|f| f.script);
        assert_eq!(fix("OFF", "OFF", 0), Some(Script::SwitchOn));
        assert_eq!(fix("READ_ONLY", "READ_ONLY", 0), Some(Script::Record));
        assert_eq!(fix("READ_ONLY", "READ_WRITE", 65536), Some(Script::MoreRoom { mb: 2000 }));
        assert_eq!(fix("READ_ONLY", "READ_WRITE", 262144), None);
        assert_eq!(fix("READ_ONLY", "READ_WRITE", 8), None);
        assert_eq!(fix("READ_WRITE", "READ_WRITE", 0), None);
    }

    /// Without the right to read, nothing is offered and the line says so; without the server's,
    /// only who runs what is missing. Azure has no rights on a server to ask for.
    #[test]
    fn missing_rights_grey_what_needs_them() {
        let none = Status::read("shop", &row("READ_WRITE", "READ_WRITE", 0, 3, [Some(0), Some(0)]));
        assert_eq!(none.line(), "No right to read it");
        assert_eq!(none.refuses(Preset::Slowest).as_deref(), Some("needs the right VIEW DATABASE PERFORMANCE STATE"));
        assert!(none.more().unwrap().contains("GRANT VIEW DATABASE PERFORMANCE STATE"));
        let mut reads = Status::read("shop", &row("READ_WRITE", "READ_WRITE", 0, 3, [Some(1), Some(0)]));
        reads.oldest_hours = Some(50);
        assert_eq!(reads.refuses(Preset::Slowest), None);
        assert_eq!(reads.refuses(Preset::WhoNow).as_deref(), Some("needs the right VIEW SERVER PERFORMANCE STATE"));
        assert!(reads.more().unwrap().contains("GRANT VIEW SERVER PERFORMANCE STATE"));
        let azure = Status::read("shop", &row("READ_WRITE", "READ_WRITE", 0, 5, [Some(1), None]));
        assert!(azure.may_see_others && azure.server.has_variants() && azure.server.has_waits());
    }

    /// What was recorded before the store was switched off can still be read.
    #[test]
    fn an_empty_store_has_only_its_state_to_show() {
        let mut off = status("OFF", "OFF", 0);
        assert_eq!(off.refuses(Preset::Slowest), None);
        off.oldest_hours = None;
        assert_eq!(off.refuses(Preset::Slowest).as_deref(), Some("nothing is recorded yet"));
        assert_eq!(off.refuses(Preset::Recording), None);
        assert_eq!(off.refuses(Preset::WhoNow), None);
    }

    /// What the server may say otherwise a moment later is worth asking again; its version is not.
    #[test]
    fn a_state_that_may_change_is_told_from_one_that_stays() {
        assert!(!status("READ_WRITE", "READ_WRITE", 0).may_change());
        assert!(!Status { server: Server::new(13, 3), ..status("READ_WRITE", "READ_WRITE", 0) }.may_change());
        assert!(!Status::absent("shop").may_change());
        assert!(status("OFF", "OFF", 0).may_change());
        assert!(status("READ_ONLY", "READ_WRITE", 65536).may_change());
        assert!(Status { oldest_hours: None, ..status("READ_WRITE", "READ_WRITE", 0) }.may_change(), "switched on a moment ago");
        assert!(Status { may_read: false, ..status("READ_WRITE", "READ_WRITE", 0) }.may_change());
        assert!(Status { may_see_others: false, ..status("READ_WRITE", "READ_WRITE", 0) }.may_change());
    }

    /// Only a missing right is final: a deadlock, a lock that was held and a full `tempdb` pass.
    #[test]
    fn a_missing_right_is_told_from_an_error_that_passes() {
        assert!([229, 262, 297, 300, 916].into_iter().all(is_missing_right));
        assert!(![1205, 1222, 1105, 208].into_iter().any(is_missing_right));
    }

    #[test]
    fn refusals_name_the_right() {
        let m = "VIEW DATABASE STATE permission denied in database 'shop'.";
        assert!(explain_refusal(262, m, false).unwrap().contains("GRANT VIEW DATABASE STATE TO [user]"));
        let m = "VIEW SERVER PERFORMANCE STATE permission was denied on object 'server', database 'master'.";
        let said = explain_refusal(300, m, false).unwrap();
        assert!(said.starts_with("Your login sees its own sessions only") && said.contains("GRANT VIEW SERVER PERFORMANCE STATE TO [login]"), "{said}");
        assert!(explain_refusal(300, m, true).unwrap().contains("##MS_ServerStateReader##"));
        assert_eq!(explain_refusal(208, "Invalid object name", false), None);
    }
}
