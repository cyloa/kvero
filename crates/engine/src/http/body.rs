//! An answer's body as it arrived, and the reader that decompresses it on the parsing worker
//! thread (`PLAN-APPINSIGHTS.md` section 3, "Reading the response"). The client caps a body
//! as it arrives; the reader caps it once more as it comes out decompressed, at a limit its
//! caller gives: gzip of a few kilobytes can inflate to gigabytes, and a reader without a cap
//! would hand all of it on.

use std::fmt;
use std::io::{self, BufRead, BufReader, Cursor, Read};

use bytes::Bytes;
use flate2::read::MultiGzDecoder;
use hyper::HeaderMap;
use hyper::header::CONTENT_ENCODING;
use kvero_core::driver::{DbError, Stage};

/// The buffer the reader decompresses through: the size the measurement of A1 read with
/// (`docs/dev/measurements.md`).
const READ_BUFFER: usize = 64 * 1024;

/// How a body is compressed. Requests ask for gzip only (`Accept-Encoding: gzip`), so an answer
/// is either that or as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Identity,
    Gzip,
}

impl Encoding {
    /// The encoding `Content-Encoding` names; anything but gzip and none is an error, as it was
    /// not asked for and could not be read.
    pub(super) fn of(headers: &HeaderMap, host: &str) -> Result<Encoding, DbError> {
        let mut encodings: Vec<String> = Vec::new();
        for header in headers.get_all(CONTENT_ENCODING) {
            let Ok(text) = header.to_str() else {
                return Err(DbError::new(Stage::Driver, format!("{host} answered with an unreadable Content-Encoding header")));
            };
            for part in text.split(',') {
                let p = part.trim().to_ascii_lowercase();
                if !p.is_empty() && p != "identity" {
                    encodings.push(p);
                }
            }
        }
        match encodings.as_slice() {
            [] => Ok(Encoding::Identity),
            [one] if one == "gzip" || one == "x-gzip" => Ok(Encoding::Gzip),
            _ => {
                let joined = encodings.join(", ");
                let shown: String = joined.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(40).collect();
                Err(DbError::new(Stage::Driver, format!("{host} answered in an encoding that was not asked for ({shown})")))
            }
        }
    }
}

/// A whole answer as it arrived, still compressed. Cloning it is cheap (the bytes are shared),
/// so a reader can go to a worker thread while the response stays where it is.
#[derive(Clone)]
pub(crate) struct Body {
    data: Bytes,
    encoding: Encoding,
}

impl Body {
    pub(crate) fn new(data: Bytes, encoding: Encoding) -> Body {
        Body { data, encoding }
    }

    /// Its size as it arrived (compressed when it came gzipped): what it takes in memory, as
    /// the client keeps no room beyond it.
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    /// Whether the body arrived compressed and needs decompression when read.
    pub(crate) fn is_compressed(&self) -> bool {
        self.encoding != Encoding::Identity
    }

    /// The bytes its buffer's allocation holds, for a body that is the only owner of its
    /// buffer: what a test compares with [`Body::len`].
    #[cfg(test)]
    pub(crate) fn held(self) -> usize {
        self.data.try_into_mut().map_or(0, |m| m.capacity())
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// A reader of the body as the server meant it, decompressed as it is read, which fails
    /// once more than `limit` bytes would come out of it ([`BodyReader::too_large`]). It owns
    /// what it reads and is `Send`, for the thread that parses it, and is buffered: hand it to
    /// `serde_json::from_reader` as it is. A broken gzip stream is a read error.
    pub(crate) fn reader(&self, limit: u64) -> BodyReader {
        let raw = Cursor::new(self.data.clone());
        let inner = match self.encoding {
            Encoding::Identity => Inner::Plain(raw),
            Encoding::Gzip => Inner::Gzip(Box::new(BufReader::with_capacity(READ_BUFFER, MultiGzDecoder::new(raw)))),
        };
        BodyReader { inner, read: 0, limit, too_large: false }
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Body").field("len", &self.data.len()).field("encoding", &self.encoding).finish()
    }
}

/// The reader [`Body::reader`] gives.
pub(crate) struct BodyReader {
    inner: Inner,
    /// Bytes handed out so far, decompressed.
    read: u64,
    /// The most it hands out.
    limit: u64,
    /// A read failed because the body goes on past `limit`.
    too_large: bool,
}

impl BodyReader {
    /// Whether a read failed because the body is larger than the limit once decompressed: the
    /// caller's error then says that, rather than that the answer is broken.
    pub(crate) fn too_large(&self) -> bool {
        self.too_large
    }
}

enum Inner {
    Plain(Cursor<Bytes>),
    /// Boxed: the decoder's state is large, the plain reader small.
    Gzip(Box<BufReader<MultiGzDecoder<Cursor<Bytes>>>>),
}

impl Read for BodyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let buf = self.fill_buf()?;
        let n = buf.len().min(out.len());
        out[..n].copy_from_slice(&buf[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for BodyReader {
    /// What comes next, up to the limit; past it, an error once more is there to read. The
    /// decoder inflates no more than its buffer ahead, so nothing beyond the limit and that
    /// buffer is ever held.
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let BodyReader { inner, read, limit, too_large } = self;
        let buf = match inner {
            Inner::Plain(r) => r.fill_buf()?,
            Inner::Gzip(r) => r.fill_buf()?,
        };
        let left = limit.saturating_sub(*read);
        if !buf.is_empty() && left == 0 {
            *too_large = true;
            return Err(io::Error::other(format!("the body is larger than {limit} bytes once decompressed")));
        }
        Ok(&buf[..buf.len().min(usize::try_from(left).unwrap_or(usize::MAX))])
    }

    fn consume(&mut self, amount: usize) {
        self.read += amount as u64;
        match &mut self.inner {
            Inner::Plain(r) => r.consume(amount),
            Inner::Gzip(r) => r.consume(amount),
        }
    }
}
