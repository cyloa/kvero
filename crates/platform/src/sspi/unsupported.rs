//! Systems without SSPI: no login as the signed-in user.

use std::io;

use super::Step;

pub(super) const AVAILABLE: bool = false;

pub(super) enum Negotiate {}

impl Negotiate {
    pub(super) fn new(_target: &str) -> io::Result<Negotiate> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "logging in as the signed-in user is made only on Windows"))
    }

    pub(super) fn step(&mut self, _input: Option<&[u8]>) -> io::Result<Step> {
        match *self {}
    }
}
