//! The SQL Server driver: `tiberius` over the tunnel stream (`Client::connect(config, stream)`)
//! or a plain TCP connection, TLS through `rustls`.
//!
//! The login is SQL Server's own (a user and a password), or with `auth = "windows"` the
//! Windows user Kvero runs as ("Integrated Security"): `tiberius`'s `winauth`, NTLM through
//! SSPI, which only a Windows build has; elsewhere such a profile fails at the login and says
//! why. NTLM is what a server on this machine, or one in a domain that still allows it, takes;
//! one that takes only Kerberos refuses it. Through an SSH tunnel the login still names the
//! profile's host (the SPN, `MSSQLSvc/host:port`), not the tunnel's end.
//!
//! A server that knows only outdated TLS (TLS 1.0 or 1.1, CBC ciphers, RSA key exchange, short
//! keys: SQL Server 2012 and older on old Windows) refuses the `rustls` handshake, Windows by
//! closing the connection ("tls handshake eof"). The login then asks the user whether it may try
//! again with those allowed, through OpenSSL (`crate::tls::legacy_connector`); a profile with
//! `tls_legacy` goes that way at once. The certificate is checked as the TLS mode says either
//! way. Only a build with the `legacy-tls` feature has OpenSSL: without it nothing is asked, and
//! the refusal is the error, saying why.
//!
//! `tiberius` comes patched (`vendor/tiberius`): our own rustls configuration ([`crate::tls`]),
//! exact `money`, and [`Client::batch`], which hands over a batch's whole response (result sets,
//! rows, every `PRINT` and error message, row counts, `USE`) and can be cancelled with a TDS
//! Attention from another task while the response is read.
//!
//! Cancel (PLAN Spike B): `Client::cancel_query()` needs `&mut Client`, which the open result
//! stream borrows, so it cannot be called while rows are read; calling it after dropping the
//! stream is not safe either, as a stream dropped in the middle of a token leaves the connection
//! out of step. The patched connection sends the Attention from its read path instead, so the
//! response is read on (and the SSH channel with it) until the server's acknowledgement. Should
//! the response go quiet before that acknowledgement, the engine gives the session up after a
//! while, as it does for every network driver ([`crate::driver::counted`]); should it break off,
//! the session is given up at once. Either way the next run connects again.
//!
//! A connection the server closed while the session was idle (`KILL`, a restart) is noticed
//! before the next batch is sent, by looking at the stream for its end ([`crate::watch`]), so
//! that run connects again instead of failing.
//!
//! Values: typed columns decoded into the cell encoding. Integers, floats, `bit` and binary are
//! stored as such; decimals, `money`, dates and times, and GUIDs as their exact text, formatted
//! as SQL Server Management Studio shows them, never converted to another time zone.
//!
//! A named instance (`host\INSTANCE`) without a port is found through the SQL Server Browser
//! (`browser.rs`); with one or without, the server is asked in the prelogin to confirm that it is
//! that instance, so a port that leads to another instance fails at once instead of at the login.
//!
//! The parts: `login.rs` connects and logs in, `response.rs` reads what the server answers,
//! `values.rs` names the types and decodes the values, `schema.rs` answers the schema tree,
//! `rights.rs` asks what the login can do, `alias.rs` names a result's alias types,
//! `browser.rs` asks the SQL Server Browser.

mod alias;
mod browser;
mod login;
mod response;
mod rights;
mod schema;
mod values;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use kvero_core::assist::refusal;
use kvero_core::assist::shape::PlanStep;
use kvero_core::config::DbAuth;
use kvero_core::driver::{Column, DbError, Engine, Message, Stage};
use tiberius::{BatchItem, Client};
use tokio_util::compat::Compat;

pub(crate) use self::login::connect;
use self::response::{Response, Verdict, column, failed};
/// For the tests against a server, which cannot bring one of every edition.
#[cfg(any(test, feature = "testing"))]
pub use self::rights::question as rights_batch;
use self::values::plain_text;
use crate::cancel::Flag;
use crate::delivery::ResultWriter;
use crate::driver::{self, Driver, Rights, Shell, Tally, Work};
use crate::session::{SessionInfo, Transport, TxState};
use crate::watch::Watch;

type TdsClient = Client<Compat<Transport>>;

