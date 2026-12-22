//! The engine's protocol with the application: the [`Command`]s it takes, the [`Event`]s it
//! sends, and the numbers that pair the two (see the runtime's module documentation).

use std::ops::Range;
use std::sync::Arc;

use kvero_core::assist::check::Purpose;
use kvero_core::assist::shape::{DescribeScope, Described, PlanStep};
use kvero_core::config::azure::{AzAccounts, PartAnswer, ScriptScope};
use kvero_core::config::{self, Cloud, Connection, Settings};
use kvero_core::driver::{Column, DbError, Engine, FromSchema, Message, QueryStats, RangeAsk, RunRange, Stage, Summary};
use kvero_core::export::{ExportFile, RowFormat};
use kvero_core::query_store::{QueryHash, Server};
use kvero_core::result::chart::Render;
use kvero_core::result::{Chunk, ResultSet, ResultState};
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_core::secrets::{Secret, SecretOp};
use kvero_core::sql::Batch;
use kvero_core::upload::{Measure, UploadColumn};

use crate::azure_logs::AzureResources;
use crate::azure_view::ListScope;
use crate::history::Source;
#[cfg(doc)]
use crate::local::LOCAL_CONNECTION_ID;
use crate::local::PinInfo;
use crate::prompt::{Answer, PromptKind};
use crate::script::ScriptEvent;
use crate::session::{SessionInfo, TxState};

/// A query tab, numbered by the UI.
pub type TabId = u64;
/// One run, numbered by the application in [`Command::Run`] and [`Command::McpRun`]. Every event
/// of the run, and its refusal, carries it back.
pub type RunId = u64;
/// One session of a query tab, numbered by the application in [`Command::Open`] and
/// [`Command::OpenMcp`]. An `Open` on a tab that has a session replaces it, and the old one's
/// task still reports its end afterwards; every event of a tab carries the number of the session
/// it comes from, so the old one's last words are never taken for the new one's.
pub type SessionId = u64;
/// One [`Command::RefreshPins`], numbered by the application; its [`Event::RefreshDone`] carries
/// the number back. Refreshes run side by side, so a later one can end first.
pub type RefreshId = u64;
/// One [`Command::Export`], numbered by the application; its [`Event::ExportProgress`] and
/// [`Event::ExportDone`] carry the number back.
pub type ExportId = u64;
/// One upload (PLAN-UPLOAD), numbered by the application in [`Command::PrepareUpload`]; every
/// [`Event::Upload`] of it carries the number back.
pub type UploadId = u64;
/// One watch of who runs a database's queries, numbered by the application in
/// [`Command::Watch`]; every [`Event::Watching`] of it carries the number back.
pub type WatchId = u64;
/// Called after every event, from the core thread: wakes the UI's event loop.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What to pin into Local.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinRequest {
    /// The table name in Local.
    pub name: String,
    /// The source connection's id.
    pub connection: String,
    /// The query whose (first) result set is pinned.
    pub sql: String,
    /// Cut trailing spaces from text, for padded `char` keys.
    pub trim_trailing_spaces: bool,
    /// The time range of the result it is made from (Azure Monitor Logs): the pin is sent with
    /// the same fixed range, so it gets the rows the grid shows, and a refresh makes a new one
    /// from the range as chosen. `None` for the other engines.
    pub range: Option<RunRange>,
}

/// What a watch looks at ([`Command::Watch`], PLAN-QUERY-STORE.md section 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchRequest {
    /// The id of a SQL Server connection.
    pub connection: String,
    pub database: String,
    /// The one Query Store query it looks for, or else everything that runs in the database.
    pub query: Option<i64>,
    /// What the server is, as its Query Store's state said.
    pub server: Server,
}

/// Something of a watch ([`Event::Watching`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// Its session is open and its tables are in Local, the samples' under this name; it is
    /// among the pins from now on ([`PinInfo::watch`]).
    Started { table: String },
    /// It looked `samples` times by now and saw `rows` requests, which are in its table as soon
    /// as nothing else writes into Local.
    Sampled { samples: u64, rows: u64 },
    /// It is over; nothing more of it comes. Its tables stay, if it got to make them.
    Ended(WatchEnd),
}

