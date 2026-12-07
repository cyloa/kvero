//! The clipboard where no port provides one yet: copying fails and pasting finds nothing.

use std::io;

use super::Picture;

pub(super) fn copy_text(_text: &str) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no clipboard on this system"))
}

pub(super) fn copy_image(_picture: &Picture) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no clipboard on this system"))
}

pub(super) fn read_text() -> Option<String> {
    None
}