/// An open SQL Server session.
pub struct MssqlSession {
    /// Boxed: the connection with its TLS state is large.
    client: Box<TdsClient>,
    /// Set by the cancel, which also asks the connection for the Attention; the read path sends
    /// it, woken by the flag.
    cancel: Arc<Flag>,
    shell: Shell,
    database: Option<String>,
    version: Option<String>,
    /// `SERVERPROPERTY('EngineEdition')`: 5 is Azure SQL Database, where a session sees its own
    /// database only.
    edition: Option<i32>,
    /// How it logged in, which tells whether its rights may come from a group ([`rights`]).
    auth: DbAuth,
    /// Whom an Entra ID login signed in as (see `SessionInfo::signed_in`).
    signed_in: Option<crate::SignedIn>,
    tls: bool,
    /// The login went through the outdated handshake (`tls_legacy`).
    legacy_tls: bool,
    /// The stream under the client, watched for its end while the session is idle.
    watch: Watch,
}

impl MssqlSession {
    fn start(client: TdsClient, watch: Watch, auth: DbAuth, tls: bool, legacy_tls: bool) -> MssqlSession {
        let cancel = Arc::new(Flag::default());
        let attention = client.attention_handle();
        let shell = Shell::network(cancel.handle(move || attention.signal()));
        MssqlSession { client: Box::new(client), cancel, shell, database: None, version: None, edition: None, auth, signed_in: None, tls, legacy_tls, watch }
    }

    async fn load_info(&mut self) {
        if let Ok(rows) =
            self.query_text("SELECT CONVERT(nvarchar(128), SERVERPROPERTY('ProductVersion')), DB_NAME(), CONVERT(int, SERVERPROPERTY('EngineEdition'))").await
            && let Some(r) = rows.into_iter().next()
        {
            self.version = r.first().cloned().flatten();
            self.database = r.get(1).cloned().flatten();
            self.edition = r.get(2).cloned().flatten().and_then(|e| e.parse().ok());
        }
    }

    async fn run_inner(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        let cancel = self.cancel.clone();
        cancel.reset();
        let mut stream = match self.client.batch(sql).await {
            Ok(s) => s,
            Err(e) => return Err(failed(&mut self.shell, &e, Stage::Query)),
        };
        let describable = alias::describable(sql, self.database.as_deref());
        let mut response = Response::new(ResultWriter::new(out, self.shell.cancel()), describable);
        let read = response.read(&mut stream, &cancel).await;
        drop(stream);
        if let Err(e) = read {
            let err = failed(&mut self.shell, &e, Stage::Query);
            // An Attention may be out and its acknowledgement unread: the next batch would wait
            // for it. Such a session is given up, whatever the error.
            if response.w.dropping() || cancel.asked() {
                self.shell.give_up();
            }
            return Err(err);
        }
        if let Some(db) = response.database.take() {
            self.database = Some(db);
        }
        response.end(&mut self.shell)
    }

    /// Runs a query of the driver's own and returns the first result set as text. Its messages
    /// are read by the run's rule ([`Verdict`]): the first that fails it is its error, and any of
    /// severity 20 or more gives the session up.
    pub(crate) async fn query_text(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>, DbError> {
        let mut stream = match self.client.batch(sql).await {
            Ok(s) => s,
            Err(e) => return Err(failed(&mut self.shell, &e, Stage::Schema)),
        };
        let mut rows = Vec::new();
        let mut sets = 0;
        let mut verdict = Verdict::default();
        // A response that broke off; its error is the query's.
        let mut broke = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(BatchItem::ResultSet(_)) => sets += 1,
                Ok(BatchItem::Row(r)) if sets == 1 => rows.push(r.cells().map(|(_, d)| plain_text(d)).collect()),
                Ok(BatchItem::Message(m)) => {
                    verdict.take(&m, Stage::Schema);
                }
                Ok(_) => {}
                Err(e) => {
                    broke = Some(failed(&mut self.shell, &e, Stage::Schema));
                    break;
                }
            }
        }
        drop(stream);
        let ended = verdict.end(&mut self.shell, false);
        match broke {
            Some(e) => Err(e),
            None => ended.map(|()| rows),
        }
    }

    /// The columns of the first result set `sql` would return, as the server describes them
    /// without running it (`sp_describe_first_result_set`), in `database` or else the session's
    /// own: what `check` answers and what names a result's alias types. The SQL goes as a
    /// parameter of the call: pasted into a string constant, a quote in it would end the call's
    /// own text, and a backslash at the end of one of its lines (`-- C:\temp\`) would join the
    /// next line to it, and another statement would be described. The error of a statement the
    /// server cannot describe is at [`Stage::Query`]; one that ends the connection gives the
    /// session up.
    async fn describe(&mut self, database: Option<&str>, sql: &str) -> Result<Vec<Described>, DbError> {
        // A procedure named with its database runs there.
        let call = format!(
            "EXEC {}sp_describe_first_result_set @tsql = @P1, @params = NULL, @browse_information_mode = 0",
            database.map(|d| format!("{}.sys.", Engine::Mssql.quote_ident(d))).unwrap_or_default()
        );
        let rows = async { self.client.query(call, &[&sql]).await?.into_first_result().await }.await;
        let rows = rows.map_err(|e| failed(&mut self.shell, &e, Stage::Query))?;
        Ok(rows.iter().map(Described::of).collect())
    }
}