/// Why a watch is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEnd {
    /// [`Command::StopWatch`], another [`Command::Watch`], or its table was dropped.
    Stopped,
    /// It ran for as long as a watch does, an hour.
    TimeUp,
    /// Its connection's profile changed or went: what it connected with is no longer what the
    /// connection says.
    ProfileChanged,
    /// Its session could not be opened or was lost, the server did not answer in time, or Local
    /// could not keep what it saw.
    Failed(DbError),
}

/// Where the rows of an upload come from ([`Command::PrepareUpload`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadSource {
    /// The Local tab whose session runs the query, so that it sees what the tab sees (its `TEMP`
    /// tables, its open transaction); the tab is busy while the upload reads. `None`: a Local
    /// session of the upload's own, for a pin chosen from a server tab.
    pub tab: Option<TabId>,
    /// The Local query: one statement that only reads
    /// ([`kvero_core::upload::source_statement`]).
    pub sql: String,
}

/// What the upload dialog decided ([`Command::Upload`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadSpec {
    /// The temporary table's name as the user's statements write it, without SQL Server's `#`
    /// ([`kvero_core::upload::name_problem`]).
    pub name: String,
    /// Its columns, in their order, each with the place of its values in the source.
    pub columns: Vec<UploadColumn>,
}

/// The source copy of an upload, made and measured ([`UploadEvent::Prepared`]).
#[derive(Clone, Debug)]
pub struct UploadPrepared {
    /// The query's columns as Local has them: names, declared types and kinds.
    pub columns: Vec<Column>,
    /// What they hold.
    pub measure: Measure,
}

/// A column of the table an upload is for ([`UploadEvent::TargetTable`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetColumn {
    pub name: String,
    /// Its type as the server writes it, length, precision and scale included.
    pub type_sql: String,
    /// Its collation where it is not its type's default.
    pub collation: Option<String>,
}

/// How far an upload is ([`UploadEvent::Progress`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadStage {
    /// The values are checked against their columns before anything is sent: rows so far.
    Checking(u64),
    /// Rows sent so far.
    Sending(u64),
    /// The rows are in; the key is added.
    Key,
}

/// An upload that worked ([`UploadEvent::Done`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    /// The temporary table, as the user's statements write it (SQL Server's with its `#`).
    pub table: String,
    pub rows: u64,
    /// It has its key: the rows' keys are unique on the server.
    pub key: bool,
}

/// Something of an upload ([`Event::Upload`]).
#[derive(Debug)]
pub enum UploadEvent {
    /// The answer to [`Command::PrepareUpload`]. After an error nothing more of the upload comes;
    /// one cancelled while it is prepared ends with [`UploadEvent::Done`] instead.
    Prepared(Result<UploadPrepared, DbError>),
    /// The answer to [`Command::UploadTargetTable`]: the columns of `table`, in their order.
    TargetTable {
        table: String,
        result: Result<Vec<TargetColumn>, DbError>,
    },
    /// [`Command::Upload`] did not start: the tab is busy or in a transaction, the name would hide
    /// a table, the connection is read-only. Nothing was made; the copy is kept for another
    /// [`Command::Upload`].
    Refused(DbError),
    Progress(UploadStage),
    /// The end of the upload: the temporary table holds every row, or the upload was cancelled
    /// or failed and the table, if it was made, was dropped. The copy is gone; nothing more of
    /// the upload comes.
    Done(JobEnd<Uploaded>),
}

/// What a tab's session says of the temporary tables uploads made ([`TabEvent::Temporary`]).
#[derive(Debug)]
pub enum TemporaryEvent {
    /// The answer to [`Command::CheckTemporary`]: of the tables `asked` for, those the session
    /// still has.
    Still { asked: Vec<String>, there: Result<Vec<String>, DbError> },
    /// The answer to [`Command::DropTemporary`].
    Dropped { name: String, result: Result<(), DbError> },
}

/// How far a pin is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinStage {
    /// Waiting for its session: the tab's is busy connecting, or one of its own is opened.
    Connecting,
    /// The query runs and has sent no rows yet.
    Running,
    /// Rows written into Local so far.
    Rows(u64),
}

/// Where the rows of an export come from ([`Command::Export`]).
#[derive(Clone, Debug)]
pub enum ExportSource {
    /// A result set as the grid has it loaded, in `order` (display row to result row) or as it
    /// is.
    Loaded { set: ResultSet, order: Option<Vec<u32>> },
    /// The query run again on a session of its own, as a pin from no tab is: `sql`, cut into
    /// batches and run in order, on `connection`. Its first result set is the export: once
    /// another one starts, the query is stopped, and the batches after it do not run.
    /// `range` is the result's time range (Azure Monitor Logs): the query is sent with the
    /// same fixed range, so the file has the rows the grid shows.
    Full { connection: String, sql: String, range: Option<RunRange> },
}

