#![allow(clippy::unwrap_used)]
use super::*;
use crate::{budget::Budget, session::udp::UdpState};
use passgo_transport::{Gateway, Identity};
use tokio::sync::mpsc;

#[tokio::test]
async fn h2_pool_deadlines_cover_contention_without_resetting_capability_time() {
    use futures_util::poll;
    use tokio::time::{advance, pause, timeout};
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let tls = passgo_transport::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h2",
    )
    .unwrap();
    let (first, seen) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let socket = listener.accept().await.unwrap().0;
        let tls = tokio_rustls::TlsAcceptor::from(tls)
            .accept(socket)
            .await
            .unwrap();
        let mut peer = h2::server::Builder::new()
            .enable_connect_protocol()
            .max_concurrent_streams(1)
            .handshake::<_, bytes::Bytes>(tls)
            .await
            .unwrap();
        let (request, _withhold_reply) = peer.accept().await.unwrap().unwrap();
        assert_eq!(request.uri().path(), "/capabilities");
        first.send(()).unwrap();
        assert!(peer.accept().await.is_none());
    });
    let conn = ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H2)
        .await
        .unwrap();
    let mut config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    config.nodes[0].port = address.port();
    let node = config.nodes[0].clone();
    let token = "ab".repeat(32);
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let caps = Capabilities {
        instance: "ff".repeat(16),
        generation: 1,
        protocols: vec![Protocol::Anchor],
        tcp: true,
        udp: true,
        anchor_attach: true,
        folio_repair: false,
    };
    client.pool.lock().await.insert(
        "key".into(),
        (Arc::downgrade(&conn), caps, Instant::now(), Instant::now()),
    );
    let acquire =
        |mode| client.connection("key", &node, &token, Carrier::H2, Family::Ipv4Only, mode);
    {
        let mut refresh = Box::pin(acquire(ConnectionMode::FreshCapabilities));
        tokio::select! {
            result = timeout(Duration::from_secs(3), seen) => result.unwrap().unwrap(),
            _ = &mut refresh => panic!("capabilities completed without a reply"),
        }
        pause();
        let mut blocked = Box::pin(acquire(ConnectionMode::CarrierTrial));
        assert!(poll!(&mut blocked).is_pending());
        advance(Duration::from_secs(2)).await;
        assert!(matches!(
            blocked.await,
            Err(Error::Protocol(Reject::Timeout))
        ));
        assert!(poll!(&mut refresh).is_pending());
        advance(Duration::from_secs(4)).await;
        assert!(matches!(
            refresh.await,
            Err(Error::Protocol(Reject::Timeout))
        ));
    }
    // Saturate the one H2 request slot, then its pending OPEN. The next
    // request holds the sender mutex while waiting for submission credit.
    let mut pending = Vec::new();
    for _ in 0..3 {
        let mut request = Box::pin(conn.capabilities("localhost", &token));
        assert!(poll!(&mut request).is_pending());
        pending.push(request);
        if poll!(Box::pin(conn.is_closed())).is_pending() {
            break;
        }
    }
    assert!(poll!(Box::pin(conn.is_closed())).is_pending());
    let mut reuse = Box::pin(acquire(ConnectionMode::CarrierTrial));
    assert!(poll!(&mut reuse).is_pending());
    advance(Duration::from_secs(2)).await;
    assert!(matches!(reuse.await, Err(Error::Protocol(Reject::Timeout))));
    drop(pending);
    assert!(!conn.is_closed().await);
    assert!(client.connecting.lock().await["key"].upgrade().is_none());
    let snapshot = client.snapshot();
    let stages: Vec<_> = snapshot
        .events
        .iter()
        .map(|e| e.reason.as_str())
        .filter(|e| e.starts_with("SETUP_"))
        .collect();
    assert_eq!(
        stages,
        [
            "SETUP_TIMEOUT carrier=H2 stage=pool-wait",
            "SETUP_TIMEOUT carrier=H2 stage=capabilities",
            "SETUP_TIMEOUT carrier=H2 stage=reuse"
        ]
    );
    peer.abort();
    let _ = peer.await;
}

#[tokio::test]
async fn native_response_before_open_ok_is_quarantined_until_control_validation() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = passgo_transport::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let (_, endpoint, address) =
        passgo_transport::server_listeners("127.0.0.1:0".parse().unwrap(), tls).unwrap();
    let (incoming, mut requests) = mpsc::channel(1);
    let stop = CancellationToken::new();
    let serving = tokio::spawn(passgo_transport::serve_h3(
        endpoint,
        Gateway {
            download: None,
            authenticate: Arc::new(|token| {
                (token == "ab".repeat(32)).then(|| Identity {
                    id: "test".into(),
                    cancel: CancellationToken::new(),
                })
            }),
            capabilities: Arc::new(|_| bytes::Bytes::new()),
            incoming,
            path: "/passgo".into(),
        },
        stop.clone(),
    ));
    struct Abort(tokio::task::JoinHandle<passgo_transport::Result<()>>);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _server = Abort(serving);
    let connection =
        ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H3)
            .await
            .unwrap();
    let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='localhost'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    for (protocol, denied) in Protocol::ALL
        .into_iter()
        .flat_map(|p| [(p, false), (p, true)])
    {
        let stream = connection
            .open("localhost", "/passgo", &"ab".repeat(32), protocol)
            .await
            .unwrap();
        let client = client.clone();
        let opening = tokio::spawn(async move {
            client
                .negotiate(
                    stream,
                    protocol,
                    &Target::new("localhost", 1).unwrap(),
                    &FlowOptions::udp(true),
                )
                .await
        });
        let mut remote = requests.recv().await.unwrap().stream;
        let request = remote.recv().await.unwrap();
        let (_, mut negotiated) = session::negotiate(&request.frame, &remote).unwrap();
        if protocol == Protocol::Anchor {
            negotiated.lease = Some([7; 32]);
        }
        let remote = Link {
            stream: remote,
            n: negotiated,
            budget: Budget::new(100_000_000),
            budget_wait_micros: Default::default(),
        };
        let payload = bytes::Bytes::from_static(b"response overtakes reliable OPEN_OK");
        UdpState::new(&remote)
            .send(payload.clone(), &remote)
            .await
            .unwrap();
        // QUIC datagrams and reliable stream data have independent ordering.
        // Delay only the control reply; the peer must retain, not deliver, data.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !opening.is_finished(),
            "native payload is not a control reply"
        );
        if denied {
            remote
                .send(&Frame::failure(protocol, Reject::Denied))
                .await
                .unwrap();
            assert!(matches!(
                opening.await.unwrap(),
                Err(crate::Error::Protocol(Reject::Denied))
            ));
            continue;
        }
        remote.send(&session::ok_frame(&remote.n)).await.unwrap();
        let mut link = opening.await.unwrap().unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), link.stream.recv())
            .await
            .expect("early native response must survive control negotiation")
            .unwrap();
        assert!(event.native);
        let data = UdpState::new(&link).receive(event, &link).await.unwrap();
        assert_eq!(data, vec![payload]);
    }
    stop.cancel();
}
