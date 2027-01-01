#![allow(clippy::unwrap_used)]
use super::*;
use crate::{budget::Budget, session::udp::UdpState};
use passgo_transport::{Gateway, Identity};
use tokio::sync::mpsc;

#[tokio::test]
async fn only_a_single_non_trial_h3_peer_gets_overlapped_credentials() {
    use super::setup::Setup;
    let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='localhost'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    for mode in [
        ConnectionMode::Normal,
        ConnectionMode::FreshCapabilities,
        ConnectionMode::CarrierTrial,
    ] {
        let setup = Setup::new(&client, Carrier::H3, mode);
        assert!(!setup.overlap_capabilities(0));
        assert!(!setup.overlap_capabilities(2));
        assert_eq!(
            setup.overlap_capabilities(1),
            !matches!(mode, ConnectionMode::CarrierTrial)
        );
        assert!(!Setup::new(&client, Carrier::H2, mode).overlap_capabilities(1));
    }
    let setup = Setup::new(&client, Carrier::H3, ConnectionMode::Normal);
    setup.verified();
    setup.settings_received();
    setup.dial_failed(&Reject::Timeout.into());
    assert_eq!(
        client.snapshot().events.last().unwrap().reason,
        "SETUP_TIMEOUT carrier=H3 stage=capabilities"
    );
}

