//! The terminal where no port provides its settings yet: the echo cannot be turned off, so
//! what is typed shows, and there is no console to borrow.

use std::io;

pub(super) struct EchoOff {}

impl EchoOff {
    pub(super) fn new() -> io::Result<EchoOff> {
        Ok(EchoOff {})
    }
}

pub(super) fn use_parent_console() {}
