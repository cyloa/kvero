//! Kvero: the core thread, the database drivers, the Local scratch database and history.
//!
//! The application talks to the engine through [`Engine`]: it sends [`Command`]s and receives
//! [`Event`]s, and a wake callback it supplies tells it that events are waiting. The engine runs
//! one tokio current-thread runtime on its own thread (PLAN section 6). It owns the SSH sessions
//! (through [`kvero_ssh::SshManager`]), one database session per query tab, one schema session
//! per connection, the Local scratch database and the history file.
//!
//! Drivers: PostgreSQL, SQL Server, MySQL and MariaDB, SQLite, and Azure Monitor Logs, each implementing the
//! `Driver` trait of `driver.rs`. They stay inside the crate: the application reaches a database
//! only through the protocol. The few types it needs from the modules are re-exported here, and
//! the `testing` feature opens a driver session to the engine's own integration tests.

// Azure Monitor Logs: KQL over HTTPS (PLAN-APPINSIGHTS).
mod azure_logs;
mod azure_view;
mod cancel;
mod catalog;
mod delivery;
mod driver;
mod entra;
mod handover;
mod history;
// The HTTPS client, which Azure Monitor Logs speaks.
mod http;
mod local;
mod login;
mod mssql;
mod mysql;
mod plan;
mod postgres;
mod prompt;
mod runtime;
// Programs the user names, run before connecting (PLAN-CONNECT-SCRIPT).
mod script;
mod secret_queue;
mod session;
mod sqlite;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod tls;
mod watch;

/// What the connection form's "Find…" lists ([`Command::FindAzureTargets`]).
pub use azure_logs::{AzureResource, AzureResources};
pub use azure_view::ListScope;
pub use history::{History, HistoryEntry, HistoryLimits, HistoryRun, NewHistoryEntry, Source as HistorySource};
/// The proxy settings of [`EngineOptions::proxy`].
pub use http::ProxyEnv;
/// The SSH types that appear in [`PromptKind`] and [`Answer`].
pub use kvero_ssh::{ChainHop, Destination, HopChain, HostKeyDecision, KeyboardInteractive, LoginTarget, SshEnv, UnknownHostKey};
pub use local::{LOCAL_CONNECTION_ID, PinColumn, PinInfo, Pinned, Watched, local_connection};
pub use prompt::{Answer, PromptKind, ssh_place};
pub use runtime::{
    Command, Delivery, Engine, EngineOptions, Estimate, Event, ExportId, ExportSource, JobEnd, PinRequest, PinStage, RefreshId, Refusal, RunEvent, RunId,
    SessionId, Split, TabEvent, TabId, TabState, TargetColumn, TemporaryEvent, UploadEvent, UploadId, UploadPrepared, UploadSource, UploadSpec, UploadStage,
    Uploaded, Wake, WatchEnd, WatchEvent, WatchId, WatchRequest,
};
pub use script::{ScriptEvent, ScriptReason};
pub use session::{SessionInfo, SignedIn, TxState};

/// That this build can connect to a SQL Server that knows only outdated TLS (the `legacy-tls`
/// feature, OpenSSL): the connection form offers `tls_legacy` only then. Without it, a profile's
/// `tls_legacy` is kept but not used, and a server that refuses the handshake is an error that
/// says why.
pub const LEGACY_TLS: bool = cfg!(feature = "legacy-tls");
