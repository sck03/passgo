use crate::{
    channel::{self, Route, Routes, Tasks},
    *,
};
use bytes::Buf;
use futures_util::future::poll_fn;
use h3::ConnectionState;
use passgo_protocol::wire::Decoder;
mod setup;
pub(crate) use setup::connect;
#[cfg(test)]
mod tests;

pub(crate) const DATAGRAM_SEND_BUFFER: usize = 256 * 1024;

fn transport_config() -> Arc<quinn::TransportConfig> {
    static CONFIG: std::sync::OnceLock<Arc<quinn::TransportConfig>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut t = quinn::TransportConfig::default();
            t.max_concurrent_bidi_streams(32u32.into())
                .max_concurrent_uni_streams(8u32.into())
                .stream_receive_window(65536u32.into())
                .receive_window((2 * 1024 * 1024u32).into())
                .send_window(2 * 1024 * 1024)
                .datagram_receive_buffer_size(Some(256 * 1024))
                .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER)
                // Request ownership bounds live sessions. A silent but live TCP stream
                // must not be cut off by QUIC's default idle timer or require keepalives.
                .max_idle_timeout(None)
                .keep_alive_interval(None);
            Arc::new(t)
        })
        .clone()
}
fn configured_transport(parameters: Parameters) -> Arc<quinn::TransportConfig> {
    if parameters == Parameters::default() {
        return transport_config();
    }
    let mut config = quinn::TransportConfig::default();
    config
        .max_concurrent_bidi_streams(32u32.into())
        .max_concurrent_uni_streams(8u32.into())
        .stream_receive_window(parameters.window.into())
        .receive_window(parameters.connection_window().into())
        .send_window(parameters.connection_window() as u64)
        .datagram_receive_buffer_size(Some(256 * 1024))
        .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER)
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
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from((*tls).clone())
        .map_err(|_| Error::Tls)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(configured_transport(parameters));
    Ok(quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(config),
        socket,
        Arc::new(quinn::TokioRuntime),
    )?)
}