#[tokio::test]
async fn only_valid_h3_capabilities_enter_the_pool_and_reuse_extends_retention() {
    use std::sync::atomic::AtomicUsize;
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = passgo_transport::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let endpoint = passgo_transport::h3_endpoint("127.0.0.1:0".parse().unwrap(), tls).unwrap();
    let mut config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    config.nodes[0].port = endpoint.local_addr().unwrap().port();
    config.nodes[0].ca_pem = Some(cert.cert.pem());
    config.nodes[0].port_strategy = crate::config::PortStrategy::Ordered;
    let node = config.nodes[0].clone();
    let token = "ab".repeat(32);
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let gets = Arc::new(AtomicUsize::new(0));
    let count = gets.clone();
    let stop = CancellationToken::new();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        incoming,
        authenticate: Arc::new(|t| {
            (t == "ab".repeat(32)).then(|| Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| {
            let index = count.fetch_add(1, Ordering::Relaxed);
            let mut caps = Capabilities {
                wire_version: passgo_protocol::WIRE_VERSION,
                resources: None,
                instance: "ff".repeat(16),
                generation: 1,
                protocols: vec![Protocol::Anchor],
                tcp: true,
                udp: true,
                anchor_attach: true,
                folio_repair: false,
            };
            match index {
                0 => return bytes::Bytes::from_static(b"{"),
                1 => caps.generation = 0,
                2 => caps.folio_repair = true,
                3 => caps.protocols.push(Protocol::Anchor),
                4 => caps.instance.clear(),
                5 => caps.wire_version = 1,
                6 => {
                    let mut value = serde_json::to_value(&caps).unwrap();
                    value.as_object_mut().unwrap().remove("wire_version");
                    return serde_json::to_vec(&value).unwrap().into();
                }
                _ => {}
            }
            serde_json::to_vec(&caps).unwrap().into()
        }),
    };
    let serving = tokio::spawn(passgo_transport::serve_h3(endpoint, gateway, stop.clone()));
    let key = PoolKey::at_endpoint(&client.state(), &node, Carrier::H3, node.port);
    let acquire = || {
        client.connection(
            &key,
            &node,
            &token,
            Carrier::H3,
            Family::Ipv4Only,
            ConnectionMode::Normal,
        )
    };
    for attempt in 1..=5 {
        assert!(matches!(
            acquire().await,
            Err(Error::Protocol(Reject::Capability))
        ));
        assert!(client.pool.lock().await.is_empty());
        assert_eq!(gets.load(Ordering::Relaxed), attempt);
    }
    assert!(matches!(
        acquire().await,
        Err(Error::Protocol(Reject::Version))
    ));
    assert!(client.pool.lock().await.is_empty());
    assert!(matches!(
        acquire().await,
        Err(Error::Protocol(Reject::Capability))
    ));
    assert!(client.pool.lock().await.is_empty());
    assert_eq!(gets.load(Ordering::Relaxed), 7);
    let (first, _) = acquire().await.unwrap();
    let spare = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = spare.local_addr().unwrap().port();
    let mut grouped = node.clone();
    grouped.ports.push(port);
    let (fallback, _) = client
        .connection(
            &key.at_port(port),
            &grouped,
            &token,
            Carrier::H3,
            Family::Ipv4Only,
            ConnectionMode::Normal,
        )
        .await
        .unwrap();
    assert!(
        Arc::ptr_eq(&first, &fallback),
        "an ordered endpoint may reuse the live grouped fallback"
    );
    drop(fallback);
    assert_eq!(gets.load(Ordering::Relaxed), 8);
    let weak = Arc::downgrade(&first);
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(1500)).await;
    let (second, _) = acquire().await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    drop((first, second));
    // The first deadline must not evict a connection used by a second burst.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        weak.upgrade().is_some(),
        "recently reused H3 connection was evicted"
    );
    tokio::time::sleep(Duration::from_millis(1350)).await;
    assert!(
        weak.upgrade().is_none(),
        "idle connection outlived its last lease"
    );
    tokio::time::resume();
    assert_eq!(gets.load(Ordering::Relaxed), 8);
    assert!(requests.try_recv().is_err());
    // Clear the pool while a real authenticated refresh is waiting on I/O.
    // Neither the weak index nor the short strong lease may be restored.
    let (held, held_caps) = acquire().await.unwrap();
    let mut refresh = Box::pin(client.connection(
        &key,
        &node,
        &token,
        Carrier::H3,
        Family::Ipv4Only,
        ConnectionMode::FreshCapabilities,
    ));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    client.clear_connections().await;
    let (late, _) = refresh.await.unwrap();
    assert!(Arc::ptr_eq(&held, &late));
    assert_eq!(gets.load(Ordering::Relaxed), 10);
    assert!(client.pool.lock().await.is_empty());
    assert!(client.warm.lock().await.is_empty());
    assert!(requests.try_recv().is_err());
    client.pool.lock().await.insert(
        key.clone(),
        vec![(
            Arc::downgrade(&held),
            held_caps,
            Instant::now(),
            Instant::now() - Duration::from_secs(30 * 60),
        )],
    );
    let (replacement, _) = acquire().await.unwrap();
    assert!(
        !Arc::ptr_eq(&held, &replacement),
        "expired connections cannot accept new requests"
    );
    assert!(
        !held.is_closed().await,
        "age rotation cannot close existing ownership"
    );
    assert!(
        requests.try_recv().is_err(),
        "rotation must not invent a target OPEN"
    );
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn random_pool_reuse_follows_the_selected_port() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = passgo_transport::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let first = passgo_transport::h3_endpoint("127.0.0.1:0".parse().unwrap(), tls.clone()).unwrap();
    let second = passgo_transport::h3_endpoint("127.0.0.1:0".parse().unwrap(), tls).unwrap();
    let ports = [
        first.local_addr().unwrap().port(),
        second.local_addr().unwrap().port(),
    ];
    let capabilities = serde_json::to_vec(&Capabilities {
        wire_version: passgo_protocol::WIRE_VERSION,
        resources: None,
        instance: "ff".repeat(16),
        generation: 1,
        protocols: vec![Protocol::Anchor],
        tcp: true,
        udp: true,
        anchor_attach: true,
        folio_repair: false,
    })
    .unwrap();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = Gateway {
        pending: Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        incoming,
        authenticate: Arc::new(|token| {
            (token == "ab".repeat(32)).then(|| Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| capabilities.clone().into()),
    };
    let stop = CancellationToken::new();
    let serving = [first, second].map(|endpoint| {
        tokio::spawn(passgo_transport::serve_h3(
            endpoint,
            gateway.clone(),
            stop.clone(),
        ))
    });
    let mut config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    config.nodes[0].port = ports[0];
    config.nodes[0].ports = vec![ports[1]];
    config.nodes[0].ca_pem = Some(cert.cert.pem());
    let node = config.nodes[0].clone();
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let key = PoolKey::at_endpoint(&client.state(), &node, Carrier::H3, node.port);
    let token = "ab".repeat(32);
    let acquire = |port| {
        let key = key.at_port(port);
        let client = &client;
        let node = &node;
        let token = &token;
        async move {
            client
                .connection(
                    &key,
                    node,
                    token,
                    Carrier::H3,
                    Family::Ipv4Only,
                    ConnectionMode::Normal,
                )
                .await
                .unwrap()
                .0
        }
    };
    let first = acquire(ports[0]).await;
    let second = acquire(ports[1]).await;
    assert_eq!(first.peer.port(), ports[0]);
    assert_eq!(second.peer.port(), ports[1]);
    assert!(!Arc::ptr_eq(&first, &second));
    assert!(Arc::ptr_eq(&second, &acquire(ports[1]).await));
    assert!(requests.try_recv().is_err());
    stop.cancel();
    for task in serving {
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn native_request_skips_more_than_32_full_quic_peers_before_any_submission() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = passgo_transport::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    // Local stream policy is unrestricted. Only the peer's live QUIC credit
    // can produce Busy, after the local capacity check and before HEADERS.
    let params = passgo_transport::Parameters::default().with_budget(passgo_protocol::WINDOW);
    assert_eq!(params.request_credit(), 1);
    let (_tcp, endpoint, addr) = passgo_transport::server_listeners_with_parameters(
        "127.0.0.1:0".parse().unwrap(),
        tls,
        params,
    )
    .unwrap();
    let caps = Capabilities {
        wire_version: passgo_protocol::WIRE_VERSION,
        resources: None,
        instance: "ff".repeat(16),
        generation: 1,
        protocols: vec![Protocol::Anchor],
        tcp: true,
        udp: true,
        anchor_attach: true,
        folio_repair: false,
    };
    let body = bytes::Bytes::from(serde_json::to_vec(&caps).unwrap());
    let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = gets.clone();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = Gateway {
        pending: Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        incoming,
        authenticate: Arc::new(|t| {
            (t == "ab".repeat(32)).then(|| Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            body.clone()
        }),
    };
    let stop = CancellationToken::new();
    let serving = tokio::spawn(passgo_transport::serve_h3(endpoint, gateway, stop.clone()));
    let mut config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    config.nodes[0].port = addr.port();
    config.nodes[0].ca_pem = Some(cert.cert.pem());
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let state = client.state();
    let node = &state.config.nodes[0];
    let token = "ab".repeat(32);
    let key = pool_key(&state, node, Carrier::H3, Protocol::Anchor).at_port(addr.port());
    let mut busy = Vec::new();
    for _ in 0..33 {
        let conn = ClientConnection::connect(
            addr,
            "localhost",
            Some(cert.cert.pem().as_bytes()),
            Carrier::H3,
        )
        .await
        .unwrap();
        let stream = conn
            .open("localhost", "/passgo", &token, Protocol::Anchor)
            .await
            .unwrap();
        let peer = requests.recv().await.unwrap();
        assert!(conn.has_capacity(state.config.resources.streams).await);
        busy.push((conn, stream, peer));
    }
    let now = Instant::now();
    client.pool.lock().await.insert(
        key,
        busy.iter()
            .map(|(conn, ..)| (Arc::downgrade(conn), caps.clone(), now, now))
            .collect(),
    );
    let options = FlowOptions::udp(true);
    let plan = RequestPlan {
        state: &state,
        node,
        token: &token,
        protocol: Protocol::Anchor,
        options: &options,
        log: None,
    };
    let opened = plan
        .open(
            &client,
            busy[0].0.clone(),
            caps.clone(),
            Some(&caps.instance),
        )
        .await;
    assert_eq!(
        gets.load(Ordering::Relaxed),
        1,
        "exactly one new capability query"
    );
    let (fresh, observed, stream) = opened.unwrap();
    assert_eq!(observed.instance, caps.instance);
    assert!(
        busy.iter()
            .all(|(conn, ..)| !Arc::ptr_eq(conn, &fresh) && conn.active_streams() == 1)
    );
    let peer = requests.recv().await.unwrap();
    assert!(requests.try_recv().is_err());
    drop((peer, stream));
    assert_eq!(fresh.active_streams(), 0);
    drop(busy);
    stop.cancel();
    serving.await.unwrap().unwrap();
}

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
        wire_version: passgo_protocol::WIRE_VERSION,
        resources: None,
        instance: "ff".repeat(16),
        generation: 1,
        protocols: vec![Protocol::Anchor],
        tcp: true,
        udp: true,
        anchor_attach: true,
        folio_repair: false,
    };
    let key = PoolKey::at_endpoint(&client.state(), &node, Carrier::H2, node.port);
    client.pool.lock().await.insert(
        key.clone(),
        vec![(
            Arc::downgrade(&conn),
            caps.clone(),
            Instant::now(),
            Instant::now(),
        )],
    );
    client.retain_connection(&key, &conn, 0).await;
    let acquire =
        |mode| client.connection(&key, &node, &token, Carrier::H2, Family::Ipv4Only, mode);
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
    assert!(!client.pool.lock().await.contains_key(&key));
    assert!(!client.warm.lock().await.contains_key(&key));
    assert!(!conn.is_closed().await, "existing owners keep the carrier");
    // Reinsert the same peer solely to exercise the independent sender-lock deadline.
    client.pool.lock().await.insert(
        key.clone(),
        vec![(Arc::downgrade(&conn), caps, Instant::now(), Instant::now())],
    );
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
    assert!(client.connecting.lock().await[&key].upgrade().is_none());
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
            "SETUP_TIMEOUT carrier=H2 stage=capabilities-refresh",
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
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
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
                    1,
                )
                .await
        });
        let mut remote = requests.recv().await.unwrap().stream;
        let request = remote.recv().await.unwrap();
        let (_, mut negotiated) = session::negotiate(&request.frame, &remote).unwrap();
        if protocol.descriptor().session_handle() {
            negotiated.lease = Some([7; 32]);
        }
        let remote = Link {
            stream: remote,
            n: negotiated,
            budget: Budget::new(100_000_000),
            network_generation: 0,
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
        remote
            .send(&session::ok_frame(&remote.n).unwrap())
            .await
            .unwrap();
        let mut link = opening.await.unwrap().unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), link.stream.recv())
            .await
            .expect("early native response must survive control negotiation")
            .unwrap();
        assert!(event.native);
        let data = UdpState::new(&link).receive(event, &link).await.unwrap();
        assert!(data.eq([payload]));
    }
    stop.cancel();
}
