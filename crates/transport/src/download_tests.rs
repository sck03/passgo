#![allow(clippy::unwrap_used)]
use crate::*;

#[tokio::test]
async fn downloads_are_bounded_private_and_work_on_both_existing_carriers() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pem = cert.cert.pem();
        let key = cert.signing_key.serialize_pem();
        let (tcp, quic, address) = server_listeners(
            "127.0.0.1:0".parse().unwrap(),
            tls::server(pem.as_bytes(), key.as_bytes(), b"h3").unwrap(),
        )
        .unwrap();
        let (incoming, mut requests) = mpsc::channel(1);
        let expected = Bytes::from(vec![b'x'; 16 * 1024]);
        let bytes = expected.clone();
        let gateway = Gateway {
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
            authenticate: Arc::new(|_| None),
            capabilities: Arc::new(|_| panic!("download must not query proxy capabilities")),
            download: Some(Arc::new(move |path| match path {
                "/private/valid.yaml" => Some(bytes.clone()),
                "/private/oversized.yaml" => Some(Bytes::from(vec![0; 16 * 1024 + 1])),
                _ => None,
            })),
            incoming,
            path: "/passgo".into(),
        };
        let cancel = CancellationToken::new();
        let h2 = tokio::spawn(serve_h2(
            tcp,
            tls::server(pem.as_bytes(), key.as_bytes(), b"h2").unwrap(),
            gateway.clone(),
            cancel.clone(),
        ));
        let h3 = tokio::spawn(serve_h3(quic, gateway, cancel.clone()));
        let _tasks = channel::Tasks(vec![h2.abort_handle(), h3.abort_handle()]);
        for carrier in [Carrier::H2, Carrier::H3] {
            for path in [
                "/private/valid.yaml",
                "/private/oversized.yaml",
                "/private/invalid.yaml",
            ] {
                let connection =
                    ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                        .await
                        .unwrap();
                let request = http::Request::builder()
                    .method("GET")
                    .uri(format!("https://localhost{path}"))
                    .body(())
                    .unwrap();
                let (headers, body) = match &connection.inner {
                    ClientInner::H2(sender) => {
                        let (response, _) =
                            sender.lock().await.send_request(request, true).unwrap();
                        let (headers, mut recv) = response.await.unwrap().into_parts();
                        let mut body = Vec::new();
                        while let Some(chunk) = recv.data().await {
                            let chunk = chunk.unwrap();
                            recv.flow_control().release_capacity(chunk.len()).unwrap();
                            body.extend_from_slice(&chunk);
                        }
                        (headers, body)
                    }
                    ClientInner::H3 { sender, .. } => {
                        use bytes::Buf;
                        let mut stream = sender.clone().send_request(request).await.unwrap();
                        stream.finish().await.unwrap();
                        let response = stream.recv_response().await.unwrap();
                        let mut body = Vec::new();
                        while let Some(mut chunk) = stream.recv_data().await.unwrap() {
                            let remaining = chunk.remaining();
                            body.extend_from_slice(&chunk.copy_to_bytes(remaining));
                        }
                        (response.into_parts().0, body)
                    }
                };
                if path.ends_with("/valid.yaml") {
                    assert_eq!(headers.status, 200);
                    assert_eq!(headers.headers["cache-control"], "no-store");
                    assert_eq!(
                        headers.headers["content-length"],
                        expected.len().to_string()
                    );
                    assert_eq!(body, expected);
                } else {
                    assert_eq!(headers.status, 401);
                    assert!(body.is_empty());
                }
            }
        }
        assert!(requests.try_recv().is_err());
        cancel.cancel();
        h2.await.unwrap().unwrap();
        h3.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}
