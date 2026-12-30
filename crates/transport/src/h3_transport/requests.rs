//! Keep ownership of each response local to its request. Header resolution,
//! request FIN and flow-controlled writes all run alongside the H3 driver.
use super::*;
use crate::admission::Admission;

pub(super) enum Reply<'a> {
    Status(u16),
    Body(http::Response<()>, Bytes),
    Tunnel(mpsc::Permit<'a, Incoming>, Identity, Protocol, TraceId),
}

pub(super) fn prepare<'a>(
    request: http::Request<()>,
    gateway: &'a Gateway,
    admission: &mut Admission,
) -> Result<Reply<'a>> {
    if request.method() == http::Method::GET
        && let Some(body) = gateway
            .download
            .as_ref()
            .and_then(|download| download(request.uri().path_and_query()?.as_str()))
        && body.len() <= 16 * 1024
    {
        return Ok(Reply::Body(crate::download_response(body.len()), body));
    }
    let identity = match admission.authorize(gateway, request.headers(), Carrier::H3) {
        Ok(Some(identity)) => identity,
        Ok(None) => return Ok(Reply::Status(401)),
        Err(Error::Busy) => return Ok(Reply::Status(429)),
        Err(error) => return Err(error),
    };
    if request.method() == http::Method::GET && request.uri().path() == "/capabilities" {
        return Ok(Reply::Body(
            http::Response::new(()),
            (gateway.capabilities)(&identity),
        ));
    }
    let protocol = request
        .extensions()
        .get::<h3::ext::Protocol>()
        .and_then(|p| Protocol::from_http(p.as_str()));
    let Some(protocol) = protocol.filter(|_| {
        request.method() == http::Method::CONNECT && request.uri().path() == gateway.path
    }) else {
        return Ok(Reply::Status(404));
    };
    let Ok(trace) = crate::trace::read(request.headers()) else {
        return Ok(Reply::Status(400));
    };
    let Ok(slot) = gateway.incoming.try_reserve() else {
        return Ok(Reply::Status(429));
    };
    Ok(Reply::Tunnel(slot, identity, protocol, trace))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn respond(
    mut stream: h3::server::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>,
    reply: Reply<'_>,
    conn: &quinn::Connection,
    routes: &Routes,
    native: bool,
    peer: SocketAddr,
    active: crate::lifecycle::Active,
    local_port: u16,
) -> Result<()> {
    let (response, body, tunnel) = match reply {
        Reply::Status(code) => (
            http::Response::builder()
                .status(code)
                .body(())
                .expect("constant response"),
            None,
            None,
        ),
        Reply::Body(response, body) => (response, Some(body), None),
        Reply::Tunnel(slot, identity, protocol, trace) => (
            http::Response::new(()),
            None,
            Some((slot, identity, protocol, trace)),
        ),
    };
    let write = async {
        // Reading the FIN prevents STOP_SENDING racing the client's finish().
        if body.is_some() && !matches!(stream.recv_data().await, Ok(None)) {
            return Err(Error::Http);
        }
        stream
            .send_response(response)
            .await
            .map_err(|_| Error::Closed)?;
        if let Some(body) = body {
            stream.send_data(body).await.map_err(|_| Error::Closed)?;
        }
        if tunnel.is_none() {
            stream.finish().await.map_err(|_| Error::Closed)?;
        }
        Ok::<_, Error>(())
    };
    if !matches!(
        tokio::time::timeout(REQUEST_TIMEOUT, write).await,
        Ok(Ok(()))
    ) {
        stream.stop_stream(h3::error::Code::H3_REQUEST_CANCELLED);
        return Ok(());
    }
    if let Some((slot, identity, protocol, trace)) = tunnel {
        let mut stream = bridge!(stream, conn.clone(), routes.clone(), native, peer);
        stream.activity = Some(active);
        stream.trace = trace;
        slot.send(Incoming {
            local_port,
            identity,
            protocol,
            stream,
        });
    }
    Ok(())
}
