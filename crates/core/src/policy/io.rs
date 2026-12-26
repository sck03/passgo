//! Egress checks stay attached to the socket, including writes resumed after backpressure.
use super::Policy;
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpStream, UdpSocket},
};

fn check(policy: &Policy, peer: SocketAddr) -> io::Result<()> {
    policy.check(peer.ip()).map_err(|error| {
        let kind = if matches!(
            error,
            crate::Error::Protocol(passgo_protocol::Error::Denied)
        ) {
            io::ErrorKind::PermissionDenied
        } else {
            io::ErrorKind::Other
        };
        io::Error::new(kind, error)
    })
}

pub struct EgressTcp {
    pub(super) socket: TcpStream,
    pub(super) policy: Arc<Policy>,
    pub(super) peer: SocketAddr,
}
impl EgressTcp {
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer)
    }
}
impl AsyncRead for EgressTcp {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buffer)
    }
}
impl AsyncWrite for EgressTcp {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        // The policy read lock is released before polling the socket. A Pending
        // write is re-authorized on every poll, rather than only before awaiting it.
        check(&self.policy, self.peer)?;
        Pin::new(&mut self.socket).poll_write(cx, buffer)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

pub struct EgressUdp {
    pub(super) socket: UdpSocket,
    pub(super) policy: Arc<Policy>,
    pub(super) peer: SocketAddr,
}
impl EgressUdp {
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer)
    }
    pub async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.socket.recv(buffer).await
    }
    pub async fn send(&self, buffer: &[u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| {
            check(&self.policy, self.peer)?;
            self.socket.poll_send(cx, buffer)
        })
        .await
    }
}
impl passgo_runtime::io::DatagramIo for EgressUdp {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        EgressUdp::peer_addr(self)
    }
    fn poll_recv(&self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        let mut read = ReadBuf::new(buffer);
        match self.socket.poll_recv(cx, &mut read) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(read.filled().len())),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
    fn poll_send(&self, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        if let Err(error) = check(&self.policy, self.peer) {
            return Poll::Ready(Err(error));
        }
        self.socket.poll_send(cx, buffer)
    }
}
