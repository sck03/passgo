//! Bounded HTTP/1 mixed ingress. Routing, identity and budgets remain in Client.
use crate::{
    Result,
    client::{Client, FlowOptions},
};
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper_util::rt::{TokioIo, TokioTimer};
use passgo_protocol::Target;
use std::{
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
type ReplyBody = http_body_util::combinators::BoxBody<Bytes, hyper::Error>;
mod progress;

fn response(status: StatusCode) -> Response<ReplyBody> {
    let mut reply = Response::new(
        Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed(),
    );
    *reply.status_mut() = status;
    reply
}
struct ForwardBody {
    body: Incoming,
    _driver: Abort,
    failed: bool,
    remaining: Option<u64>,
    completed: bool,
}
struct Abort(Option<tokio::task::AbortHandle>);
impl Abort {
    fn disarm(&mut self) {
        self.0.take();
    }
}
impl Drop for Abort {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}
impl Drop for ForwardBody {
    fn drop(&mut self) {
        // Completing HTTP framing does not complete FIN/FIN_ACK on the proxy
        // protocol. Keep its existing owner alive for bounded graceful drain.
        if !self.failed && (self.completed || self.body.is_end_stream()) {
            self._driver.disarm();
        }
    }
}
impl Body for ForwardBody {
    type Data = Bytes;
    type Error = hyper::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, hyper::Error>>> {
        let result = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(result, Poll::Ready(Some(Err(_)))) {
            self.failed = true;
        }
        if matches!(result, Poll::Ready(None)) {
            self.completed = true;
        }
        if let Poll::Ready(Some(Ok(frame))) = &result
            && let Some(data) = frame.data_ref()
            && let Some(remaining) = self.remaining.as_mut()
        {
            *remaining = remaining.saturating_sub(data.len() as u64);
            self.completed = *remaining == 0;
        }
        result
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
fn strip_hop_headers(headers: &mut header::HeaderMap) {
    let named: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(|s| header::HeaderName::from_bytes(s.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        "connection",
        "proxy-connection",
        "proxy-authorization",
        "proxy-authenticate",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}
async fn forward(
    mut request: Request<Incoming>,
    client: Arc<Client>,
    source: std::net::SocketAddr,
) -> Response<ReplyBody> {
    let connect = request.method() == Method::CONNECT;
    let uri = request.uri();
    if (connect && (uri.scheme().is_some() || uri.path_and_query().is_some()))
        || (!connect && uri.scheme_str() != Some("http"))
        || (!connect && request.headers().contains_key(header::UPGRADE))
    {
        return response(StatusCode::BAD_REQUEST);
    }
    let Some(authority) = uri.authority().cloned() else {
        return response(StatusCode::BAD_REQUEST);
    };
    let raw = authority.as_str();
    let has_port = if raw.starts_with('[') {
        raw.find(']').is_none_or(|end| end + 1 != raw.len())
    } else {
        raw.contains(':')
    };
    if authority.as_str().contains('@')
        || has_port && authority.port_u16().is_none()
        || connect && authority.port_u16().is_none()
    {
        return response(StatusCode::BAD_REQUEST);
    }
    let Ok(target) = Target::new(
        authority.host().trim_matches(['[', ']']),
        authority.port_u16().unwrap_or(80),
    ) else {
        return response(StatusCode::BAD_REQUEST);
    };
    let bridge = if connect {
        None
    } else {
        match client.pipe() {
            Ok(pair) => Some(pair),
            Err(_) => return response(StatusCode::SERVICE_UNAVAILABLE),
        }
    };
    let tunnel = match tokio::time::timeout(
        Duration::from_secs(30),
        client.open_tcp(
            target,
            FlowOptions::tcp().metadata(crate::route::FlowMetadata::ingress("http", source)),
        ),
    )
    .await
    {
        Ok(Ok(tunnel)) => tunnel,
        Ok(Err(crate::Error::Protocol(passgo_protocol::Error::Denied))) => {
            return response(StatusCode::FORBIDDEN);
        }
        _ => return response(StatusCode::BAD_GATEWAY),
    };
    let Some((app, pipe)) = bridge else {
        // OPEN is already confirmed. Upgraded bytes are never replayed.
        tokio::spawn(async move {
            if let Ok(Ok(upgraded)) =
                tokio::time::timeout(Duration::from_secs(5), hyper::upgrade::on(&mut request)).await
            {
                let _ = tunnel.forward_io(Box::new(TokioIo::new(upgraded))).await;
            }
        });
        return response(StatusCode::OK);
    };
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_owned();
    *request.uri_mut() = match path.parse() {
        Ok(uri) => uri,
        Err(_) => return response(StatusCode::BAD_REQUEST),
    };
    strip_hop_headers(request.headers_mut());
    request.headers_mut().insert(
        header::HOST,
        match authority.as_str().parse() {
            Ok(value) => value,
            Err(_) => return response(StatusCode::BAD_REQUEST),
        },
    );
    let mut transfer = tokio::spawn(tunnel.forward_io(Box::new(pipe)));
    let abort_transfer = Abort(Some(transfer.abort_handle()));
    let (app, writes) = progress::ProgressIo::new(app);
    let Ok((mut sender, connection)) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(32768)
        .handshake(TokioIo::new(app))
        .await
    else {
        transfer.abort();
        return response(StatusCode::BAD_GATEWAY);
    };
    let driver = Abort(Some(
        tokio::spawn(async move {
            let _guard = abort_transfer;
            let _ = connection.await;
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut transfer).await;
        })
        .abort_handle(),
    ));
    match progress::response(
        sender.send_request(request),
        writes,
        Duration::from_secs(30),
    )
    .await
    {
        Ok(Ok(mut reply)) => {
            strip_hop_headers(reply.headers_mut());
            let (parts, body) = reply.into_parts();
            let remaining = body.size_hint().exact();
            Response::from_parts(
                parts,
                ForwardBody {
                    body,
                    _driver: driver,
                    failed: false,
                    remaining,
                    completed: remaining == Some(0),
                }
                .boxed(),
            )
        }
        _ => response(StatusCode::BAD_GATEWAY),
    }
}
pub(crate) async fn serve(socket: tokio::net::TcpStream, client: Arc<Client>) -> Result<()> {
    let source = socket.peer_addr()?;
    let service = hyper::service::service_fn(move |request| {
        let client = client.clone();
        async move { Ok::<_, Infallible>(forward(request, client, source).await) }
    });
    hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .max_buf_size(32768)
        .max_headers(64)
        .serve_connection(TokioIo::new(socket), service)
        .with_upgrades()
        .await
        .map_err(|_| passgo_protocol::Error::Protocol.into())
}
