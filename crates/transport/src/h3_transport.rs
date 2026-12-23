use crate::{
    channel::{self, Route, Routes, Tasks},
    *,
};
use bytes::Buf;
use futures_util::future::poll_fn;
use h3::ConnectionState;
use passgo_protocol::wire::Decoder;
use tokio::sync::Semaphore;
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
pub fn endpoint(addr: SocketAddr, tls: Arc<rustls::ServerConfig>) -> Result<quinn::Endpoint> {
    endpoint_from_socket(crate::socket::udp_socket(addr)?, tls)
}
pub(crate) fn endpoint_from_socket(
    socket: std::net::UdpSocket,
    tls: Arc<rustls::ServerConfig>,
) -> Result<quinn::Endpoint> {
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from((*tls).clone())
        .map_err(|_| Error::Tls)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(transport_config());
    Ok(quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(config),
        socket,
        Arc::new(quinn::TokioRuntime),
    )?)
}
pub(crate) async fn connect(
    addr: SocketAddr,
    name: &str,
    config: Arc<rustls::ClientConfig>,
) -> Result<Arc<ClientConnection>> {
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from((*config).clone())
        .map_err(|_| Error::Tls)?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport_config());
    let bind = if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let mut endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        None,
        passgo_socket::udp_std(bind.parse().expect("constant address"))?,
        Arc::new(quinn::TokioRuntime),
    )?;
    endpoint.set_default_client_config(config);
    let conn = endpoint
        .connect(addr, name)
        .map_err(|_| Error::Connect)?
        .await
        .map_err(handshake_error)?;
    let (mut driver, sender) = h3::client::builder()
        .enable_extended_connect(true)
        .enable_datagram(true)
        .max_field_section_size(8192)
        .build(h3_quinn::Connection::new(conn.clone()))
        .await
        .map_err(|_| Error::Connect)?;
    let routes = channel::routes();
    let datagrams = channel::datagram_router(conn.clone(), routes.clone());
    let task = tokio::spawn(async move {
        let _ = poll_fn(|cx| driver.poll_close(cx)).await;
    })
    .abort_handle();
    let c = Arc::new(ClientConnection {
        inner: ClientInner::H3 {
            sender: Mutex::new(sender),
            conn,
            routes,
        },
        _tasks: Tasks(vec![task, datagrams]),
        _endpoint: Some(endpoint),
        peer: addr,
        carrier: Carrier::H3,
    });
    for _ in 0..300 {
        if let ClientInner::H3 { sender, .. } = &c.inner
            && sender.lock().await.settings().enable_extended_connect()
        {
            return Ok(c);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(Error::Capability)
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
        routes.changed.notify_one();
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
    req.extensions_mut().insert(
        p.http()
            .parse::<h3::ext::Protocol>()
            .map_err(|_| Error::Capability)?,
    );
    let (mut stream, native) = {
        let mut sender = sender.lock().await;
        let native = sender.settings().enable_datagram();
        (
            sender.send_request(req).await.map_err(|_| Error::Closed)?,
            native,
        )
    };
    let response = stream.recv_response().await.map_err(|_| Error::Closed)?;
    status(response.status())?;
    let mut stream = bridge!(stream, conn.clone(), routes.clone(), native, c.peer);
    stream._connection = Some(c.clone());
    Ok(stream)
}
pub(crate) async fn capabilities(
    c: &Arc<ClientConnection>,
    authority: &str,
    token: &str,
) -> Result<Bytes> {
    let ClientInner::H3 { sender, .. } = &c.inner else {
        return Err(Error::Capability);
    };
    let mut stream = sender
        .lock()
        .await
        .send_request(request(authority, "/capabilities", token, None)?)
        .await
        .map_err(|_| Error::Closed)?;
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
    let slots = Arc::new(Semaphore::new(64));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {_ = cancel.cancelled()=>break,Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},incoming=endpoint.accept()=>{
         let Some(incoming)=incoming else{break};let Ok(permit)=slots.clone().try_acquire_owned()else{incoming.refuse();continue};let gateway=gateway.clone();let cancel=cancel.clone();
         tasks.spawn(async move{let _permit=permit;tokio::select!{_ = cancel.cancelled()=>{},_ = handle(incoming,gateway)=>{}}});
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
async fn handle(incoming: quinn::Incoming, gateway: Gateway) -> Result<()> {
    let conn = tokio::time::timeout(Duration::from_secs(5), incoming)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Connect)?;
    let peer = conn.remote_address();
    let mut admission = crate::admission::Admission::new();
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
    let mut inactive_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let active = !routes.lock().map_err(|_| Error::Closed)?.is_empty();
        let resolver = tokio::select! { biased;
            _ = routes.changed.notified() => {
                inactive_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                continue;
            },
            _ = tokio::time::sleep_until(inactive_deadline), if !active => {
                conn.close(0u32.into(), b"no active requests");
                return Ok(());
            },
            result = admission.wait(driver.accept()) => result?.map_err(|_| Error::Closed)?,
        };
        let Some(resolver) = resolver else {
            break;
        };
        inactive_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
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
        let Some(identity) = admission.authorize(&gateway, request.headers()) else {
            let response = http::Response::builder()
                .status(401)
                .body(())
                .expect("constant response");
            respond(&admission, &mut stream, response, None, true).await?;
            if admission.exhausted() {
                break;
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
        let stream = bridge!(stream, conn.clone(), routes.clone(), native, peer);
        slot.send(Incoming {
            identity,
            protocol,
            stream,
        });
    }
    Ok(())
}
