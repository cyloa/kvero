//! No dialog on this system: paths are typed.

use super::{Answer, Request};

pub(super) struct Dialog;

pub(super) fn available() -> bool {
    false
}

pub(super) fn open(_request: Request, _answer: Box<dyn FnOnce(Answer) + Send>) -> Result<Dialog, String> {
    Err("This system has no dialog to choose a file with".into())
}

pub(super) fn run_helper(_args: &[String]) {}
