use crate::*;
use bytes::Buf;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn probe(
    connection: &ClientConnection,
    path: &str,
    token: Option<&str>,
    protocol: Option<Protocol>,
    duplicate: bool,
) -> (http::StatusCode, Vec<u8>) {
    let mut request = http::Request::builder()
        .method(if protocol.is_some() { "CONNECT" } else { "GET" })
        .uri(format!("https://localhost{path}"))
        .body(())
        .expect("loopback probe");
    if let Some(token) = token {
        request.headers_mut().insert(
            http::header::AUTHORIZATION,
            token.parse().expect("loopback probe"),
        );
    }
    if duplicate {
        request.headers_mut().append(
            http::header::AUTHORIZATION,
            "Bearer invalid".parse().expect("loopback probe"),
        );
    }
    match &connection.inner {
        ClientInner::H2(sender) => {
            if let Some(protocol) = protocol {
                request
                    .extensions_mut()
                    .insert(h2::ext::Protocol::from(protocol.http()));
            }
            let mut sender = sender.lock().await;
            futures_util::future::poll_fn(|cx| sender.poll_ready(cx))
                .await
                .expect("loopback probe");
            let (response, _) = sender.send_request(request, true).expect("loopback probe");
            drop(sender);
            let response = response.await.expect("loopback probe");
            let status = response.status();
            assert!(response.headers().is_empty(), "no private error headers");
            let mut body = response.into_body();
            let mut bytes = Vec::new();
            while let Some(data) = body.data().await {
                bytes.extend_from_slice(&data.expect("loopback probe"));
            }
            (status, bytes)
        }
        ClientInner::H3 { sender, .. } => {
            if let Some(protocol) = protocol {
                request.extensions_mut().insert(
                    protocol
                        .http()
                        .parse::<h3::ext::Protocol>()
                        .ok()
                        .expect("loopback probe"),
                );
            }
            let mut stream = sender
                .clone()
                .send_request(request)
                .await
                .expect("loopback probe");
            // A rejected request can be closed before our FIN is observed.
            let _ = stream.finish().await;
            let response = stream.recv_response().await.expect("loopback probe");
            let status = response.status();
            assert!(response.headers().is_empty(), "no private error headers");
            let mut bytes = Vec::new();
            while let Some(mut data) = stream.recv_data().await.expect("loopback probe") {
                bytes.extend_from_slice(&data.copy_to_bytes(data.remaining()));
            }
            (status, bytes)
        }
    }
}

#[tokio::test]
async fn unauthenticated_probes_are_uniform_and_never_reach_core() {
    let cert =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("loopback probe");
    let pem = cert.cert.pem();
    let key = cert.signing_key.serialize_pem();
    let (listener, endpoint, address) = server_listeners(
        "127.0.0.1:0".parse().expect("loopback probe"),
        tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("loopback probe"),
    )
    .expect("loopback probe");
    let token = "ab".repeat(32);
    let expected = token.clone();
    let (incoming, mut requests) = mpsc::channel(1);
    let called = Arc::new(AtomicUsize::new(0));
    let observed = called.clone();
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        authenticate: Arc::new(move |value| {
            (value == expected).then(|| Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
            Bytes::from_static(b"private-capabilities")
        }),
        incoming,
        path: "/passgo".into(),
    };
    let stop = CancellationToken::new();
    let h2 = tokio::spawn(serve_h2(
        listener,
        tls::server(pem.as_bytes(), key.as_bytes(), b"h2").expect("loopback probe"),
        gateway.clone(),
        stop.clone(),
    ));
    let h3 = tokio::spawn(serve_h3(endpoint, gateway, stop.clone()));
    for carrier in [Carrier::H2, Carrier::H3] {
        let authorized = format!("Bearer {token}");
        let wrong = format!("Bearer {}", "cd".repeat(32));
        let tls = ClientTls::new(Some(pem.as_bytes()), carrier).expect("test roots");
        let verified = AtomicUsize::new(0);
        let observe = || {
            verified.fetch_add(1, Ordering::Relaxed);
        };
        assert!(matches!(
            ClientConnection::connect_observed(address, "wrong.invalid", tls.clone(), observe)
                .await,
            Err(Error::Tls)
        ));
        assert_eq!(verified.load(Ordering::Relaxed), 0);
        let mut connection =
            ClientConnection::connect_observed(address, "localhost", tls.clone(), observe)
                .await
                .expect("loopback probe");
        assert_eq!(verified.load(Ordering::Relaxed), 1);
        let mut cases = vec![
            ("/", None, None, false),
            ("/capabilities", Some(wrong.as_str()), None, false),
            ("/missing", Some("Basic invalid"), None, false),
            ("/capabilities", Some(authorized.as_str()), None, true),
        ];
        for protocol in Protocol::ALL {
            cases.push(("/passgo", Some(wrong.as_str()), Some(protocol), false));
        }
        for (index, (path, token, protocol, duplicate)) in cases.into_iter().enumerate() {
            // Eight denials close an unauthenticated connection. Its eighth
            // response must arrive; further cases use a fresh transport.
            if index != 0 && index % 8 == 0 {
                connection =
                    ClientConnection::connect_observed(address, "localhost", tls.clone(), observe)
                        .await
                        .expect("fresh loopback probe");
            }
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                probe(&connection, path, token, protocol, duplicate),
            )
            .await
            .expect("loopback probe");
            assert_eq!(result, (http::StatusCode::UNAUTHORIZED, Vec::new()));
        }
        assert!(requests.try_recv().is_err());
        assert_eq!(
            called.load(Ordering::Relaxed),
            if carrier == Carrier::H2 { 0 } else { 1 }
        );
        assert_eq!(
            connection
                .capabilities("localhost", &token)
                .await
                .expect("loopback probe"),
            b"private-capabilities"[..]
        );
    }
    stop.cancel();
    h2.await.expect("loopback probe").expect("loopback probe");
    h3.await.expect("loopback probe").expect("loopback probe");
}