/// How a job the application started ended: a pin ([`Event::PinDone`]), a refresh
/// ([`Event::RefreshDone`]), an export ([`Event::ExportDone`]) or an upload
/// ([`UploadEvent::Done`]). Each event says what its job's `Done` holds and what is left after
/// the other two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobEnd<T> {
    /// It did what it was for.
    Done(T),
    /// It was cancelled by the application, or an upload was cancelled on the server. A pin the
    /// server cancelled ends `Failed`, with a message that says so and that the old table is kept.
    Cancelled,
    /// It failed: why, as the user reads it.
    Failed(DbError),
}

impl<T> JobEnd<T> {
    /// Whether it did what it was for.
    pub fn is_done(&self) -> bool {
        matches!(self, JobEnd::Done(_))
    }
}

/// Who takes a run's rows ([`Command::Run`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The grid keeps them: a result stops at the memory budget, and past a thousand messages
    /// only the last ones are kept.
    Grid,
    /// A consumer that writes each chunk out and keeps none (the headless `--exec`): neither
    /// limit applies.
    Stream,
}

/// How a run's SQL is cut into batches ([`Command::Run`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Split {
    /// Split by the connection's language ([`kvero_core::query::batches`]) and run in order,
    /// stopping at the first error: SQL's statements (SQL Server's `GO` batches), KQL's blocks,
    /// each sent whole.
    Batches,
    /// The statement under the caret, which the application found with the whole editor text in
    /// view (a MySQL routine inside a `DELIMITER` block holds `;` that are not its end), as
    /// [`kvero_core::query::run_at`] gives it with its ranges counted in the run's text: the
    /// statement last, sent as one batch without the mysql client's commands in it, and before
    /// it what those commands do (`\u db` sends `USE`); or a client command line alone. Found
    /// there too, since how far a command reaches depends on the delimiter a `DELIMITER` line
    /// above set. For KQL it is the block under the caret alone, sent whole.
    Single { batches: Vec<Batch> },
}

impl Split {
    /// [`Split::Single`] for `sql` sent whole, with nothing left out.
    pub fn whole(sql: &str) -> Split {
        Split::Single { batches: vec![Batch::whole(0..sql.len())] }
    }
}

/// Why the engine did not start a run ([`Event::RunRefused`]). Nothing of it reached the server
/// or the history, and no other event of it comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The tab still works on something: a run, a pin, or more of its paused result being
    /// fetched. Sent again once the tab is free, it runs.
    Busy,
    /// The engine has no such tab: it was closed, or its `Open` failed.
    NoTab,
    /// A user's run sent to an MCP tab, which runs the client's requests only.
    McpTab,
    /// An MCP run sent to a tab of the user's.
    NotMcpTab,
}

impl Refusal {
    /// The refusal as the user reads it in the tab.
    pub fn error(self) -> DbError {
        match self {
            Refusal::Busy => DbError::new(Stage::Query, "a query is still running in this tab; cancel it first"),
            Refusal::NoTab => DbError::new(Stage::Driver, "no such tab"),
            Refusal::McpTab => DbError::new(Stage::Driver, "this tab runs MCP requests only"),
            Refusal::NotMcpTab => DbError::new(Stage::Driver, "MCP requests run in MCP tabs only"),
        }
    }
}

