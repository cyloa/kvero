//! Reading the files `ssh` keeps its settings and keys in: ssh_config and known_hosts. `ssh`
//! reads them line by line as bytes and knows no encoding, so a comment in Latin-1 is nothing to
//! it, and must not cost the file here: what the other lines revoke would be lost with it.

use std::io;
use std::path::Path;

/// What a byte that is not UTF-8 reads as ([`read`]). No name or path in use holds it, so a
/// value that does has lost what it said.
pub(crate) const UNREADABLE: char = char::REPLACEMENT_CHARACTER;

/// The text of the file at `path`, each byte that is not UTF-8 read as [`UNREADABLE`]: it costs
/// the word it is in, never the file.
///
/// A file in UTF-16 (PowerShell's `>` writes one) is an error. `ssh` finds no line in it that it
/// knows either, and read as bytes it would pass for a file that says nothing.
pub(crate) fn read(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "it is in UTF-16, which ssh cannot read: save it as UTF-8"));
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}
