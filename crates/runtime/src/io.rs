//! Socket operations supplied by the authorization core; adapters never dial targets.
use std::{
    io,
    net::{IpAddr, SocketAddr},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    net::{UdpSocket, tcp::OwnedReadHalf},
};
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;
pub struct TcpSocket {
    pub peer: SocketAddr,
    pub reader: TargetReader,
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
}
/// Do not expose the underlying stream. All writes must use the policy-checked half.
pub struct TargetReader(OwnedReadHalf);
impl TargetReader {
    pub fn new(reader: OwnedReadHalf) -> Self {
        Self(reader)
    }
    pub async fn read_with_credit(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !buffer.is_empty() {
            return self.0.read(buffer).await;
        }
        // With no credit, still surface a reset or EOF at the head of the
        // socket. Leave any payload in the kernel until credit is returned.
        if self.0.peek(&mut [0]).await? == 0 {
            return Ok(0);
        }
        // Readable payload would make a second peek immediately ready.
        std::future::pending().await
    }
}
pub trait EgressPolicy: Send + Sync {
    fn check(&self, peer: IpAddr) -> crate::Result<()>;
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
}
pub struct Datagram {
    socket: UdpSocket,
    policy: std::sync::Arc<dyn EgressPolicy>,
    peer: SocketAddr,
}
impl Datagram {
    /// The core supplies a connected socket after DNS and final IP authorization.
    pub fn new(
        socket: UdpSocket,
        policy: std::sync::Arc<dyn EgressPolicy>,
        peer: SocketAddr,
    ) -> Self {
        Self {
            socket,
            policy,
            peer,
        }
    }
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer)
    }
    pub async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        // Tokio's async receive watches ERROR as well as READABLE. Its poll_recv
        // path can miss Linux connected-UDP ICMP errors that have no payload.
        self.socket.recv(buffer).await
    }
    pub async fn send(&self, buffer: &[u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| {
            self.policy.check(self.peer.ip()).map_err(|error| {
                let kind = if matches!(
                    error,
                    crate::Error::Protocol(passgo_protocol::Error::Denied)
                ) {
                    io::ErrorKind::PermissionDenied
                } else {
                    io::ErrorKind::Other
                };
                io::Error::new(kind, error)
            })?;
            self.socket.poll_send(cx, buffer)
        })
        .await
    }
}