/// What the application asks the engine to do.
#[derive(Debug)]
pub enum Command {
    /// The profiles or settings changed (file reloaded, form saved). Sessions pick them up when
    /// they next connect.
    ///
    /// `script_scopes` says, for a connection the Azure view built, where its script before
    /// connecting was set (its server, its subscription): the user lets it run there once
    /// for every database under it (PLAN-AZURE-VIEW section 7).
    SetConfig {
        connections: Vec<Connection>,
        ssh: Vec<config::SshProfile>,
        scripts: Vec<config::Script>,
        settings: Settings,
        script_scopes: Vec<(String, ScriptScope)>,
    },
    /// The staged connection test of the connection form, for a profile that need not be saved:
    /// [`Event::TestStep`] for every stage that passed, then [`Event::TestDone`]. `password` is
    /// the database password typed in the form: the test logs in with it, and neither it nor
    /// one asked for after it is kept, so the password this session has for the connection
    /// stays as it was. Without one, the test is a connect as any other. SSH secrets answered
    /// with "Remember" are kept as on any connect. The scripts before connecting run whatever
    /// their `when` says; `scripts` are the form's, which may hold one not saved yet. The
    /// profile is boxed: it is the largest part of any command, and the others need not carry
    /// its size.
    Test { test: u64, connection: Box<Connection>, ssh: Vec<config::SshProfile>, scripts: Vec<config::Script>, password: Option<Secret> },
    /// Runs `script`, one of those a connect of `connection` runs before connecting, now,
    /// whatever its `when` says ("Run now"): for whom it runs there, its connection or an SSH
    /// profile on the way. It is let run as before a connect, asking the user if it has not
    /// been yet. Its run is told in [`Event::Script`], and so is why it could not run
    /// ([`ScriptEvent::Refused`](crate::ScriptEvent::Refused)).
    RunScript { connection: String, script: String },
    /// Lists the App Insights resources and Log Analytics workspaces the Azure CLI's account can
    /// read, for the connection form's "Find…": `connection` is the form's Azure Monitor Logs
    /// profile, which need not name a target or be saved, with the form's SSH profiles and
    /// scripts as for [`Command::Test`]. Azure Resource Graph is asked with a token for Azure
    /// Resource Manager of the profile's cloud, which goes there only (or, for a profile without
    /// SSH, to a test's endpoint on this computer), the way the profile's queries go. [`Event::AzureTargets`]
    /// answers, unless [`Command::CancelFindAzureTargets`] came first. For the user's form only:
    /// nothing of an MCP client's asks for it.
    FindAzureTargets { find: u64, connection: Box<Connection>, ssh: Vec<config::SshProfile>, scripts: Vec<config::Script> },
    /// Drops find `find` wherever it is (`az`, the SSH host, the request): its list was closed.
    /// No event of it comes after.
    CancelFindAzureTargets { find: u64 },
    /// Lists what the Azure CLI is signed in to in `cloud` for the Azure view
    /// (PLAN-AZURE-VIEW section 4): for [`ListScope::All`] `az account list` first
    /// ([`Event::AzureListed`]), then Azure Resource Graph per tenant and account
    /// ([`Event::AzurePartListed`] for each part as it answers), then [`Event::AzureListDone`].
    /// For the user's view only: nothing of an MCP client's starts it. It goes direct (through
    /// `HTTPS_PROXY` when set), never through SSH.
    ListAzure { list: u64, cloud: Cloud, scope: ListScope },
    /// Drops listing `list` wherever it is (`az`, the requests). No event of it comes after.
    CancelListAzure { list: u64 },
    /// Opens a query tab on a connection (or [`LOCAL_CONNECTION_ID`]) as session `session`.
    /// Without `connect` the session is opened by the first run, so restored tabs cost nothing
    /// until used. On a tab that is open it replaces the tab's session: what runs there is
    /// stopped, and runs sent to it that have not started never start. The old session's last
    /// events still come, under its own number.
    Open { tab: TabId, session: SessionId, connection: String, connect: bool },
    /// Closes the tab and its session; a running query is cancelled.
    Close { tab: TabId },
    /// Runs `sql` (the editor text or a selection) in the tab as run `run`, cut into batches as
    /// `split` says and run in order, stopping at the first error. Error positions point into
    /// `sql`. A paused result in the tab is cancelled first; a tab that still works on
    /// something refuses the run ([`Event::RunRefused`]).
    ///
    /// `range` is the time range for a connection that has one (Azure Monitor Logs; `None`
    /// elsewhere): the tab's as chosen, or one given for this run alone ([`RangeAsk`]). It is
    /// made fixed when the run starts; each query of the run is sent with what
    /// [`RangeAsk::for_block`] gives it (none for a block that filters on its own time, under
    /// the tab's range), told in [`RunEvent::Range`] before it and kept in the history.
    ///
    /// `history` says whether the history keeps the run: not a run the application makes on
    /// the side of the user's, such as a chart's comparison with the day before, which the user
    /// did not write and which would put a range moved back into the tab when picked there.
    Run { tab: TabId, run: RunId, sql: String, delivery: Delivery, split: Split, range: Option<RangeAsk>, history: bool },
    /// Cancels what the tab is doing: connecting, running, or a paused result.
    Cancel { tab: TabId },
    /// Loads the next page of the tab's paused result.
    FetchMore { tab: TabId },
    /// Loads a level of the schema tree through the connection's schema session.
    LoadSchema { connection: String, request: SchemaRequest },
    /// Pins a query result into Local by re-running its SQL into a Local table: on the tab's
    /// session when `tab` is given and shows that connection, else on a session of its own.
    Pin { pin: PinRequest, tab: Option<TabId> },
    /// Re-runs the pins named (all when empty) from their sources. [`Event::RefreshDone`] says
    /// whether every one refreshed; a Local query that reads them is the application's to send
    /// after it, as any run.
    RefreshPins { refresh: RefreshId, names: Vec<String> },
    /// Stops a pin or refresh under way; the table as it was before stays.
    CancelPin { name: String },
    /// Drops a pinned table. A pin or refresh of it under way is stopped first, and its
    /// [`Event::PinDone`] says the table was dropped.
    DropPin { name: String },
    /// Looks once a second who runs the queries of a SQL Server database, on a session of its own,
    /// and keeps what it saw in two tables of Local, until [`Command::StopWatch`], for an hour at
    /// most: [`Event::Watching`]. It ends when its session is lost or its profile changes, and
    /// never connects a second time. There is one at a time: a second ends the first.
    Watch { watch: WatchId, what: WatchRequest },
    /// Ends watch `watch`; its tables stay.
    StopWatch { watch: WatchId },
    /// Asks the connection's schema session for the hash of a Query Store query, which the
    /// script of an event session names: [`Event::QueryHashed`].
    HashQuery { job: u64, connection: String, database: String, query: i64, server: Server },
    /// Writes the rows of `source` as `format` into `file`, the export's temporary file, which
    /// takes its target's place once they are all there. The application creates the file, so
    /// that one that cannot be made is said in the export dialog. A writer thread formats and
    /// writes the rows; a full result's session waits for it at every chunk, and its rows never
    /// reach the grid's store. [`Event::ExportProgress`] counts the rows written, and
    /// [`Event::ExportDone`] ends it.
    Export { export: ExportId, source: ExportSource, format: RowFormat, file: ExportFile },
    /// Stops export `export`: the opening of its session, its query and its writer. Its
    /// temporary file goes, and the target stays as it was.
    CancelExport { export: ExportId },
    /// Answers an [`Event::Prompt`] or [`Event::ClientPrompt`]. A password or passphrase the question keeps takes its place
    /// among the changes of the kept secrets now, as a [`Command::Secret`] sent here would: a
    /// rename or delete sent after the answer comes after it, also when an SSH secret is kept
    /// only once its login worked.
    Answer { prompt: u64, answer: Answer },
    /// Changes the kept secrets (a password saved with its connection, an SSH profile's secrets
    /// following it, a deleted connection's): what holds at once holds before the next command,
    /// and the keyring's part is made off the core thread, after the changes sent before it.
    /// One that failed is an [`Event::Error`] naming the secret, never holding it.
    Secret(SecretOp),
    /// Opens an MCP tab on a connection as session `session` (PLAN-MCP section 6): its sessions
    /// open read-only on the server whatever the profile says, a SQL Server login is checked for
    /// write rights, and it runs nothing but [`Command::McpRun`]. On an open tab it replaces the
    /// session, as [`Command::Open`] does.
    OpenMcp { tab: TabId, session: SessionId, connection: String },
    /// Runs the client's SQL in an MCP tab as run `run`, statement by statement, each checked,
    /// proven single by the server where it can be, and run in a read-only transaction that is
    /// rolled back. For [`Purpose::Explain`] each statement's estimated plan is fetched instead
    /// of running it ([`RunEvent::Explained`]). Earlier statements' results stop after their
    /// first page, so the later ones can run; the last one's pauses as usual. `source` goes into
    /// the history. `range` is the time range of an Azure Monitor Logs query, the tab's or the
    /// one the client named ([`RangeAsk`]), made fixed as the run starts and told as
    /// [`RunEvent::Range`]; the other engines take none.
    McpRun { tab: TabId, run: RunId, sql: String, purpose: Purpose, source: Source, range: Option<RangeAsk> },
    /// The MCP client gave up on run `run`. One that has not started yet ends cancelled when
    /// its turn comes, before anything reaches the server; one that runs or pauses is cancelled
    /// as by [`Command::Cancel`]. Whatever else the tab does (the result before it, being
    /// fetched on) goes on.
    CancelMcp { tab: TabId, run: RunId },
    /// Prepares one statement on the connection's schema session without running it:
    /// [`Event::Checked`] with its result columns.
    Check { job: u64, connection: String, sql: String },
    /// Loads a page of `describe` on the connection's schema session: [`Event::Described`]. `scope`
    /// says which page, and what the profile let the client see when the call came.
    Describe { job: u64, connection: String, scope: DescribeScope },
    /// `command`, sent for a request of the MCP client `client` (its name as the UI shows it):
    /// one of those a connection's schema session takes ([`Command::LoadSchema`],
    /// [`Command::Check`], [`Command::Estimate`], [`Command::Describe`]); another is left out.
    /// When the session has to connect for it, its questions come as [`Event::ClientPrompt`],
    /// so the user sees that they did not ask for the connect themselves.
    ForClient { client: String, command: Box<Command> },
    /// Records SQL of the client's the user rejected, so the history shows what was asked.
    /// `engine` is the connection's, which the SQL was checked in: the connection may be gone
    /// by the time the user answers.
    RecordRejected { connection: String, engine: Engine, sql: String },
    /// The planner's estimate of what the client's `sql` reads, for the messages of its run once
    /// the user approved it (planning can call functions): on the schema session, each statement
    /// proven single by the server first, nothing run. Only where planning is cheap (PostgreSQL,
    /// MySQL); [`Event::Estimated`] says `None` elsewhere. `target` is where the user approved it
    /// to run ([`fingerprint`]).
    ///
    /// [`fingerprint`]: kvero_core::config::azure::fingerprint
    Estimate { job: u64, connection: String, sql: String, target: u64 },
    /// Copies the rows of `source` into the scratch file and measures them, for the dialog of an
    /// upload into tab `target`'s session: [`UploadEvent::Prepared`]. The copy waits there for
    /// [`Command::Upload`] or [`Command::CancelUpload`].
    PrepareUpload { upload: UploadId, source: UploadSource, target: TabId },
    /// Reads the columns of table `table` (as typed) on the upload's target session:
    /// [`UploadEvent::TargetTable`]. A paused result there is given up, as the upload will give
    /// it up.
    UploadTargetTable { upload: UploadId, table: String },
    /// Uploads the prepared rows into a temporary table of the target tab's session, as `spec`
    /// says: [`UploadEvent::Progress`], then [`UploadEvent::Done`]; or [`UploadEvent::Refused`].
    Upload { upload: UploadId, spec: UploadSpec },
    /// Stops upload `upload` wherever it is, and drops what it made: the temporary table, the
    /// copy. A prepared upload whose dialog was closed ends so. Its end is told as
    /// [`UploadEvent::Done`], cancelled unless it was done first.
    CancelUpload { upload: UploadId },
    /// Drops temporary table `name`, which an upload made in tab `tab`'s session:
    /// [`TemporaryEvent::Dropped`].
    DropTemporary { tab: TabId, name: String },
    /// Asks tab `tab`'s session which of the temporary tables `names` (as uploads made them) it
    /// still has: [`TemporaryEvent::Still`].
    CheckTemporary { tab: TabId, names: Vec<String> },
    /// Closes every session and the Local database; [`Event::Stopped`] follows.
    Shutdown,
}

