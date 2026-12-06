//! Bound inactivity while awaiting response headers, including upload backpressure.
use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
    time::Instant,
};

pub(super) struct ProgressIo<T> {
    inner: T,
    writes: watch::Sender<Instant>,
}
impl<T> ProgressIo<T> {
    pub(super) fn new(inner: T) -> (Self, watch::Receiver<Instant>) {
        let (writes, observer) = watch::channel(Instant::now());
        (Self { inner, writes }, observer)
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for ProgressIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buffer)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for ProgressIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, bytes);
        if matches!(result, Poll::Ready(Ok(n)) if n > 0) {
            self.writes.send_replace(Instant::now());
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(super) async fn response<F: Future>(
    future: F,
    writes: watch::Receiver<Instant>,
    idle: Duration,
) -> io::Result<F::Output> {
    tokio::pin!(future);
    loop {
        let deadline = *writes.borrow() + idle;
        tokio::select! {
            result = &mut future => return Ok(result),
            _ = tokio::time::sleep_until(deadline) => {
                if Instant::now() >= *writes.borrow() + idle {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test(start_paused = true)]
    async fn writes_extend_idle_deadline_but_stalled_writes_do_not() {
        let (app, mut peer) = tokio::io::duplex(1);
        let (mut app, writes) = ProgressIo::new(app);
        let started = Instant::now();
        let sender = tokio::spawn(async move {
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_secs(20)).await;
                app.write_all(b"x").await.expect("progress");
            }
            // This write stalls once the one-byte pipe fills.
            app.write_all(b"x")
                .await
                .expect("cancelled before completion");
        });
        let reader = tokio::spawn(async move {
            for _ in 0..3 {
                peer.read_u8().await.expect("byte");
            }
            std::future::pending::<()>().await;
        });
        let result = response(
            std::future::pending::<()>(),
            writes,
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(result.expect_err("idle").kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), Duration::from_secs(110));
        sender.abort();
        reader.abort();
    }
}
