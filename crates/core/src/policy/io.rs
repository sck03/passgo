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
    net::TcpStream,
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

pub struct EgressTcp<T = TcpStream> {
    pub(super) socket: T,
    pub(super) policy: Arc<Policy>,
    pub(super) peer: SocketAddr,
}
impl EgressTcp {
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer)
    }
    pub(crate) fn into_socket(self) -> passgo_runtime::io::TcpSocket {
        let (reader, writer) = self.socket.into_split();
        passgo_runtime::io::TcpSocket {
            peer: self.peer,
            reader: passgo_runtime::io::TargetReader::new(reader),
            writer: Box::new(EgressTcp {
                socket: writer,
                policy: self.policy,
                peer: self.peer,
            }),
        }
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
impl<T: AsyncWrite + Unpin> AsyncWrite for EgressTcp<T> {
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
