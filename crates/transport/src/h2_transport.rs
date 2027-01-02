use crate::{
    channel::{self, Tasks},
    *,
};
use futures_util::future::poll_fn;
use passgo_protocol::wire::Decoder;
use tokio::net::TcpListener;
#[cfg(test)]
mod tests;

pub(crate) async fn connect(
    addr: SocketAddr,
    name: &str,
    config: Arc<rustls::ClientConfig>,
    parameters: Parameters,
    on_secure: impl FnOnce(),
) -> Result<Arc<ClientConnection>> {
    let tcp = passgo_socket::tcp(addr).await?;
    let name = rustls::pki_types::ServerName::try_from(name.to_owned()).map_err(|_| Error::Tls)?;
    let tls = tokio_rustls::TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .map_err(tls::handshake_error)?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
        return Err(Error::Capability);
    }
    on_secure();
    let (sender, mut conn) = h2::client::Builder::new()
        .initial_window_size(parameters.window)
        .initial_connection_window_size(parameters.connection_window())
        .max_header_list_size(8192)
        .handshake(tls)
        .await
        .map_err(|_| Error::Connect)?;
    wait_for_connect(
        |cx| std::pin::Pin::new(&mut conn).poll(cx),
        || {
            sender
                .is_extended_connect_protocol_enabled()
                .then_some(true)
        },
    )
    .await?;
    let task = tokio::spawn(async move {
        let _ = conn.await;
    })
    .abort_handle();
    Ok(Arc::new(ClientConnection {
        capacity: Default::default(),
        streams: Default::default(),
        inner: ClientInner::H2(Mutex::new(sender)),
        _tasks: Tasks(vec![task]),
        _endpoint: None,
        peer: addr,
        carrier: Carrier::H2,
    }))
}
async fn send_request(
    c: &ClientConnection,
    req: http::Request<()>,
    end: bool,
) -> Result<(h2::client::ResponseFuture, h2::SendStream<Bytes>)> {
    let ClientInner::H2(sender) = &c.inner else {
        return Err(Error::Capability);
    };
    // h2 stores the previous pending OPEN on this particular handle. Cloning
    // it here would bypass poll_ready's backpressure when peer credit is low.
    // Serialize only submission, never the response or subsequent stream I/O.
    let mut sender = sender.lock().await;
    poll_fn(|cx| sender.poll_ready(cx))
        .await
        .map_err(|_| Error::Closed)?;
    sender.send_request(req, end).map_err(|_| Error::Closed)
}
pub(crate) async fn open(
    c: &Arc<ClientConnection>,
    authority: &str,
    path: &str,
    token: &str,
    p: Protocol,
) -> Result<Stream> {
    let mut req = request(authority, path, token, Some(p))?;
    let trace = crate::trace::read(req.headers())?;
    req.extensions_mut()
        .insert(h2::ext::Protocol::from(p.http()));
    let (response, send) = send_request(c, req, false).await?;
    let response = response.await.map_err(|_| Error::Closed)?;
    status(response.status())?;
    let mut stream = bridge(send, response.into_body(), c.peer);
    stream.trace = trace;
    stream._connection = Some(c.clone());
    Ok(stream)
}
pub(crate) async fn capabilities(
    c: &Arc<ClientConnection>,
    authority: &str,
    token: &str,
) -> Result<Bytes> {
    let (response, _) =
        send_request(c, request(authority, "/capabilities", token, None)?, true).await?;
    let response = response.await.map_err(|_| Error::Closed)?;
    status(response.status())?;
    let mut recv = response.into_body();
    let mut out = Vec::new();
    while let Some(b) = recv.data().await {
        let b = b.map_err(|_| Error::Closed)?;
        if out.len() + b.len() > 4096 {
            return Err(Error::Http);
        }
        out.extend_from_slice(&b);
        recv.flow_control()
            .release_capacity(b.len())
            .map_err(|_| Error::Closed)?;
    }
    Ok(out.into())
}
fn bridge(mut send: h2::SendStream<Bytes>, mut recv: h2::RecvStream, peer: SocketAddr) -> Stream {
    let (tx, mut outgoing) = mpsc::channel::<channel::Outgoing>(1);
    let (incoming, rx) = mpsc::channel(1);
    let error_tx = incoming.clone();
    let writer = tokio::spawn(async move {
        let result: Result<()> = async {
            while let Some(message) = outgoing.recv().await {
                if message
                    .deadline
                    .is_some_and(|d| tokio::time::Instant::now() >= d)
                {
                    let _ = message.done.send(Ok(false));
                    continue;
                }
                let Some(mut b) = message.bytes else {
                    send.send_data(Bytes::new(), true)
                        .map_err(|_| Error::Closed)?;
                    let _ = message.done.send(Ok(true));
                    return Ok(());
                };
                let mut started = false;
                while !b.is_empty() {
                    send.reserve_capacity(b.len());
                    let capacity = poll_fn(|cx| {
                        // poll_capacity only reports changes. A previous poll
                        // may have consumed the notification while capacity
                        // remains available for this record.
                        let available = send.capacity();
                        if available > 0 {
                            std::task::Poll::Ready(Some(Ok(available)))
                        } else {
                            send.poll_capacity(cx)
                        }
                    });
                    let n = if let Some(deadline) = message.deadline.filter(|_| !started) {
                        match tokio::time::timeout_at(deadline, capacity).await {
                            Ok(n) => n,
                            Err(_) => {
                                send.reserve_capacity(0);
                                break;
                            }
                        }
                    } else {
                        capacity.await
                    }
                    .ok_or(Error::Closed)?
                    .map_err(|_| Error::Closed)?;
                    if n == 0 {
                        continue;
                    }
                    if !started
                        && message
                            .deadline
                            .is_some_and(|d| tokio::time::Instant::now() >= d)
                    {
                        send.reserve_capacity(0);
                        break;
                    }
                    let n = n.min(b.len());
                    send.send_data(b.split_to(n), false)
                        .map_err(|_| Error::Closed)?;
                    started = true;
                }
                let _ = message.done.send(Ok(started));
            }
            Ok(())
        }
        .await;
        // Unblock senders before reporting an error through the bounded receive
        // queue: the core may be awaiting a write and unable to drain that queue.
        drop(outgoing);
        if let Err(e) = result {
            let _ = error_tx.send(Err(e)).await;
        }
    })
    .abort_handle();
    let reader = tokio::spawn(async move {
        let mut decoder = Decoder::opening();
        let result: Result<()> = async {
            while let Some(b) = recv.data().await {
                let b = b.map_err(|_| Error::Closed)?;
                // The H2 bytes are already held in this bounded DATA chunk.
                // Return transport credit before waiting on the application
                // queue, which may be blocked on an opposite-direction send.
                // Protocol ACK/GRANT still comes only from core socket writes.
                recv.flow_control()
                    .release_capacity(b.len())
                    .map_err(|_| Error::Closed)?;
                channel::deliver(&mut decoder, &b, &incoming).await?;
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
        carrier: crate::Carrier::H2,
        tx,
        rx,
        native_rx: None,
        native_next: false,
        datagram_counters: Arc::default(),
        native_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        datagram: None,
        _route: None,
        _tasks: Tasks(vec![writer, reader]),
        _connection: None,
        peer,
    }
}
pub async fn serve(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    gateway: Gateway,
    cancel: CancellationToken,
) -> Result<()> {
    serve_with_parameters(listener, tls, gateway, cancel, Parameters::default()).await
}
pub async fn serve_with_parameters(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    gateway: Gateway,
    cancel: CancellationToken,
    settings: impl Into<crate::ListenerSettings>,
) -> Result<()> {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    let settings = settings.into();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            accepted = listener.accept() => {
                let (tcp, peer) = accepted?;
                if tcp.set_nodelay(true).is_err() { continue; }
                let Some(permit) = (gateway.reserve_connection)(crate::ConnectionPhase::Handshake) else { continue; };
                let parameters = settings.current();
                let (acceptor, gateway, cancel) = (acceptor.clone(), gateway.clone(), cancel.clone());
                tasks.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        _ = handle(tcp, peer, acceptor, gateway, permit, parameters) => {},
                    }
                });
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
async fn handle(
    tcp: tokio::net::TcpStream,
    peer: SocketAddr,
    acceptor: tokio_rustls::TlsAcceptor,
    gateway: Gateway,
    pending: crate::ConnectionReservation,
    parameters: Parameters,
) -> Result<()> {
    let local_port = tcp.local_addr()?.port();
    let tls = tokio::time::timeout(Duration::from_secs(5), acceptor.accept(tcp))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Tls)?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
        return Err(Error::Capability);
    }
    let mut admission = crate::admission::Admission::new(pending, parameters);
    let life = Arc::new(crate::lifecycle::Lifetime::default());
    let mut builder = h2::server::Builder::new();
    builder
        .enable_connect_protocol()
        .max_concurrent_streams(parameters.request_credit())
        .initial_window_size(parameters.window)
        .initial_connection_window_size(parameters.connection_window())
        .max_header_list_size(8192);
    let mut conn = admission
        .wait(builder.handshake::<_, Bytes>(tls))
        .await?
        .map_err(|_| Error::Http)?;
    loop {
        let accepted = tokio::select! {
            _ = life.idle(), if admission.authenticated() => return Ok(()),
            accepted = admission.wait(conn.accept()) => accepted?,
        };
        let Some(accepted) = accepted else { break };
        let (request, mut response) = accepted.map_err(|_| Error::Closed)?;
        if request.method() == http::Method::GET
            && request.body().is_end_stream()
            && let Some(body) = gateway
                .download
                .as_ref()
                .and_then(|download| download(request.uri().path_and_query()?.as_str()))
            && body.len() <= 16 * 1024
        {
            let headers = crate::download_response(body.len());
            if let Ok(mut stream) = response.send_response(headers, false) {
                let _ = stream.send_data(body, true);
            }
            // Keep the original unauthenticated connection deadline. Download
            // access never grants an unlimited proxy transport lifetime.
            continue;
        }
        let authorized = match admission.authorize(&gateway, request.headers(), Carrier::H2) {
            Ok(identity) => identity,
            Err(Error::Busy) => {
                let _ = response.send_response(
                    http::Response::builder()
                        .status(429)
                        .body(())
                        .expect("constant response"),
                    true,
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        let Some(identity) = authorized else {
            let _ = response.send_response(
                http::Response::builder()
                    .status(401)
                    .body(())
                    .expect("constant response"),
                true,
            );
            if admission.exhausted() {
                // send_response only queues HEADERS. Drive GOAWAY and the
                // final rejection before releasing the authenticated TLS I/O.
                conn.graceful_shutdown();
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    admission.wait(futures_util::future::poll_fn(|cx| conn.poll_closed(cx))),
                )
                .await;
                return Ok(());
            }
            continue;
        };
        if request.method() == http::Method::GET && request.uri().path() == "/capabilities" {
            if let Ok(mut stream) = response.send_response(http::Response::new(()), false) {
                let _ = stream.send_data((gateway.capabilities)(&identity), true);
            }
            continue;
        }
        let protocol = request
            .extensions()
            .get::<h2::ext::Protocol>()
            .and_then(|p| Protocol::from_http(p.as_str()));
        let Some(protocol) = protocol.filter(|_| {
            request.method() == http::Method::CONNECT && request.uri().path() == gateway.path
        }) else {
            let _ = response.send_response(
                http::Response::builder()
                    .status(404)
                    .body(())
                    .expect("constant response"),
                true,
            );
            continue;
        };
        let Some(slot) = gateway.incoming.try_reserve() else {
            let _ = response.send_response(
                http::Response::builder()
                    .status(429)
                    .body(())
                    .expect("constant response"),
                true,
            );
            continue;
        };
        let trace = match crate::trace::read(request.headers()) {
            Ok(trace) => trace,
            Err(_) => {
                let _ = response.send_response(
                    http::Response::builder()
                        .status(400)
                        .body(())
                        .expect("constant response"),
                    true,
                );
                continue;
            }
        };
        if let Ok(send) = response.send_response(http::Response::new(()), false) {
            let mut stream = bridge(send, request.into_body(), peer);
            stream.activity = Some(life.request());
            stream.trace = trace;
            slot(Incoming {
                local_port,
                identity,
                protocol,
                stream,
            });
        }
    }
    Ok(())
}