/// A column of a result set as `sp_describe_first_result_set` describes it, read by the names of
/// the procedure's columns.
#[derive(Debug)]
struct Described {
    /// None for a column without one (`SELECT 1`).
    name: Option<String>,
    /// The base type as DDL writes it (`varchar(20)`), also for a column of an alias type.
    system_type: String,
    /// An extra column for browsing, which is not in the result.
    hidden: bool,
    /// The id of an alias or CLR type in its database (`sys.types`); None for a system type.
    user_type: Option<u32>,
    /// The database and the name of an alias or CLR type.
    type_database: Option<String>,
    type_name: Option<String>,
}

impl Described {
    fn of(row: &tiberius::Row) -> Described {
        let text = |name: &str| row.try_get::<&str, _>(name).ok().flatten().map(str::to_string);
        Described {
            name: text("name"),
            system_type: text("system_type_name").unwrap_or_default(),
            hidden: row.try_get::<bool, _>("is_hidden").ok().flatten().unwrap_or(false),
            user_type: row.try_get::<i32, _>("user_type_id").ok().flatten().and_then(|id| u32::try_from(id).ok()),
            type_database: text("user_type_database"),
            type_name: text("user_type_name"),
        }
    }
}

impl Driver for MssqlSession {
    const ENGINE: Engine = Engine::Mssql;

    fn shell(&self) -> &Shell {
        &self.shell
    }

    fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.run_inner(sql, out).await
    }

    /// False once the connection is known to be gone, also when the server closed it while the
    /// session was idle.
    fn is_alive(&self) -> bool {
        !self.shell.gone() && !self.watch.closed()
    }

    /// The names of a result's alias types ([`MssqlSession::alias_names`]).
    async fn schema_of(&mut self, columns: &[Column]) -> Result<Vec<kvero_core::driver::FromSchema>, DbError> {
        self.alias_names(columns).await
    }

    fn info(&self) -> SessionInfo {
        SessionInfo {
            server_version: self.version.clone(),
            database: self.database.clone(),
            tls: self.tls,
            legacy_tls: self.legacy_tls,
            signed_in: self.signed_in.clone(),
            ..SessionInfo::new(Engine::Mssql)
        }
    }

    fn transaction(&self) -> TxState {
        if self.client.in_transaction() { TxState::Open } else { TxState::Idle }
    }

    /// The upload's rows into its staging table with the TDS bulk load (PLAN-UPLOAD U5), under a
    /// table lock, which a `#` table of the session's own takes at no cost. Rows that stop coming
    /// early are finished as far as they came, never broken off, so that the connection stays in
    /// step and the session keeps its other `#` tables; the upload then drops the staging table.
    async fn load_in(&mut self, table: &str, load: &mut driver::LoadIn<'_>, out: &mut Tally<'_>) -> Result<(), DbError> {
        use kvero_core::upload::Loaded;
        use tiberius::{ColumnData, SqlBulkCopyOption, TokenRow};
        self.cancel.reset();
        let mut req = match self.client.bulk_insert_with_options(table, &["*"], SqlBulkCopyOption::TableLock.into(), &[]).await {
            Ok(r) => r,
            Err(e) => return Err(failed(&mut self.shell, &e, Stage::Query)),
        };
        // Whether every row came, or the error of the row that could not be written.
        let mut sent = Ok(false);
        'rows: while let Some(data) = load.data.recv().await {
            let driver::LoadData::Rows { first, rows } = data else {
                sent = Ok(true);
                break;
            };
            out.heard();
            for (i, values) in rows.into_iter().enumerate() {
                let mut row = TokenRow::with_capacity(values.len() + 1);
                row.push(ColumnData::I64(Some((first + i as u64) as i64)));
                for v in values {
                    row.push(match v {
                        Loaded::Text(t) => ColumnData::String(t.map(Into::into)),
                        Loaded::Bytes(b) => ColumnData::Binary(b.map(Into::into)),
                    });
                }
                if let Err(e) = req.send(row).await {
                    sent = Err(e);
                    break 'rows;
                }
            }
        }
        match sent {
            Ok(true) => match req.finalize().await {
                Ok(r) => {
                    out.message(Message::rows_affected(r.total()));
                    Ok(())
                }
                Err(e) => {
                    let err = failed(&mut self.shell, &e, Stage::Query);
                    // An Attention may be out and its acknowledgement unread (see `run_inner`).
                    if self.cancel.asked() {
                        self.shell.give_up();
                    }
                    Err(err)
                }
            },
            // The rows stopped coming: the upload was cancelled, or its source failed. What came
            // is finished, without the Attention a cancel asked for.
            Ok(false) => {
                req.forget_attention();
                match req.finalize().await {
                    Ok(_) => {
                        out.cancelled();
                        Ok(())
                    }
                    Err(e) => Err(failed(&mut self.shell, &e, Stage::Query)),
                }
            }
            // A row that could not be written is taken back out of what is buffered, and the
            // rows before it are finished, so the answer can be read; a connection whose write
            // broke off refuses that at once, and is gone.
            Err(e) => {
                let _ = req.finalize().await;
                Err(failed(&mut self.shell, &e, Stage::Query))
            }
        }
    }

    /// The result columns of `sql` without running it, for `check_sql`: the server's description
    /// of it in the session's database ([`MssqlSession::describe`]).
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError> {
        // Describing compiles the statement and runs nothing.
        let described = self.describe(None, sql).await.map_err(DbError::at_prepare)?;
        Ok(described.into_iter().filter(|d| !d.hidden).map(|d| column(d.name.unwrap_or_default(), d.system_type)).collect())
    }

    /// What the login can do, for a session that runs an MCP client's SQL (PLAN-MCP section 7);
    /// the other servers' sessions for the client are read-only. `BEGIN TRAN … ROLLBACK TRAN`
    /// undoes ordinary writes but not all of them, so only a login that is shown to do no more
    /// than read is let through, and one with Entra ID where the user approved the run. What shows
    /// it is [`rights`]'s.
    ///
    /// A check that was cancelled, lost its connection, or waited in vain for somebody else's
    /// lock is the error it ended with. After any other error, and without the answer expected,
    /// nothing is known of the login.
    ///
    /// It runs as any batch of the session's does ([`driver::counted`]), so a cancel reaches it,
    /// and one the server does not answer ends it with the session. After `within` it is
    /// cancelled the same way, so by then the server has stopped it, or the session is given up.
    async fn rights(&mut self, within: Duration) -> Result<Rights, DbError> {
        let sql = rights::question(self.edition, self.auth);
        let cancel = self.shell.cancel();
        let mut answer = rights::Answer::default();
        let mut late = false;
        let summary = {
            let check = driver::counted(self, Work::Run(&sql), &mut answer);
            tokio::pin!(check);
            tokio::select! {
                summary = &mut check => summary,
                () = tokio::time::sleep(within) => {
                    late = true;
                    cancel.cancel();
                    check.await
                }
            }
        };
        if summary.cancelled && late {
            let mut note = format!("the server did not answer within {} s", within.as_secs());
            if !self.is_alive() {
                note.push_str(", nor the cancel after it, so the session was closed; the next run connects again");
            }
            return Ok(Rights::Unknown { why: refusal::RIGHTS_LATE, note });
        }
        if summary.cancelled {
            return Err(DbError::new(Stage::Query, "the check of the login's rights was cancelled"));
        }
        match summary.error {
            Some(mut e) if !self.is_alive() || rights::ends(&e) => {
                // Its line is one of the check's, not of the client's SQL.
                e.position = None;
                Err(e)
            }
            Some(e) => Ok(Rights::Unknown { why: refusal::RIGHTS_UNANSWERED, note: e.message }),
            None => answer.read(self.auth),
        }
    }

    /// The plan as SQL Server's showplan, a session setting: while it is on, the session
    /// answers each statement with its plan and runs nothing, so the statement itself is sent.
    async fn explain(&mut self, stmt: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        if let Err(e) = driver::quiet(self, "SET SHOWPLAN_XML ON").await {
            // The server may have run the SET before the cancel or the error came (it runs the
            // SET, then takes the cancel), and a session that may be in showplan mode would
            // answer the next statements with plans: it is given up.
            self.give_up();
            return Err(e);
        }
        let r = self.run(stmt, out).await;
        // Left on, the session's later statements would come back as plans.
        if driver::quiet(self, "SET SHOWPLAN_XML OFF").await.is_err() {
            self.give_up();
        }
        r
    }

    fn read_plan(rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
        crate::plan::mssql(rows)
    }

    /// SQL Server has no read-only transaction: the client's statement runs in one that is rolled
    /// back, and only a login that is shown to do no more than read gets there ([`Driver::rights`]).
    fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        Some(("BEGIN TRAN", "IF @@TRANCOUNT > 0 ROLLBACK TRAN"))
    }

    fn wait_limits(&self) -> &'static [&'static str] {
        &["SET LOCK_TIMEOUT 3000"]
    }
}
