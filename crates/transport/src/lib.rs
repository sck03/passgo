//! TLS 1.3 HTTP/2 and HTTP/3 extended CONNECT, request-scoped channels.
mod admission;
#[cfg(test)]
mod admission_tests;
mod channel;
mod datagram;
#[cfg(test)]
mod datagram_tests;
#[cfg(test)]
mod download_tests;
mod h2_transport;
mod h3_transport;
mod lifecycle;
mod parameters;
pub use parameters::{Congestion, Parameters};
#[cfg(test)]
mod probes;
mod socket;
pub mod tls;
mod url_test;
use bytes::Bytes;
pub use channel::{Event, NativeDatagramObservation, Stream};
pub use datagram::{DatagramBudget, DatagramCounters, DatagramPressure};
pub use h2_transport::{serve as serve_h2, serve_with_parameters as serve_h2_with_parameters};
pub use h3_transport::{
    endpoint as h3_endpoint, serve as serve_h3, serve_with_parameters as serve_h3_with_parameters,
};
use passgo_protocol::Protocol;
use serde::{Deserialize, Serialize};
pub use socket::{
    server_listeners, server_listeners_with_parameters, tcp_listener, tcp_udp_listeners,
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
pub use url_test::ProbeUrl;
mod trace;
pub use trace::TraceId;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reliable stream ended at a record boundary")]
    Eof,
    #[error("transport closed")]
    Closed,
    #[error("TLS validation/handshake failed")]
    Tls,
    #[error("transport unavailable")]
    Connect,
    #[error("HTTP authentication failed")]
    Auth,
    #[error("transport capability unavailable")]
    Capability,
    #[error("transport timeout")]
    Timeout,
    #[error("connection stream credit is busy")]
    Busy,
    #[error("invalid HTTP response")]
    Http,
    #[error("{0}")]
    Wire(#[from] passgo_protocol::Error),
    #[error("I/O failure")]
    Io(#[from] std::io::Error),
}
impl Error {
    /// Transport loss classification only. Callers still own replay/lease policy.
    pub fn is_connection_lost(&self) -> bool {
        matches!(
            self,
            Self::Closed | Self::Eof | Self::Io(_) | Self::Connect | Self::Timeout
        )
    }
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Carrier {
    H2,
    H3,
}

/// Drive the actual control stream until the peer enables extended CONNECT.
/// Before handoff there is a single driver owner; cancellation leaves no
/// detached task. The first poll of the long-lived driver installs its waker.
async fn wait_for_connect<T>(
    mut drive: impl FnMut(&mut std::task::Context<'_>) -> std::task::Poll<T>,
    enabled: impl Fn() -> Option<bool>,
) -> Result<()> {
    use std::task::Poll;
    let ready = std::future::poll_fn(|cx| {
        if drive(cx).is_ready() {
            Poll::Ready(Err(Error::Closed))
        } else {
            match enabled() {
                Some(true) => Poll::Ready(Ok(())),
                Some(false) => Poll::Ready(Err(Error::Capability)),
                None => Poll::Pending,
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(3), ready)
        .await
        // Silence does not establish that the peer lacks an extension. Keep
        // the readiness deadline distinct from an explicit capability error.
        .map_err(|_| Error::Timeout)?
}

#[derive(Clone)]
pub struct Identity {
    pub id: String,
    pub cancel: CancellationToken,
}
pub struct Incoming {
    /// Actual ingress port, supplied by the listener rather than peer headers.
    pub local_port: u16,
    pub identity: Identity,
    pub protocol: Protocol,
    pub stream: Stream,
}
#[derive(Clone)]
pub struct Gateway {
    /// One preparation budget across every listener and carrier in the process.
    pub pending: Arc<tokio::sync::Semaphore>,
    /// Core-owned memory reservation, acquired once after successful authentication.
    pub reserve_connection: ConnectionAdmission,
    pub authenticate: Authenticator,
    pub capabilities: Arc<dyn Fn(&Identity) -> Bytes + Send + Sync>,
    /// Owner-authorized, bounded YAML exports; no proxy identity or target allocation.
    pub download: Option<Downloader>,
    pub incoming: mpsc::Sender<Incoming>,
    pub path: String,
}
pub type Authenticator = Arc<dyn Fn(&str) -> Option<Identity> + Send + Sync>;
pub type ConnectionReservation = Box<dyn Send + Sync>;
pub type ConnectionAdmission = Arc<dyn Fn(Carrier) -> Option<ConnectionReservation> + Send + Sync>;
pub type Downloader = Arc<dyn Fn(&str) -> Option<Bytes> + Send + Sync>;
fn download_response(length: usize) -> http::Response<()> {
    http::Response::builder()
        .header(
            http::header::CONTENT_TYPE,
            "application/yaml; charset=utf-8",
        )
        .header(http::header::CONTENT_LENGTH, length)
        .header(http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .body(())
        .expect("constant download headers")
}
impl Gateway {
    pub(crate) fn authorize(&self, headers: &http::HeaderMap) -> Option<Identity> {
        if headers.get_all(http::header::AUTHORIZATION).iter().count() != 1 {
            return None;
        }
        let s = headers
            .get(http::header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        if s.len() != 64 {
            return None;
        }
        (self.authenticate)(s)
    }
}
pub struct ClientConnection {
    capacity: std::sync::OnceLock<Box<dyn Send + Sync>>,
    streams: std::sync::atomic::AtomicUsize,
    pub(crate) inner: ClientInner,
    pub(crate) _tasks: channel::Tasks,
    pub(crate) _endpoint: Option<quinn::Endpoint>,
    pub peer: SocketAddr,
    pub carrier: Carrier,
}
pub(crate) enum ClientInner {
    H2(Mutex<h2::client::SendRequest<Bytes>>),
    H3 {
        sender: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
        conn: quinn::Connection,
        routes: channel::Routes,
    },
}
/// Immutable TLS preparation; no sockets or idle network activity are retained.
#[derive(Clone)]
pub struct ClientTls {
    config: Arc<rustls::ClientConfig>,
    carrier: Carrier,
    parameters: Parameters,
}
impl ClientTls {
    pub fn new(ca: Option<&[u8]>, carrier: Carrier) -> Result<Self> {
        Ok(Self {
            config: tls::client(
                ca,
                match carrier {
                    Carrier::H2 => b"h2",
                    Carrier::H3 => b"h3",
                },
            )?,
            carrier,
            parameters: Parameters::default(),
        })
    }
    pub fn with_parameters(mut self, parameters: Parameters) -> Self {
        self.parameters = parameters;
        self
    }
    pub fn parameters(&self) -> Parameters {
        self.parameters
    }
}
impl ClientConnection {
    /// Passive receive observations; this never creates a request or probe.
    pub fn native_datagram_observation(&self) -> Option<NativeDatagramObservation> {
        match &self.inner {
            ClientInner::H3 { conn, routes, .. } => Some(routes.observation(conn)),
            ClientInner::H2(_) => None,
        }
    }
    /// Keep a core-supplied lifetime owner until all requests release the connection.
    pub fn hold_capacity(&self, owner: impl Send + Sync + 'static) -> Result<()> {
        self.capacity
            .set(Box::new(owner))
            .map_err(|_| Error::Connect)
    }
    pub fn active_streams(&self) -> usize {
        self.streams.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// A local scheduling hint for choosing among existing connections. It
    /// neither reserves a stream nor overrides negotiated peer credit.
    pub fn submission_backlogged(&self) -> bool {
        match &self.inner {
            ClientInner::H2(sender) => sender.try_lock().is_err(),
            ClientInner::H3 { conn, routes, .. } => routes.submission_backlogged(conn),
        }
    }
    async fn stream_limit(&self, configured: usize) -> usize {
        let peer = match &self.inner {
            ClientInner::H2(sender) => sender.lock().await.current_max_send_streams(),
            ClientInner::H3 { .. } => usize::MAX,
        };
        if configured == 0 {
            peer
        } else {
            peer.min(configured)
        }
    }
    pub async fn has_capacity(&self, configured: usize) -> bool {
        self.active_streams() < self.stream_limit(configured).await
    }
    pub fn path_sample(&self) -> Option<passgo_protocol::folio::PathSample> {
        match &self.inner {
            ClientInner::H3 { conn, .. } if conn.close_reason().is_none() => {
                Some(path_sample(conn))
            }
            _ => None,
        }
    }
    /// Static local reason only; never exposes a peer's raw QUIC reason bytes.
    pub fn failure_reason(&self) -> Option<&'static str> {
        match &self.inner {
            ClientInner::H2(_) => None,
            ClientInner::H3 { conn, .. } => conn.close_reason().map(|reason| match reason {
                quinn::ConnectionError::TimedOut => "QUIC_TIMEOUT",
                quinn::ConnectionError::ApplicationClosed(_) => "PEER_CLOSED",
                quinn::ConnectionError::ConnectionClosed(_) => "PEER_TRANSPORT_CLOSED",
                quinn::ConnectionError::TransportError(_) => "QUIC_PROTOCOL_ERROR",
                quinn::ConnectionError::LocallyClosed => "LOCAL_CLOSED",
                quinn::ConnectionError::Reset => "PEER_RESET",
                _ => "QUIC_CONNECTION_FAILED",
            }),
        }
    }
    /// Inspect established transport state without sending traffic.
    pub async fn is_closed(&self) -> bool {
        match &self.inner {
            ClientInner::H2(sender) => {
                let mut sender = sender.lock().await;
                matches!(
                    futures_util::poll!(std::future::poll_fn(|cx| sender.poll_ready(cx))),
                    std::task::Poll::Ready(Err(_))
                )
            }
            ClientInner::H3 { conn, .. } => conn.close_reason().is_some(),
        }
    }
    /// Current payload space for a request datagram, including the conservative
    /// request-ID allowance used by Stream. Both H3 and QUIC must allow it.
    pub async fn native_limit(&self) -> usize {
        use h3::ConnectionState;
        match &self.inner {
            ClientInner::H3 { sender, conn, .. } if sender.settings().enable_datagram() => {
                channel::native_limit(conn)
            }
            _ => 0,
        }
    }
    pub async fn connect(
        addr: SocketAddr,
        name: &str,
        ca: Option<&[u8]>,
        carrier: Carrier,
    ) -> Result<Arc<Self>> {
        Self::connect_prepared(addr, name, ClientTls::new(ca, carrier)?).await
    }
    pub async fn connect_prepared(
        addr: SocketAddr,
        name: &str,
        tls: ClientTls,
    ) -> Result<Arc<Self>> {
        Self::connect_observed(addr, name, tls, || {}).await
    }
    /// Report the transition from verified TLS to HTTP setup. The observer
    /// must not block; it receives no address, headers or peer-supplied data.
    pub async fn connect_observed(
        addr: SocketAddr,
        name: &str,
        tls: ClientTls,
        on_secure: impl FnOnce(),
    ) -> Result<Arc<Self>> {
        tokio::time::timeout(Duration::from_secs(8), async {
            match tls.carrier {
                Carrier::H2 => {
                    h2_transport::connect(addr, name, tls.config, tls.parameters, on_secure).await
                }
                Carrier::H3 => {
                    h3_transport::connect(addr, name, tls.config, tls.parameters, on_secure).await
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
    pub async fn open(
        self: &Arc<Self>,
        authority: &str,
        path: &str,
        token: &str,
        p: Protocol,
    ) -> Result<Stream> {
        self.open_limited(authority, path, token, p, 0).await
    }
    pub async fn open_limited(
        self: &Arc<Self>,
        authority: &str,
        path: &str,
        token: &str,
        p: Protocol,
        configured: usize,
    ) -> Result<Stream> {
        let limit = self.stream_limit(configured).await;
        let (request, was_idle) = channel::Request::acquire(self.clone(), limit)?;
        let mut stream = tokio::time::timeout(Duration::from_secs(8), async {
            match self.inner {
                ClientInner::H2(_) => h2_transport::open(self, authority, path, token, p).await,
                ClientInner::H3 { .. } => {
                    h3_transport::open(self, authority, path, token, p, was_idle).await
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)??;
        stream._request = Some(request);
        Ok(stream)
    }
    pub async fn capabilities(self: &Arc<Self>, authority: &str, token: &str) -> Result<Bytes> {
        self.read_capabilities(authority, token, true).await
    }
    /// A pool refresh must not queue behind active streams on a full QUIC carrier.
    /// Once a request stream exists, normal byte backpressure still applies.
    pub async fn try_capabilities(self: &Arc<Self>, authority: &str, token: &str) -> Result<Bytes> {
        self.read_capabilities(authority, token, false).await
    }
    async fn read_capabilities(
        self: &Arc<Self>,
        authority: &str,
        token: &str,
        wait_for_stream: bool,
    ) -> Result<Bytes> {
        tokio::time::timeout(Duration::from_secs(8), async {
            match self.inner {
                ClientInner::H2(_) => h2_transport::capabilities(self, authority, token).await,
                ClientInner::H3 { .. } => {
                    h3_transport::capabilities(self, authority, token, wait_for_stream).await
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
}
fn path_sample(conn: &quinn::Connection) -> passgo_protocol::folio::PathSample {
    let path = conn.stats().path;
    passgo_protocol::folio::PathSample {
        sent_packets: path.sent_packets,
        lost_packets: path.lost_packets,
        rtt: path.rtt,
        min_rtt: path.min_rtt,
        datagram_mtu: path.current_mtu,
    }
}
pub(crate) fn request(
    authority: &str,
    path: &str,
    token: &str,
    p: Option<Protocol>,
) -> Result<http::Request<()>> {
    let uri = format!("https://{authority}{path}");
    let mut auth =
        http::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Error::Auth)?;
    auth.set_sensitive(true);
    let mut request = http::Request::builder()
        .method(if p.is_some() { "CONNECT" } else { "GET" })
        .uri(uri)
        .header(http::header::AUTHORIZATION, auth)
        .body(())
        .map_err(|_| Error::Http)?;
    if p.is_some() {
        trace::insert(request.headers_mut(), TraceId::new());
    }
    Ok(request)
}
pub(crate) fn status(status: http::StatusCode) -> Result<()> {
    if status.is_success() {
        Ok(())
    } else if status == http::StatusCode::UNAUTHORIZED || status == http::StatusCode::FORBIDDEN {
        Err(Error::Auth)
    } else if status == http::StatusCode::TOO_MANY_REQUESTS {
        Err(Error::Wire(passgo_protocol::Error::QueueLimit))
    } else {
        Err(Error::Capability)
    }
}