// Client/server H3 request halves expose the same operations with distinct types.
macro_rules! bridge {
    ($stream:expr,$conn:expr,$routes:expr,$native:expr,$peer:expr) => {{
        let stream = $stream;
        let id = stream.id();
        let (send, mut recv) = stream.split();
        let (tx, mut outgoing) = mpsc::channel::<channel::Outgoing>(1);
        let (incoming, rx) = mpsc::channel(1);
        let (native, native_rx) = crate::datagram::channel();
        let native_active = native.active.clone();
        let datagram_counters = native.counters.clone();
        let errors = incoming.clone();
        let routes: Routes = $routes;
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
                    let _ = message.done.send(Ok(()));
                    continue;
                }
                let Some(b) = message.bytes else {
                    let result = send.stream.finish().await.map_err(|_| Error::Closed);
                    if result.is_ok() {
                        send.disarm();
                    }
                    let _ = message.done.send(result);
                    return;
                };
                if send.stream.send_data(b).await.is_err() {
                    let _ = message.done.send(Err(Error::Closed));
                    drop(outgoing);
                    let _ = errors.send(Err(Error::Closed)).await;
                    return;
                }
                let _ = message.done.send(Ok(()));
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
    let mut stream = sender
        .try_send_request(req)
        .await
        .map_err(|_| Error::Closed)?
        .ok_or(Error::Busy)?;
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
    let pending = gateway.pending.clone();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {_ = cancel.cancelled()=>break,Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},incoming=endpoint.accept()=>{
         let Some(incoming)=incoming else{break};let Ok(permit)=pending.clone().try_acquire_owned()else{incoming.refuse();continue};let gateway=gateway.clone();let cancel=cancel.clone();
         tasks.spawn(async move{tokio::select!{_ = cancel.cancelled()=>{},_ = handle(incoming,gateway,permit)=>{}}});
        }}
    }
    endpoint.close(0u32.into(), b"shutdown");
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
async fn respond<S: h3::quic::SendStream<Bytes>>(
    admission: &crate::admission::Admission,
    stream: &mut h3::server::RequestStream<S, Bytes>,
    response: http::Response<()>,
    body: Option<Bytes>,
    finish: bool,
) -> Result<bool> {
    let result = admission
        .wait(tokio::time::timeout(Duration::from_secs(5), async {
            stream
                .send_response(response)
                .await
                .map_err(|_| Error::Closed)?;
            if let Some(body) = body {
                stream.send_data(body).await.map_err(|_| Error::Closed)?;
            }
            if finish {
                stream.finish().await.map_err(|_| Error::Closed)?;
            }
            Ok::<_, Error>(())
        }))
        .await;
    match result {
        Ok(Ok(Ok(()))) => Ok(true),
        result => {
            // Authentication removes the connection admission timer, not the
            // per-request write bound. A stalled response must not block accept.
            stream.stop_stream(h3::error::Code::H3_REQUEST_CANCELLED);
            result.map(|_| false)
        }
    }
}
async fn handle(
    incoming: quinn::Incoming,
    gateway: Gateway,
    pending: tokio::sync::OwnedSemaphorePermit,
) -> Result<()> {
    let conn = tokio::time::timeout(Duration::from_secs(5), incoming)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Connect)?;
    let peer = conn.remote_address();
    let mut admission = crate::admission::Admission::new(pending);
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
    let routes = channel::routes();
    let _tasks = Tasks(vec![channel::datagram_router(conn.clone(), routes.clone())]);
    loop {
        let resolver = tokio::select! { biased;
            _ = life.idle(), if admission.authenticated() => {
                conn.close(0u32.into(), b"no active requests");
                return Ok(());
            },
            result = admission.wait(driver.accept()) => result?.map_err(|_| Error::Closed)?,
        };
        let Some(resolver) = resolver else {
            break;
        };
        let (request, mut stream) = admission
            .wait(tokio::time::timeout(
                Duration::from_secs(5),
                resolver.resolve_request(),
            ))
            .await?
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Http)?;
        if request.method() == http::Method::GET
            && let Some(body) = gateway
                .download
                .as_ref()
                .and_then(|download| download(request.uri().path_and_query()?.as_str()))
            && body.len() <= 16 * 1024
        {
            match tokio::time::timeout(Duration::from_secs(5), stream.recv_data()).await {
                Ok(Ok(None)) => {}
                _ => return Err(Error::Http),
            }
            let response = crate::download_response(body.len());
            respond(&admission, &mut stream, response, Some(body), true).await?;
            continue;
        }
        let authorized = match admission.authorize(&gateway, request.headers(), Carrier::H3) {
            Ok(identity) => identity,
            Err(Error::Busy) => {
                respond(
                    &admission,
                    &mut stream,
                    http::Response::builder()
                        .status(429)
                        .body(())
                        .expect("constant response"),
                    None,
                    true,
                )
                .await?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let Some(identity) = authorized else {
            let response = http::Response::builder()
                .status(401)
                .body(())
                .expect("constant response");
            respond(&admission, &mut stream, response, None, true).await?;
            if admission.exhausted() {
                // A QUIC FIN is queued, not yet acknowledged. Announce the
                // boundary and retain the driver until peer close or the
                // bounded admission/shutdown deadline, without keepalives.
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    admission.wait(async {
                        let _ = driver.shutdown(0).await;
                        conn.closed().await;
                    }),
                )
                .await;
                return Ok(());
            }
            continue;
        };
        if request.method() == http::Method::GET && request.uri().path() == "/capabilities" {
            // Observe the request FIN before dropping its receive half. Otherwise
            // QUIC STOP_SENDING can race the client's finish() on a fast response.
            match tokio::time::timeout(Duration::from_secs(5), stream.recv_data()).await {
                Ok(Ok(None)) => {}
                _ => return Err(Error::Http),
            }
            respond(
                &admission,
                &mut stream,
                http::Response::new(()),
                Some((gateway.capabilities)(&identity)),
                true,
            )
            .await?;
            continue;
        }
        let p = request
            .extensions()
            .get::<h3::ext::Protocol>()
            .and_then(|p| Protocol::from_http(p.as_str()));
        let Some(protocol) = p.filter(|_| {
            request.method() == http::Method::CONNECT && request.uri().path() == gateway.path
        }) else {
            let response = http::Response::builder()
                .status(404)
                .body(())
                .expect("constant response");
            respond(&admission, &mut stream, response, None, true).await?;
            continue;
        };
        let Ok(slot) = gateway.incoming.try_reserve() else {
            let response = http::Response::builder()
                .status(429)
                .body(())
                .expect("constant response");
            respond(&admission, &mut stream, response, None, true).await?;
            continue;
        };
        let trace = match crate::trace::read(request.headers()) {
            Ok(trace) => trace,
            Err(_) => {
                respond(
                    &admission,
                    &mut stream,
                    http::Response::builder()
                        .status(400)
                        .body(())
                        .expect("constant response"),
                    None,
                    true,
                )
                .await?;
                continue;
            }
        };
        if !respond(
            &admission,
            &mut stream,
            http::Response::new(()),
            None,
            false,
        )
        .await?
        {
            continue;
        }
        let native = driver.settings().enable_datagram();
        let mut stream = bridge!(stream, conn.clone(), routes.clone(), native, peer);
        stream.activity = Some(life.request());
        stream.trace = trace;
        slot.send(Incoming {
            identity,
            protocol,
            stream,
        });
    }
    Ok(())
}