#[tokio::test(start_paused = true)]
async fn connect_readiness_tracks_driver_progress_and_has_one_deadline() {
    use std::{cell::Cell, task::Poll};
    let polls = Cell::new(0);
    let enabled = Cell::new(false);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let pending = wait_for_connect(
        |cx| {
            polls.set(polls.get() + 1);
            if std::pin::Pin::new(&mut rx).poll(cx).is_ready() {
                enabled.set(true);
            }
            Poll::<()>::Pending
        },
        || enabled.get().then_some(true),
    );
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(polls.get(), 1);
    tx.send(()).expect("signal settings");
    pending.await.expect("driver observed enabled settings");
    assert_eq!(polls.get(), 2);
    assert!(matches!(
        wait_for_connect(|_| Poll::Ready(()), || Some(true)).await,
        Err(Error::Closed)
    ));
    let start = tokio::time::Instant::now();
    assert!(matches!(
        wait_for_connect(|_| Poll::<()>::Pending, || None).await,
        Err(Error::Timeout)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    let start = tokio::time::Instant::now();
    assert!(matches!(
        wait_for_connect(|_| Poll::<()>::Pending, || Some(false)).await,
        Err(Error::Capability)
    ));
    assert!(start.elapsed().is_zero());
}

#[tokio::test]
async fn unauthenticated_idle_connections_release_transport_slots() {
    let cert =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("loopback probe");
    let pem = cert.cert.pem();
    let key = cert.signing_key.serialize_pem();
    let (listener, endpoint, address) = server_listeners(
        "127.0.0.1:0".parse().expect("loopback probe"),
        tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("loopback probe"),
    )
    .expect("loopback probe");
    let (incoming, _requests) = mpsc::channel(1);
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        authenticate: Arc::new(|_| None),
        capabilities: Arc::new(|_| panic!("unauthenticated")),
        incoming,
        path: "/passgo".into(),
    };
    let stop = CancellationToken::new();
    let h2 = tokio::spawn(serve_h2(
        listener,
        tls::server(pem.as_bytes(), key.as_bytes(), b"h2").expect("loopback probe"),
        gateway.clone(),
        stop.clone(),
    ));
    let h3 = tokio::spawn(serve_h3(endpoint, gateway, stop.clone()));
    let mut peers = Vec::new();
    for carrier in [Carrier::H2, Carrier::H3] {
        peers.push(
            ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                .await
                .expect("loopback probe"),
        );
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    for peer in peers {
        assert!(
            tokio::time::timeout(
                Duration::from_secs(2),
                peer.capabilities("localhost", &"ab".repeat(32))
            )
            .await
            .expect("loopback probe")
            .is_err()
        );
    }
    stop.cancel();
    h2.await.expect("loopback probe").expect("loopback probe");
    h3.await.expect("loopback probe").expect("loopback probe");
}
