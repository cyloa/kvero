//! What the engine's own integration tests reach below the protocol, behind the `testing` feature
//! so the app never carries it: a driver session opened directly, without the core thread, for
//! the checks that must hold whatever reaches the driver (a read-only SQLite session cannot
//! write). The feature also gives [`EngineOptions::isolated`](crate::EngineOptions::isolated),
//! the one way the tests of this crate and of the app start an engine, with an Azure CLI that
//! is not there ([`no_azure_cli`]), or a fake one the test lets run ([`allow_azure_cli`]).

pub use crate::mssql::rights_batch as mssql_rights_batch;
pub use crate::runtime::no_azure_cli;
pub use crate::script::allow_azure_cli;
pub use crate::session::DriverSession;
pub use crate::sqlite::{OpenMode, SqliteSession};
