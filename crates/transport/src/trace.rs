//! A bounded diagnostic identifier, never an authentication or replay token.
use crate::{Error, Result};
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct TraceId([u8; 16]);
impl TraceId {
    pub fn new() -> Self {
        Self(rand::random())
    }
    pub fn text(self) -> String {
        hex::encode(self.0)
    }
}
const HEADER: &str = "x-passgo-trace-id";
pub(crate) fn insert(headers: &mut http::HeaderMap, trace: TraceId) {
    if let Ok(value) = http::HeaderValue::from_str(&trace.text()) {
        headers.insert(HEADER, value);
    }
}
pub(crate) fn read(headers: &http::HeaderMap) -> Result<TraceId> {
    // Diagnostic headers are optional for wire v1 peers from earlier releases.
    if !headers.contains_key(HEADER) {
        return Ok(TraceId::default());
    }
    if headers.get_all(HEADER).iter().count() != 1 {
        return Err(Error::Http);
    }
    let value = headers
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or(Error::Http)?;
    let mut bytes = [0; 16];
    hex::decode_to_slice(value, &mut bytes).map_err(|_| Error::Http)?;
    Ok(TraceId(bytes))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trace_is_exactly_one_bounded_identifier() {
        let mut headers = http::HeaderMap::new();
        assert!(read(&headers).is_ok_and(|parsed| parsed == TraceId::default()));
        let id = TraceId::new();
        insert(&mut headers, id);
        assert!(read(&headers).is_ok_and(|parsed| parsed == id));
        headers.append(
            HEADER,
            http::HeaderValue::from_static("00000000000000000000000000000000"),
        );
        assert!(read(&headers).is_err());
        headers.insert(HEADER, http::HeaderValue::from_static("1111"));
        assert!(read(&headers).is_err());
    }

    #[tokio::test]
    async fn legacy_connects_work_and_malformed_traces_do_not_poison_either_carrier() {
        use crate::*;
        tokio::time::timeout(Duration::from_secs(10), async {
            let cert =
                rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("certificate");
            let pem = cert.cert.pem();
            let key = cert.signing_key.serialize_pem();
            let (tcp, quic, address) = server_listeners(
                "127.0.0.1:0".parse().expect("address"),
                tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("TLS"),
            )
            .expect("listeners");
            let (incoming, mut requests) = mpsc::channel(1);
            let token = "a".repeat(64);
            let expected = token.clone();
            let gateway = Gateway {
                pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
                reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
                authenticate: Arc::new(move |token| {
                    (token == expected).then(|| Identity {
                        id: "test".into(),
                        cancel: CancellationToken::new(),
                    })
                }),
                capabilities: Arc::new(|_| Bytes::new()),
                download: None,
                incoming,
                path: "/passgo".into(),
            };
            let cancel = CancellationToken::new();
            let h2 = tokio::spawn(serve_h2(
                tcp,
                tls::server(pem.as_bytes(), key.as_bytes(), b"h2").expect("TLS"),
                gateway.clone(),
                cancel.clone(),
            ));
            let h3 = tokio::spawn(serve_h3(quic, gateway, cancel.clone()));
            let _tasks = channel::Tasks(vec![h2.abort_handle(), h3.abort_handle()]);
            for carrier in [Carrier::H2, Carrier::H3] {
                let connection =
                    ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                        .await
                        .expect("connect");
                for case in 0..3 {
                    let mut req = request("localhost", "/passgo", &token, Some(Protocol::Quota))
                        .expect("request");
                    if case == 0 {
                        req.headers_mut().remove(HEADER);
                    }
                    if case == 1 {
                        req.headers_mut()
                            .insert(HEADER, http::HeaderValue::from_static("invalid"));
                    }
                    let trace = read(req.headers()).ok();
                    let status = match &connection.inner {
                        ClientInner::H2(sender) => {
                            req.extensions_mut()
                                .insert(h2::ext::Protocol::from(Protocol::Quota.http()));
                            let mut sender = sender.lock().await;
                            futures_util::future::poll_fn(|cx| sender.poll_ready(cx))
                                .await
                                .expect("ready");
                            let (response, _send) = sender.send_request(req, false).expect("send");
                            drop(sender);
                            response.await.expect("response").status()
                        }
                        ClientInner::H3 { sender, .. } => {
                            req.extensions_mut().insert(
                                Protocol::Quota
                                    .http()
                                    .parse::<h3::ext::Protocol>()
                                    .ok()
                                    .expect("protocol"),
                            );
                            let mut stream = sender.clone().send_request(req).await.expect("send");
                            stream.recv_response().await.expect("response").status()
                        }
                    };
                    if case == 1 {
                        assert_eq!(status, http::StatusCode::BAD_REQUEST);
                        assert!(requests.try_recv().is_err());
                    } else {
                        assert_eq!(status, http::StatusCode::OK);
                        let accepted = requests.recv().await.expect("accepted");
                        assert!(Some(accepted.stream.trace) == trace);
                    }
                }
            }
            cancel.cancel();
            h2.await.expect("H2 task").expect("H2 server");
            h3.await.expect("H3 task").expect("H3 server");
        })
        .await
        .expect("legacy CONNECT deadline");
    }
}
