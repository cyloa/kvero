//! Kvero: configuration, result store, what values mean, the SQL and KQL lexers and the passes
//! over them, the data of the driver interface and Local's storage policy; no network, no UI.
//!
//! Everything here is plain data and pure functions, testable headlessly. The engine builds its
//! drivers against [`driver`], the app its editor, grid and connection list against the rest.

pub mod assist;
pub mod collate;
pub mod config;
pub mod driver;
pub mod export;
pub mod kql;
pub mod local;
pub mod query;
pub mod query_store;
pub mod result;
pub mod schema;
pub mod secrets;
pub mod showplan;
pub mod sql;
pub mod targets;
pub mod upload;
pub mod value;
pub mod words;
