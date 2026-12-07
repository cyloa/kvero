//! The control socket where no port provides one yet: binding and connecting fail with
//! `Unsupported`, and no socket counts as reachable. No stream or listener can exist, so their
//! methods are never reached.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "the control socket needs Unix sockets"))
}

#[derive(Debug)]
pub(super) enum Stream {}

impl Stream {
    pub(super) fn try_clone(&self) -> io::Result<Stream> {
        match *self {}
    }

    pub(super) fn shutdown(&self) {
        match *self {}
    }

    pub(super) fn set_read_timeout(&self, _t: Option<Duration>) -> io::Result<()> {
        match *self {}
    }
}

impl Read for Stream {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        match *self {}
    }
}

impl Write for Stream {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        match *self {}
    }

    fn flush(&mut self) -> io::Result<()> {
        match *self {}
    }
}

#[derive(Debug)]
pub(super) enum Listener {}

impl Listener {
    pub(super) fn bind(_path: &Path) -> io::Result<Listener> {
        unsupported()
    }

    pub(super) fn accept(&self) -> io::Result<Stream> {
        match *self {}
    }
}

pub(super) fn connect(_path: &Path) -> io::Result<Stream> {
    unsupported()
}

pub(super) fn socket_reachable(_path: &Path) -> bool {
    false
}

pub(super) fn abstract_socket_reachable(_name: &str) -> bool {
    false
}
