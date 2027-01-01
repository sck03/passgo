#![allow(clippy::unwrap_used)]
use super::*;
mod path_mtu;
mod startup;

#[tokio::test]
async fn stalled_open_does_not_lock_settings_or_poison_the_next_request() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = crate::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from((*tls).clone()).unwrap(),
    ));
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_bidi_streams(1u32.into());
    config.transport_config(Arc::new(transport));
    let endpoint = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let address = endpoint.local_addr().unwrap();
    let stop = CancellationToken::new();
    let (incoming, mut requests) = mpsc::channel(1);
    let token = "a".repeat(64);
    let expected = token.clone();
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        authenticate: Arc::new(move |value| {
            (value == expected).then(|| Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::from_static(b"fresh")),
        incoming,
    };
    let serving = tokio::spawn(super::serve(endpoint, gateway, stop.clone()));
    let client = ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H3)
        .await
        .unwrap();
    let stream = client
        .open("localhost", "/passgo", &token, Protocol::Anchor)
        .await
        .unwrap();
    let peer = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    // A full carrier must report credit exhaustion before any request is sent.
    assert!(matches!(
        tokio::time::timeout(
            Duration::from_millis(40),
            client.open("localhost", "/passgo", &token, Protocol::Quota)
        )
        .await,
        Ok(Err(Error::Busy))
    ));
    assert!(matches!(
        tokio::time::timeout(
            Duration::from_millis(40),
            client.try_capabilities("localhost", &token)
        )
        .await,
        Ok(Err(Error::Busy))
    ));
    // Explicit control reads retain their independent, cancellable credit wait.
    {
        let caps = client.capabilities("localhost", &token);
        let limit = client.native_limit();
        tokio::pin!(caps, limit);
        assert!(futures_util::poll!(&mut caps).is_pending());
        assert!(matches!(futures_util::poll!(&mut limit), std::task::Poll::Ready(n) if n > 0));
    }
    drop((stream, peer));
    assert_eq!(
        client.capabilities("localhost", &token).await.unwrap(),
        b"fresh"[..]
    );
    assert!(requests.try_recv().is_err());
    // The response body can finish before the server observes its FIN ack
    // and returns the single bidirectional credit in MAX_STREAMS.
    let next = client
        .open("localhost", "/passgo", &token, Protocol::Anchor)
        .await
        .expect("an idle carrier must wait for the completed GET's credit");
    let incoming = requests.recv().await.unwrap();
    assert!(requests.try_recv().is_err());
    drop((next, incoming));
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_authenticated_control_reader_cannot_hold_the_h3_accept_loop() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let server_tls = crate::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let endpoint = super::endpoint("127.0.0.1:0".parse().unwrap(), server_tls).unwrap();
    let address = endpoint.local_addr().unwrap();
    let stop = CancellationToken::new();
    let (incoming, mut requests) = mpsc::channel(1);
    let authorized = Arc::new(tokio::sync::Notify::new());
    let observed = authorized.clone();
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        authenticate: Arc::new(|_| {
            Some(Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| {
            observed.notify_one();
            Bytes::from_static(b"bounded")
        }),
        incoming,
    };
    let serving = tokio::spawn(super::serve(endpoint, gateway, stop.clone()));
    let tls = crate::tls::client(Some(cert.cert.pem().as_bytes()), b"h3").unwrap();
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from((*tls).clone()).unwrap();
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport
        .stream_receive_window(1u32.into())
        .receive_window(65536u32.into())
        .max_idle_timeout(None);
    config.transport_config(Arc::new(transport));
    let mut client_endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client_endpoint.set_default_client_config(config);
    let connection = client_endpoint
        .connect(address, "localhost")
        .unwrap()
        .await
        .unwrap();
    let (mut driver, mut sender) = h3::client::builder()
        .enable_extended_connect(true)
        .enable_datagram(true)
        .build::<_, _, Bytes>(h3_quinn::Connection::new(connection.clone()))
        .await
        .unwrap();
    let driving = tokio::spawn(async move {
        let _ = poll_fn(|cx| driver.poll_close(cx)).await;
    });
    let token = "a".repeat(64);
    let mut stalled = sender
        .send_request(crate::request("localhost", "/capabilities", &token, None).unwrap())
        .await
        .unwrap();
    stalled.finish().await.unwrap();
    // A single byte cannot carry the response headers. Start the next
    // request after authorization, without granting any further credit.
    tokio::time::timeout(Duration::from_secs(2), authorized.notified())
        .await
        .unwrap();
    let resets = connection.stats().frame_rx.reset_stream;
    let unfinished = sender
        .send_request(crate::request("localhost", "/capabilities", &token, None).unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), authorized.notified())
        .await
        .unwrap();
    let body = tokio::time::timeout(Duration::from_secs(3), async {
        let mut fresh = sender
            .send_request(crate::request("localhost", "/capabilities", &token, None).unwrap())
            .await
            .unwrap();
        fresh.finish().await.unwrap();
        assert_eq!(
            fresh.recv_response().await.unwrap().status(),
            http::StatusCode::OK
        );
        let mut out = Vec::new();
        while let Some(mut chunk) = fresh.recv_data().await.unwrap() {
            out.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
            assert!(out.len() <= 4096);
        }
        out
    })
    .await
    .unwrap();
    assert_eq!(body, b"bounded");
    assert_eq!(connection.stats().frame_rx.reset_stream, resets);
    // Both blocked requests must time out independently.
    // Real I/O requires a real deadline. Reading the stalled response before
    // RESET_STREAM arrives would itself unblock the writer.
    tokio::time::timeout(REQUEST_TIMEOUT + Duration::from_secs(2), async {
        while connection.stats().frame_rx.reset_stream < resets + 2 {
            assert!(
                connection.close_reason().is_none(),
                "{:?}",
                connection.close_reason()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("blocked requests were not reset");
    drop(unfinished);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), stalled.recv_response())
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        connection.close_reason().is_none(),
        "{:?}",
        connection.close_reason()
    );
    // A stalled peer must not monopolize the shared H3 connection.
    let mut req = request("localhost", "/passgo", &token, Some(Protocol::Folio)).unwrap();
    req.extensions_mut().insert(
        Protocol::Folio
            .http()
            .parse::<h3::ext::Protocol>()
            .ok()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = sender.send_request(req).await.unwrap();
        assert!(stream.recv_response().await.unwrap().status().is_success());
        let peer = requests.recv().await.unwrap();
        assert_eq!(peer.protocol, Protocol::Folio);
        stream.finish().await.unwrap();
    })
    .await
    .expect("CONNECT blocked after a stalled request");
    stop.cancel();
    connection.close(0u32.into(), b"done");
    driving.abort();
    let _ = driving.await;
    serving.await.unwrap().unwrap();
}