/// What a tab's session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabState {
    /// Opened, no session yet.
    NotConnected,
    Connecting,
    Idle,
    Running,
    /// A result waits for [`Command::FetchMore`]; the session stays busy.
    Paused,
    /// The connection was lost or could not be made; the next run connects again.
    Disconnected,
    Closed,
}

/// What the engine tells the application.
#[derive(Debug)]
pub enum Event {
    /// A stage of a [`Command::Test`] passed: SSH authentication, the channel (or TCP), TLS,
    /// the login, or the SQLite file.
    TestStep {
        test: u64,
        passed: Stage,
    },
    TestDone {
        test: u64,
        result: Result<SessionInfo, DbError>,
    },
    /// Something of a query tab's session `session` (the number its `Open` gave it): its state,
    /// or one of its runs.
    Tab {
        tab: TabId,
        session: SessionId,
        event: TabEvent,
    },
    /// The engine did not start run `run`. It is the only event of that run.
    RunRefused {
        tab: TabId,
        run: RunId,
        why: Refusal,
    },
    Schema {
        connection: String,
        request: SchemaRequest,
        result: Result<SchemaPart, DbError>,
    },
    /// A question for the user; answer with [`Command::Answer`].
    Prompt {
        prompt: u64,
        kind: PromptKind,
    },
    /// An [`Event::Prompt`] of a connect that a request of the MCP client `client` opened
    /// ([`Command::ForClient`]).
    ClientPrompt {
        client: String,
        prompt: u64,
        kind: PromptKind,
    },
    /// The pinned tables, after every change.
    Pins(Vec<PinInfo>),
    /// A pin (or the refresh of one) started or got further; [`Event::PinDone`] ends it.
    PinProgress {
        name: String,
        connection_name: String,
        stage: PinStage,
    },
    /// The end of a pin (or of the refresh of one) that [`Event::PinProgress`] told of: done with
    /// its rows, whose [`PinInfo`] is in the [`Event::Pins`] just before; or cancelled or failed,
    /// and the table as it was before stays. A table dropped while it was being pinned ends its
    /// pin failed, saying so.
    PinDone {
        name: String,
        end: JobEnd<u64>,
    },
    /// A [`Command::Pin`] was refused before it started: its table is being pinned already (by
    /// a pin or refresh whose name differs at most in case), or the source is Local. It ends no
    /// pin: one under way of that name goes on, and its own [`Event::PinDone`] ends it.
    PinRefused {
        name: String,
        error: DbError,
    },
    /// Refresh `refresh` ended: every pin it reached refreshed; or one was cancelled, which
    /// ends the refresh; or the first error.
    RefreshDone {
        refresh: RefreshId,
        end: JobEnd<()>,
    },
    /// Something of watch `watch`.
    Watching {
        watch: WatchId,
        event: WatchEvent,
    },
    /// The answer to [`Command::HashQuery`]; `None` for a query the store does not have.
    QueryHashed {
        job: u64,
        result: Result<Option<QueryHash>, DbError>,
    },
    /// The rows export `export` has written so far, told about ten times a second while they
    /// come.
    ExportProgress {
        export: ExportId,
        rows: u64,
    },
    /// Export `export` ended; nothing more of it comes. Done: the file is complete and in the
    /// target's place, with this many rows. Cancelled ([`Command::CancelExport`], or the query
    /// was cancelled on the server), or failed (the query, or the file could not be written or
    /// put in place): the temporary file is gone, and the target is as it was.
    ExportDone {
        export: ExportId,
        end: JobEnd<u64>,
    },
    /// Something of upload `upload`.
    Upload {
        upload: UploadId,
        event: UploadEvent,
    },
    /// Something outside any tab failed: the history file or Local could not be opened, or a
    /// pinned table could not be dropped.
    Error(DbError),
    /// A run of a script before connecting started or ended.
    Script(ScriptEvent),
    /// The answer to [`Command::Check`].
    Checked {
        job: u64,
        result: Result<Vec<Column>, DbError>,
    },
    /// The answer to [`Command::Describe`].
    Described {
        job: u64,
        result: Result<Described, DbError>,
    },
    /// The answer to [`Command::Estimate`]: estimated rows and cost, summed over the statements,
    /// as far as the planner gives them. For the messages of the user's tab, never for the client.
    Estimated {
        job: u64,
        result: Result<Option<Estimate>, DbError>,
    },
    /// The answer to [`Command::FindAzureTargets`].
    AzureTargets {
        find: u64,
        result: Result<AzureResources, DbError>,
    },
    /// What `az account list` gave for [`Command::ListAzure`]: the subscriptions and tenants,
    /// both empty when `az` is not signed in; or why it could not be run, which ends the
    /// listing.
    AzureListed {
        list: u64,
        result: Result<AzAccounts, DbError>,
    },
    /// One part of a listing: a query over some subscriptions of a tenant, as it answered.
    AzurePartListed {
        list: u64,
        part: Box<PartAnswer>,
    },
    /// The listing is over.
    AzureListDone {
        list: u64,
    },
    Stopped,
}

