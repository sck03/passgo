//! Socket operations supplied by the authorization core; adapters never dial targets.
use std::{
    io,
    net::{IpAddr, SocketAddr},
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite};
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;
pub struct TcpSocket {
    pub peer: SocketAddr,
    pub io: BoxIo,
}
pub trait EgressPolicy: Send + Sync {
    fn check(&self, peer: IpAddr) -> crate::Result<()>;
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
}
pub trait DatagramIo: Send + Sync {
    fn peer_addr(&self) -> io::Result<SocketAddr>;
    fn poll_recv(&self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>>;
    fn poll_send(&self, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>>;
}
pub struct Datagram(Box<dyn DatagramIo>);
impl Datagram {
    pub fn new(io: Box<dyn DatagramIo>) -> Self {
        Self(io)
    }
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.peer_addr()
    }
    pub async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| self.0.poll_recv(cx, buffer)).await
    }
    pub async fn send(&self, buffer: &[u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| self.0.poll_send(cx, buffer)).await
    }
}
