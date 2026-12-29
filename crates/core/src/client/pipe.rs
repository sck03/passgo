//! Local stream bridges share the ingress allowance. The reservation stays
//! live until both halves have closed, including cancellation of a driver.
use super::Client;
use crate::{Result, resources::IngressReservation};
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};

pub(crate) struct End {
    inner: DuplexStream,
    _storage: Arc<IngressReservation>,
}

impl Client {
    pub(crate) fn pipe(&self) -> Result<(End, End)> {
        let limit = self
            .state
            .read()
            .expect("state lock")
            .config
            .resources
            .window_limit(self.slots.buffer_limit());
        let share = self.slots.direction_share(true).max(1).min(limit);
        // A handoff fraction leaves room for the transport and relay buffers.
        let bytes = (share / 4).max(1);
        let storage = Arc::new(self.reserve_ingress(2 * bytes)?);
        let (left, right) = tokio::io::duplex(bytes);
        Ok((
            End {
                inner: left,
                _storage: storage.clone(),
            },
            End {
                inner: right,
                _storage: storage,
            },
        ))
    }
}

impl AsyncRead for End {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for End {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
