//! The data that passes between the engine's database drivers and everything that consumes their
//! output.
//!
//! The drivers themselves are the engine's (its `Driver` trait, kept inside it); what they produce
//! goes to a [`Sink`]: the grid store, a Local SQLite table, or an export file. Rows travel as
//! finished [`Chunk`](crate::result::Chunk)s, so the consumer never decodes per cell. Everything
//! here is plain data and runtime-agnostic.
//!
//! The parts, all named here: the server kinds ([`Engine`]) and their [`Language`], result
//! columns ([`Column`], [`ColumnKind`]), what a server's collation ignores ([`TextRules`]),
//! failures ([`DbError`]), the sink with what steers a run ([`Flow`], [`pause`], [`Summary`],
//! [`CancelHandle`]) and what a driver notes besides its rows ([`RunNote`]), the time range a
//! query of Azure Monitor Logs is sent with ([`TimeRange`], [`AbsoluteRange`], [`RunRange`],
//! [`RangeAsk`]), and what its server says the query cost ([`QueryStats`]).

mod column;
mod engine;
mod error;
mod sink;
// What the server says a query cost (Azure Monitor Logs' statistics).
mod stats;
// What a server's collation ignores when it compares text, and the order of its letters.
mod text;
// The time range of a query, as chosen and as sent.
mod time_range;

pub use self::column::{Column, ColumnKind, FromSchema, SchemaSource};
pub use self::engine::{Engine, Language};
pub use self::error::{Blocked, CertificateProblem, DbError, ErrorCode, HostKeyFailure, KqlCode, Obstacle, ScriptOutput, SqlPosition, SqlState, Stage};
pub use self::sink::{CancelHandle, Flow, Message, MessageLevel, PauseGate, Resume, Resumed, RunNote, Sink, Summary, pause};
pub use self::stats::QueryStats;
pub use self::text::{Alphabet, Forms, TextRules};
pub use self::time_range::{AbsoluteRange, RangeAsk, RunRange, TimeRange, UtcTime};
