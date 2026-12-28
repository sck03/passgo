//! Only an authenticated, settings-ready connection may escape the pool setup.
use super::*;

// No CONNECT or datagram interface exists at this stage. A 1-RTT GET may use
// the initial settings (RFC 9114 §7.2.4.2); extensions must await peer SETTINGS.
struct Pending {
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
    driver: h3::client::Connection<h3_quinn::Connection, Bytes>,
    sender: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    peer: SocketAddr,
}

impl Pending {
    async fn start(
        peer: SocketAddr,
        name: &str,
        config: Arc<rustls::ClientConfig>,
        parameters: Parameters,
        on_secure: impl FnOnce(),
    ) -> Result<Self> {
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from((*config).clone())
            .map_err(|_| Error::Tls)?;
        let mut config = quinn::ClientConfig::new(Arc::new(crypto));
        config.transport_config(configured_transport(parameters));
        let bind = if peer.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            passgo_socket::udp_std(bind.parse().expect("constant address"))?,
            Arc::new(quinn::TokioRuntime),
        )?;
        let conn = endpoint
            .connect_with(config, peer, name)
            .map_err(|_| Error::Connect)?
            .await
            .map_err(handshake_error)?;
        on_secure();
        let (driver, sender) = h3::client::builder()
            .enable_extended_connect(true)
            .enable_datagram(true)
            .max_field_section_size(8192)
            .build(h3_quinn::Connection::new(conn.clone()))
            .await
            .map_err(|_| Error::Connect)?;
        Ok(Self {
            endpoint,
            conn,
            driver,
            sender,
            peer,
        })
    }

    async fn ready(self) -> Result<Arc<ClientConnection>> {
        let Self {
            endpoint,
            conn,
            mut driver,
            sender,
            peer,
        } = self;
        wait_for_connect(
            |cx| driver.poll_close(cx),
            || match sender.settings() {
                std::borrow::Cow::Borrowed(settings) => Some(settings.enable_extended_connect()),
                // The owned default precedes the peer's SETTINGS and cannot
                // establish whether the extension is supported.
                std::borrow::Cow::Owned(_) => None,
            },
        )
        .await?;
        let routes = channel::routes(&conn);
        let datagrams = channel::datagram_router(conn.clone(), routes.clone());
        let task = tokio::spawn(async move {
            let _ = poll_fn(|cx| driver.poll_close(cx)).await;
        })
        .abort_handle();
        Ok(Arc::new(ClientConnection {
            capacity: Default::default(),
            streams: Default::default(),
            inner: ClientInner::H3 {
                sender,
                conn,
                routes,
            },
            _tasks: Tasks(vec![task, datagrams]),
            _endpoint: Some(endpoint),
            peer,
            carrier: Carrier::H3,
        }))
    }
}

pub(crate) async fn connect(
    addr: SocketAddr,
    name: &str,
    config: Arc<rustls::ClientConfig>,
    parameters: Parameters,
    on_secure: impl FnOnce(),
) -> Result<Arc<ClientConnection>> {
    Pending::start(addr, name, config, parameters, on_secure)
        .await?
        .ready()
        .await
}

impl ClientConnection {
    /// For a single selected H3 peer only, never an address race. Both callbacks
    /// are synchronous milestones, not authorization. No application OPEN here.
    pub async fn connect_h3_with_capabilities(
        addr: SocketAddr,
        name: &str,
        tls: ClientTls,
        authority: &str,
        token: &str,
        on_secure: impl FnOnce(),
        on_ready: impl FnOnce(),
    ) -> Result<(Arc<Self>, Bytes)> {
        if tls.carrier != Carrier::H3 {
            return Err(Error::Capability);
        }
        tokio::time::timeout(Duration::from_secs(8), async {
            let pending = Pending::start(addr, name, tls.config, tls.parameters, on_secure).await?;
            let get = fetch_capabilities(pending.sender.clone(), authority, token, true);
            // Keep both futures owned by this call. Prefer an already available
            // 401/403 to a concurrent close, even if SETTINGS never arrives.
            let (body, connection) = tokio::try_join!(biased; get, async {
                let connection = pending.ready().await?;
                on_ready();
                Ok(connection)
            })?;
            Ok((connection, body))
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
}

fn handshake_error(error: quinn::ConnectionError) -> Error {
    let code = match error {
        quinn::ConnectionError::TransportError(e) => Some(u64::from(e.code)),
        quinn::ConnectionError::ConnectionClosed(e) => Some(u64::from(e.error_code)),
        quinn::ConnectionError::TimedOut => return Error::Timeout,
        _ => None,
    };
    if code.is_some_and(|c| (0x100..0x200).contains(&c)) {
        Error::Tls
    } else {
        Error::Connect
    }
}
