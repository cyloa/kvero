//! Noticing that the server closed a database connection while the session was idle, so that the
//! next run connects again first instead of failing on the dead connection (PLAN section 7).
//!
//! SQL Server and MySQL send nothing between requests, and their client libraries read the socket
//! only while a request is answered: a connection the server dropped (idle timeout, `KILL`, a
//! restart) shows up only when the next batch is sent, which then fails. [`Watched`] wraps the
//! byte stream under the driver, and [`Watch::closed`] looks at it before a batch is sent: a read
//! that does not wait tells whether the stream has reached its end. Bytes that read finds are kept
//! and handed to the driver with its next read, so nothing is lost or reordered.
//!
//! The check only ever reads; it never sends anything, so it cannot cost a round trip, and it
//! never resends a batch.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::session::Transport;

/// Bytes the check may take in on one look before it stops (the server is not supposed to send
/// anything while idle; whatever it did send before closing is kept for the driver).
const PEEK_LIMIT: usize = 64 * 1024;

struct Inner {
    stream: Transport,
    /// Bytes read by the check, not yet handed to the driver.
    held: Vec<u8>,
    /// Where the driver's next read starts in `held`.
    start: usize,
    /// The check saw the stream end after `held`, which the driver reads once `held` is out.
    end: Option<End>,
    /// The stream ended, or failed, at some point (seen by the check or by the driver).
    closed: bool,
    /// The waker of the driver's last read that had to wait: a check replaces it in the stream
    /// with its own, so it is woken after a check to register again.
    reader: Option<Waker>,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a stream the check looked at ended.
#[derive(Clone, Copy)]
enum End {
    /// The other side closed it.
    Closed,
    /// Reading it failed so.
    Failed(io::ErrorKind),
}

/// The stream a driver reads and writes, watched for its end. The lock is only held inside a
/// single poll, never across an await, so the driver and the check never wait for each other.
pub(crate) struct Watched(Arc<Mutex<Inner>>);

/// The session's side of a [`Watched`] stream.
#[derive(Clone)]
pub(crate) struct Watch(Arc<Mutex<Inner>>);

/// Wraps `stream`; the driver gets the stream, the session keeps the watch.
pub(crate) fn watch(stream: Transport) -> (Watched, Watch) {
    let inner = Arc::new(Mutex::new(Inner { stream, held: Vec::new(), start: 0, end: None, closed: false, reader: None }));
    (Watched(inner.clone()), Watch(inner))
}

impl Watch {
    /// True once the stream has ended or failed. Looks at the stream without waiting, so call it
    /// only while no request is under way (between runs).
    pub(crate) fn closed(&self) -> bool {
        let mut g = lock(&self.0);
        if g.closed {
            return true;
        }
        let mut cx = Context::from_waker(Waker::noop());
        let mut buf = [0u8; 8192];
        while g.held.len() - g.start < PEEK_LIMIT {
            let mut rb = ReadBuf::new(&mut buf);
            match Pin::new(&mut g.stream).poll_read(&mut cx, &mut rb) {
                Poll::Pending => break,
                Poll::Ready(Ok(())) if rb.filled().is_empty() => {
                    g.end = Some(End::Closed);
                    g.closed = true;
                    break;
                }
                Poll::Ready(Ok(())) => {
                    let n = rb.filled().len();
                    g.held.extend_from_slice(&buf[..n]);
                }
                Poll::Ready(Err(e)) => {
                    g.end = Some(End::Failed(e.kind()));
                    g.closed = true;
                    break;
                }
            }
        }
        let closed = g.closed;
        if let Some(w) = g.reader.take() {
            w.wake();
        }
        closed
    }
}

impl AsyncRead for Watched {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut g = lock(&self.0);
        if g.start < g.held.len() {
            let n = (g.held.len() - g.start).min(buf.remaining());
            let start = g.start;
            buf.put_slice(&g.held[start..start + n]);
            g.start += n;
            if g.start == g.held.len() {
                g.held.clear();
                g.start = 0;
            }
            return Poll::Ready(Ok(()));
        }
        if let Some(end) = g.end.take() {
            return Poll::Ready(match end {
                End::Closed => Ok(()),
                End::Failed(kind) => Err(io::Error::new(kind, "the connection was closed")),
            });
        }
        let before = buf.filled().len();
        let r = Pin::new(&mut g.stream).poll_read(cx, buf);
        match &r {
            Poll::Pending => g.reader = Some(cx.waker().clone()),
            Poll::Ready(Ok(())) if buf.filled().len() == before && buf.remaining() > 0 => g.closed = true,
            Poll::Ready(Err(_)) => g.closed = true,
            Poll::Ready(Ok(())) => {}
        }
        r
    }
}

impl AsyncWrite for Watched {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut lock(&self.0).stream).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut lock(&self.0).stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut lock(&self.0).stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn sees_the_end_and_keeps_what_came_before_it() {
        let (a, mut b) = tokio::io::duplex(1024);
        let (mut w, watch) = watch(Box::new(a));
        assert!(!watch.closed(), "nothing sent yet");
        w.write_all(b"ping").await.unwrap();
        let mut got = [0u8; 4];
        b.read_exact(&mut got).await.unwrap();
        // The peer says something and hangs up while the session is idle.
        b.write_all(b"bye").await.unwrap();
        drop(b);
        assert!(watch.closed());
        assert!(watch.closed(), "stays closed");
        let mut rest = Vec::new();
        w.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"bye");
    }

    #[tokio::test]
    async fn a_check_does_not_lose_a_waiting_reader() {
        let (a, mut b) = tokio::io::duplex(1024);
        let (mut w, watch) = watch(Box::new(a));
        let reader = tokio::spawn(async move {
            let mut got = [0u8; 5];
            w.read_exact(&mut got).await.map(|_| got)
        });
        tokio::task::yield_now().await;
        assert!(!watch.closed());
        b.write_all(b"hello").await.unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), reader).await.unwrap().unwrap().unwrap();
        assert_eq!(&got, b"hello");
        assert!(!watch.closed());
    }
}
