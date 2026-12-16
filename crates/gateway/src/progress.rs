//! A connection whose writes must make progress: one whose client stops reading fails once a write
//! has waited `timeout`, so an unread answer can't hold what it holds forever.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

pub struct WriteProgress<S> {
    inner: S,
    timeout: Duration,
    /// Since the write now waiting began to wait.
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<S> WriteProgress<S> {
    pub fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            stalled: None,
        }
    }

    /// `polled`, a write's poll, or an error once writes have waited `timeout`.
    fn progress<T>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if polled.is_ready() {
            self.stalled = None;
            return polled;
        }
        let timeout = self.timeout;
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        if stalled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the client read nothing for the idle timeout",
            )));
        }
        Poll::Pending
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WriteProgress<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteProgress<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write(cx, buf);
        this.progress(cx, polled)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.progress(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_flush(cx);
        this.progress(cx, polled)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_shutdown(cx);
        this.progress(cx, polled)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::Instant;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_write_fails_once_it_waits_the_timeout_and_slow_progress_never_fails() {
        let timeout = Duration::from_secs(60);
        let (mut client, server) = tokio::io::duplex(64);
        let mut written = WriteProgress::new(server, timeout);
        let reading = tokio::spawn(async move {
            let mut read = [0u8; 64];
            for _ in 0..4 {
                tokio::time::sleep(timeout / 2).await;
                client.read_exact(&mut read).await.unwrap();
            }
            client
        });
        let started = Instant::now();
        written.write_all(&[b'a'; 256]).await.unwrap();
        assert!(
            started.elapsed() > timeout,
            "slower than the timeout, but never stalled as long"
        );
        let _client = reading.await.unwrap();

        let stalled = Instant::now();
        let error = written.write_all(&[b'a'; 256]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(stalled.elapsed(), timeout);
    }

    #[tokio::test]
    async fn a_flush_and_a_shutdown_reach_the_stream_beneath() {
        let (mut client, server) = tokio::io::duplex(64);
        let mut written =
            WriteProgress::new(tokio::io::BufWriter::new(server), Duration::from_secs(60));
        written.write_all(b"the answer's last bytes").await.unwrap();
        written.flush().await.unwrap();
        let mut read = [0u8; 23];
        let within = Duration::from_secs(5);
        tokio::time::timeout(within, client.read_exact(&mut read))
            .await
            .expect("the flush sent them")
            .unwrap();
        assert_eq!(&read, b"the answer's last bytes");
        written.shutdown().await.unwrap();
        let mut rest = Vec::new();
        let ended = tokio::time::timeout(within, client.read_to_end(&mut rest)).await;
        assert_eq!(ended.expect("the shutdown ended it").unwrap(), 0);
    }
}
