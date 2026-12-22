//! Everything that differs between operating systems. The other crates use no `libc`, no
//! `std::os::unix` and no Linux-only helper programs (`fc-match`, `wl-copy`, …): they call this
//! crate, which is all a port to another system has to fill in.
//!
//! The crate builds on every system. Where a module needs more than a line or two per system,
//! each system has a submodule of its own (`control/unix.rs`, `themewatch/inotify.rs`), and an
//! `unsupported.rs` beside it stands in where no port has filled one in yet.
//!
//! It also holds the one [`secret::Secret`] type, as the one crate that both `kvero-core` and
//! `kvero-ssh` build on, and for the same reason the calendar every crate counts days with
//! ([`time::days_from_civil`] and its kin).

pub mod certs;
pub mod clipboard;
pub mod control;
pub mod fonts;
pub mod memory;
pub mod net;
pub mod notify;
pub mod paths;
pub mod picker;
pub mod process;
pub mod sandbox;
pub mod secret;
pub mod sspi;
pub mod terminal;
pub mod themewatch;
pub mod time;