impl Event {
    /// The query tab the event is about, if it is about one.
    pub fn tab(&self) -> Option<TabId> {
        match self {
            Event::Tab { tab, .. } | Event::RunRefused { tab, .. } => Some(*tab),
            _ => None,
        }
    }

    /// The run the event is about, if it is one that started: its tab, its number and what it
    /// says.
    pub fn run(&self) -> Option<(TabId, RunId, &RunEvent)> {
        match self {
            Event::Tab { tab, event: TabEvent::Run { run, event }, .. } => Some((*tab, *run, event)),
            _ => None,
        }
    }
}

/// What a query tab's session tells ([`Event::Tab`]).
#[derive(Debug)]
pub enum TabEvent {
    /// What the session is doing now.
    State(TabState),
    /// The session is (re)connected; sent again with the new info when a run changed the
    /// session's database (`USE` in SQL Server and MySQL) or its schema (`SET search_path` in
    /// PostgreSQL).
    Connected(SessionInfo),
    /// The session's transaction state changed.
    Transaction(TxState),
    /// A new session replaced one that was lost. What the old one held (an upload's temporary
    /// tables, SET options) is gone; [`TabEvent::Connected`] follows.
    SessionReplaced,
    /// What the session says of the temporary tables uploads made in it.
    Temporary(TemporaryEvent),
    /// The `Open` could not be carried out: there is no connection of that id. The engine has
    /// no tab of that number then, so the runs sent to it are refused.
    OpenFailed(DbError),
    /// Something of run `run`. A tab's runs come one after the other: everything of one comes
    /// before the next one starts.
    Run { run: RunId, event: RunEvent },
    /// What the schema says of the columns of result set `set` of run `run` where the result
    /// does not, one per column of its [`RunEvent::Columns`]: how their values are ordered (an
    /// enum's values, which the result only names the type of) and the name of an alias type
    /// (SQL Server's); None keeps a column's own. The connection's schema session reads it
    /// while the rows come, so it may come at any time after the columns, also after the run's
    /// end or once a later run started; it is sent only when a column has an order or a name.
    FromSchema { run: RunId, set: u32, columns: Vec<FromSchema> },
}

