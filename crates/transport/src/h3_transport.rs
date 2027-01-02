use crate::{
    channel::{self, Route, Routes, Tasks},
    *,
};
use bytes::Buf;
use futures_util::{
    future::poll_fn,
    stream::{FuturesUnordered, StreamExt},
};
use h3::ConnectionState;
use passgo_protocol::wire::Decoder;
mod setup;
pub(crate) use setup::connect;
#[cfg(test)]
mod tests;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

fn configured_transport(parameters: Parameters) -> Arc<quinn::TransportConfig> {
    static CONFIG: std::sync::OnceLock<Arc<quinn::TransportConfig>> = std::sync::OnceLock::new();
    if parameters == Parameters::default() {
        CONFIG.get_or_init(|| build_transport(parameters)).clone()
    } else {
        build_transport(parameters)
    }
}

fn build_transport(parameters: Parameters) -> Arc<quinn::TransportConfig> {
    let mut config = quinn::TransportConfig::default();
    config
        .max_concurrent_bidi_streams(parameters.request_credit().into())
        .max_concurrent_uni_streams(8u32.into())
        .stream_receive_window(parameters.window.into())
        .receive_window(parameters.connection_window().into())
        .send_window(parameters.connection_window() as u64)
        .datagram_receive_buffer_size(Some(parameters.datagram_bytes()))
        .datagram_send_buffer_size(parameters.datagram_bytes())
        .max_idle_timeout(None)
        .keep_alive_interval(None);
    let controller: Arc<dyn quinn::congestion::ControllerFactory + Send + Sync> =
        match parameters.congestion {
            Congestion::Cubic => Arc::new(quinn::congestion::CubicConfig::default()),
            Congestion::Bbr => Arc::new(quinn::congestion::BbrConfig::default()),
            Congestion::NewReno => Arc::new(quinn::congestion::NewRenoConfig::default()),
        };
    config.congestion_controller_factory(controller);
    Arc::new(config)
}
pub fn endpoint(addr: SocketAddr, tls: Arc<rustls::ServerConfig>) -> Result<quinn::Endpoint> {
    endpoint_from_socket(crate::socket::udp_socket(addr)?, tls)
}
pub(crate) fn endpoint_from_socket(
    socket: std::net::UdpSocket,
    tls: Arc<rustls::ServerConfig>,
) -> Result<quinn::Endpoint> {
    endpoint_configured(socket, tls, Parameters::default())
}
pub(crate) fn endpoint_configured(
    socket: std::net::UdpSocket,
    tls: Arc<rustls::ServerConfig>,
    parameters: Parameters,
) -> Result<quinn::Endpoint> {
    let mut config = server_config(tls)?;
    config.transport_config(configured_transport(parameters));
    Ok(quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(config),
        socket,
        Arc::new(quinn::TokioRuntime),
    )?)
}

pub(crate) fn server_config(tls: Arc<rustls::ServerConfig>) -> Result<quinn::ServerConfig> {
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from((*tls).clone())
        .map_err(|_| Error::Tls)?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(crypto)))
}

