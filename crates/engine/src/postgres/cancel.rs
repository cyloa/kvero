//! PostgreSQL's cancel request: a second stream along the session's route, which names the
//! server process, for one run of the session (see [`crate::cancel`]).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use kvero_core::driver::{DbError, Stage};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::CancelToken;

use super::sniff::{Mode, PgTls, Shared, Sniff};
use crate::cancel::{Runs, SendCancel};
use crate::session::{Route, open_stream};

/// Sends PostgreSQL's cancel request over a second stream along the same route, for one run of
/// the session (see [`crate::cancel`]).
pub(super) struct Canceller {
    pub(super) token: CancelToken,
    pub(super) route: Route,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) tls: PgTls,
    pub(super) runs: Arc<Runs>,
}

impl SendCancel for Canceller {
    async fn cancel(&self, run: u64) -> Result<(), DbError> {
        let t = open_stream(&self.route, &self.host, self.port).await?;
        if !self.runs.commit(run) {
            return Ok(());
        }
        let shared = Shared::default();
        let tls = PgTls { shared: shared.clone(), ..self.tls.clone() };
        let mode = if tls.config.is_some() { Mode::SslReply } else { Mode::Framing };
        self.token
            .cancel_query_raw(Sniff::new(UntilClosed::new(t), shared, mode), tls)
            .await
            .map_err(|e| DbError::new(Stage::Query, format!("the cancel request failed: {e}")))
    }
}

/// The stream of a cancel request. Its shutdown also waits for the server to close its end,
/// which the server does once it has passed the request on to the process it names (as a
/// signal); so a finished request has reached that process, and a query sent after it is not
/// hit by it.
struct UntilClosed<S> {
    inner: S,
    shut: bool,
}

impl<S> UntilClosed<S> {
    fn new(inner: S) -> UntilClosed<S> {
        UntilClosed { inner, shut: false }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for UntilClosed<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for UntilClosed<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.shut {
            ready!(Pin::new(&mut this.inner).poll_shutdown(cx))?;
            this.shut = true;
        }
        let mut buf = [0u8; 256];
        loop {
            let mut b = ReadBuf::new(&mut buf);
            match ready!(Pin::new(&mut this.inner).poll_read(cx, &mut b)) {
                Ok(()) if !b.filled().is_empty() => {}
                // The end, or a reset: either way the server is done with the request.
                _ => return Poll::Ready(Ok(())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::{Future, poll_fn};
    use std::time::Duration;

    use super::*;

    /// A cancel request counts as finished only once the server has closed its end.
    #[tokio::test(flavor = "current_thread")]
    async fn a_cancel_stream_shuts_down_when_the_server_closes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (client, mut server) = tokio::io::duplex(64);
        let mut stream = UntilClosed::new(client);
        stream.write_all(b"cancel").await.unwrap();
        let mut shutdown = std::pin::pin!(stream.shutdown());
        let pending = poll_fn(|cx| Poll::Ready(shutdown.as_mut().poll(cx).is_pending())).await;
        assert!(pending);
        let mut got = Vec::new();
        server.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"cancel", "the request went out, then the end of it");
        let pending = poll_fn(|cx| Poll::Ready(shutdown.as_mut().poll(cx).is_pending())).await;
        assert!(pending, "the server has not closed yet");
        server.write_all(b"bye").await.unwrap();
        drop(server);
        tokio::time::timeout(Duration::from_secs(5), shutdown).await.expect("done once the server closed").unwrap();
    }
}