/// What a run tells ([`TabEvent::Run`]), from [`RunEvent::Started`] to [`RunEvent::Done`].
#[derive(Debug)]
pub enum RunEvent {
    /// The tab's task took the run up.
    Started,
    /// The time range the run's next queries are sent with, made fixed as it started from the
    /// range [`Command::Run`] asked for; before the first query of a run that has one, and again
    /// before a block that is sent with another (Run all, where a block that filters on its own
    /// time is sent with none). Its results keep it: a pin made from one, or its full export,
    /// sends the same.
    Range(RunRange),
    /// A batch of the run starts; `range` is its place in the run's SQL.
    StatementStarted {
        index: usize,
        range: Range<usize>,
    },
    /// A result set starts. `set` counts the run's result sets from 0.
    Columns {
        set: u32,
        columns: Arc<[Column]>,
    },
    /// Finished rows of the result set, ready for [`kvero_core::result::ResultSet::push_shared`].
    Rows {
        set: u32,
        chunk: Arc<Chunk>,
    },
    /// The result set paused, loads again, is complete, or was truncated (budget, cancel, error).
    ResultState {
        set: u32,
        state: ResultState,
        note: Option<String>,
    },
    Message(Message),
    /// How a batch asks for its first result set, `set`, to be drawn (KQL's `render`), after the
    /// batch's rows; for [`kvero_core::result::ResultSet::set_render`].
    Render {
        set: u32,
        render: Arc<Render>,
    },
    /// What the server says a batch cost (Azure Monitor Logs' statistics), after its rows:
    /// `sets` are the result sets the batch gave.
    Statistics {
        sets: Range<u32>,
        stats: Arc<QueryStats>,
    },
    /// The plan of a statement of a [`Command::McpRun`] for [`Purpose::Explain`], before its
    /// [`RunEvent::StatementDone`].
    Explained(Result<Vec<PlanStep>, DbError>),
    /// The engine refused the client's SQL before anything of it reached the server; the run ends
    /// without statements. Where the server was asked first, a [`RunEvent::Message`] before this
    /// may tell the user what it said.
    McpRefused(&'static str),
    /// A batch ended; an error's position points into the run's SQL.
    StatementDone {
        index: usize,
        summary: Summary,
    },
    /// The run ended: totals, and the error that stopped it, if any. `recorded` says whether its
    /// SQL is now in the history file: not when there is none, the write failed, or the run was
    /// cancelled before it started.
    Done {
        summary: Summary,
        recorded: bool,
    },
}

/// What the planner expects a run to read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Estimate {
    pub rows: Option<f64>,
    pub cost: Option<f64>,
}