// Client/server H3 request halves expose the same operations with distinct types.
macro_rules! bridge {
    ($stream:expr,$conn:expr,$routes:expr,$native:expr,$peer:expr) => {{
        let stream = $stream;
        let id = stream.id();
        let (send, mut recv) = stream.split();
        let (tx, mut outgoing) = mpsc::channel::<channel::Outgoing>(1);
        let (incoming, rx) = mpsc::channel(1);
        let routes: Routes = $routes;
        let (native, native_rx) = routes.inbox();
        let native_active = native.active.clone();
        let datagram_counters = native.counters.clone();
        let errors = incoming.clone();
        routes
            .lock()
            .map_err(|_| Error::Closed)?
            .insert(id.into_inner(), native);
        let mut send = channel::ResetOnDrop::new(send, |send| {
            send.stop_stream(h3::error::Code::H3_REQUEST_CANCELLED);
        });
        let writer = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if message
                    .deadline
                    .is_some_and(|d| tokio::time::Instant::now() >= d)
                {
                    let _ = message.done.send(Ok(false));
                    continue;
                }
                let Some(b) = message.bytes else {
                    let result = send.stream.finish().await.map_err(|_| Error::Closed);
                    if result.is_ok() {
                        send.disarm();
                    }
                    let _ = message.done.send(result.map(|_| true));
                    return;
                };
                if send.stream.send_data(b).await.is_err() {
                    let _ = message.done.send(Err(Error::Closed));
                    drop(outgoing);
                    let _ = errors.send(Err(Error::Closed)).await;
                    return;
                }
                let _ = message.done.send(Ok(true));
            }
        })
        .abort_handle();
        let reader = tokio::spawn(async move {
            let mut decoder = Decoder::opening();
            let result: Result<()> = async {
                while let Some(mut b) = recv.recv_data().await.map_err(|_| Error::Closed)? {
                    while b.has_remaining() {
                        let n = b.remaining().min(65536);
                        let chunk = b.copy_to_bytes(n);
                        channel::deliver(&mut decoder, &chunk, &incoming).await?;
                    }
                }
                decoder.finish()?;
                Ok(())
            }
            .await;
            let _ = incoming.send(Err(result.err().unwrap_or(Error::Eof))).await;
        })
        .abort_handle();
        Stream {
            paired: None,
            pair_outbound: false,
            pair_eof: [false; 2],
            activity: None,
            _request: None,
            trace: Default::default(),
            failed: Default::default(),
            carrier: crate::Carrier::H3,
            tx,
            rx,
            native_rx: Some(native_rx),
            native_next: false,
            native_active,
            datagram_counters,
            datagram: if $native { Some(($conn, id)) } else { None },
            _route: Some(Route {
                routes,
                id: id.into_inner(),
            }),
            _tasks: Tasks(vec![writer, reader]),
            _connection: None,
            peer: $peer,
        }
    }};
}
pub(crate) async fn open(
    c: &Arc<ClientConnection>,
    authority: &str,
    path: &str,
    token: &str,
    p: Protocol,
    was_idle: bool,
) -> Result<Stream> {
    let ClientInner::H3 {
        sender,
        conn,
        routes,
    } = &c.inner
    else {
        return Err(Error::Capability);
    };
    let mut req = request(authority, path, token, Some(p))?;
    let trace = crate::trace::read(req.headers())?;
    req.extensions_mut().insert(
        p.http()
            .parse::<h3::ext::Protocol>()
            .map_err(|_| Error::Capability)?,
    );
    // Opening a stream or writing its headers can wait for QUIC credit. Keep
    // that wait local to this request, not under the connection's sender lock.
    let mut sender = sender.clone();
    let native = sender.settings().enable_datagram();
    // After a capabilities GET or a recently closed request, MAX_STREAMS
    // can lag the response. Replacing an idle connection then repeats that
    // race on every new connection. Only its first reservation waits, within
    // the existing CONNECT timeout. Other requests can use a different carrier
    // only when no stream or headers have been submitted.
    let mut stream = if was_idle {
        sender.send_request(req).await.map_err(|_| Error::Closed)?
    } else {
        sender
            .try_send_request(req)
            .await
            .map_err(|_| Error::Closed)?
            .ok_or(Error::Busy)?
    };
    let response = stream.recv_response().await.map_err(|_| Error::Closed)?;
    status(response.status())?;
    let mut stream = bridge!(stream, conn.clone(), routes.clone(), native, c.peer);
    stream.trace = trace;
    stream._connection = Some(c.clone());
    Ok(stream)
}
pub(crate) async fn capabilities(
    c: &Arc<ClientConnection>,
    authority: &str,
    token: &str,
    wait_for_stream: bool,
) -> Result<Bytes> {
    let ClientInner::H3 { sender, .. } = &c.inner else {
        return Err(Error::Capability);
    };
    fetch_capabilities(sender.clone(), authority, token, wait_for_stream).await
}

async fn fetch_capabilities(
    mut sender: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    authority: &str,
    token: &str,
    wait_for_stream: bool,
) -> Result<Bytes> {
    let req = request(authority, "/capabilities", token, None)?;
    let mut stream = if wait_for_stream {
        sender.send_request(req).await.map_err(|_| Error::Closed)?
    } else {
        sender
            .try_send_request(req)
            .await
            .map_err(|_| Error::Closed)?
            .ok_or(Error::Busy)?
    };
    let finished = stream.finish().await;
    status(
        stream
            .recv_response()
            .await
            .map_err(|_| Error::Closed)?
            .status(),
    )?;
    finished.map_err(|_| Error::Closed)?;
    let mut out = Vec::new();
    while let Some(mut b) = stream.recv_data().await.map_err(|_| Error::Closed)? {
        if out.len() + b.remaining() > 4096 {
            return Err(Error::Http);
        }
        out.extend_from_slice(&b.copy_to_bytes(b.remaining()));
    }
    Ok(out.into())
}
pub async fn serve(
    endpoint: quinn::Endpoint,
    gateway: Gateway,
    cancel: CancellationToken,
) -> Result<()> {
    serve_with_parameters(endpoint, gateway, cancel, Parameters::default()).await
}
pub async fn serve_with_parameters(
    endpoint: quinn::Endpoint,
    gateway: Gateway,
    cancel: CancellationToken,
    settings: impl Into<crate::ListenerSettings>,
) -> Result<()> {
    let local_port = endpoint.local_addr()?.port();
    let settings = settings.into();
    let mut cached = None;
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                let Some(permit) = (gateway.reserve_connection)(crate::ConnectionPhase::Handshake) else {
                    incoming.refuse();
                    continue;
                };
                let parameters = settings.current();
                let connecting = if let Some(template) = &settings.quic {
                    if !matches!(cached, Some((p, _)) if p == parameters) {
                        let mut config = template.clone();
                        config.transport_config(configured_transport(parameters));
                        cached = Some((parameters, Arc::new(config)));
                    }
                    incoming.accept_with(cached.as_ref().expect("installed configuration").1.clone())
                } else {
                    incoming.accept()
                };
                let Ok(connecting) = connecting else { continue };
                let (gateway, cancel) = (gateway.clone(), cancel.clone());
                tasks.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        _ = handle(connecting, gateway, permit, local_port, parameters) => {},
                    }
                });
            }
        }
    }
    endpoint.close(0u32.into(), b"shutdown");
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
mod requests;
async fn handle(
    incoming: quinn::Connecting,
    gateway: Gateway,
    pending: crate::ConnectionReservation,
    local_port: u16,
    parameters: Parameters,
) -> Result<()> {
    let conn = tokio::time::timeout(Duration::from_secs(5), incoming)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Connect)?;
    let peer = conn.remote_address();
    let mut admission = crate::admission::Admission::new(pending, parameters);
    let life = Arc::new(crate::lifecycle::Lifetime::default());
    let mut driver = admission
        .wait(
            h3::server::builder()
                .enable_extended_connect(true)
                .enable_datagram(true)
                .max_field_section_size(8192)
                .build(h3_quinn::Connection::new(conn.clone())),
        )
        .await?
        .map_err(|_| Error::Http)?;
    let routes = channel::routes(&conn);
    let _tasks = Tasks(vec![channel::datagram_router(conn.clone(), routes.clone())]);
    let mut resolving = FuturesUnordered::new();
    let mut replies = FuturesUnordered::new();
    loop {
        // Keep authentication, revocation and idle expiry connection-scoped.
        // No detached task can outlive its admission or queued incoming slot.
        let resolved = tokio::select! {
            _ = life.idle(), if admission.authenticated() => {
                conn.close(0u32.into(), b"no active requests");
                return Ok(());
            }
            result = admission.wait(std::future::pending::<()>()) => return result,
            Some(result) = replies.next(), if !replies.is_empty() => {
                result?;
                continue;
            }
            Some(result) = resolving.next(), if !resolving.is_empty() => result,
            result = driver.accept(), if resolving.len() + replies.len() < parameters.request_credit() as usize => {
                let Some(resolver) = result.map_err(|_| Error::Closed)? else { break };
                resolving.push(tokio::time::timeout(REQUEST_TIMEOUT, resolver.resolve_request()));
                continue;
            }
        };
        let Ok(Ok((request, stream))) = resolved else {
            // Header errors or timeouts affect only their stream. Connection
            // errors are observed by the driver on the next poll.
            continue;
        };
        let reply = requests::prepare(request, &gateway, &mut admission)?;
        let response = requests::respond(
            stream,
            reply,
            &conn,
            &routes,
            driver.settings().enable_datagram(),
            peer,
            life.request(),
            local_port,
        );
        if admission.exhausted() {
            // No further requests are admitted. Give the final 401 time to
            // reach the peer before releasing connection ownership.
            admission.wait(response).await??;
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                admission.wait(async {
                    let _ = driver.shutdown(0).await;
                    conn.closed().await;
                }),
            )
            .await;
            break;
        }
        replies.push(response);
    }
    Ok(())
}
