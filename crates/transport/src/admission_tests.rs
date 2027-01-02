//! Real peers distinguish bounded setup from authenticated connection ownership.
use crate::*;
use std::sync::atomic::{AtomicUsize, Ordering};
struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn charged_requests_refund_unsent_credit_and_stop_after_closure() {
    let used = Arc::new(AtomicUsize::new(0));
    let active = used.clone();
    let (queue, receiver) = RequestQueue::charged(move || {
        active.fetch_add(1, Ordering::SeqCst);
        Some(Reservation(active.clone()))
    });
    let slot = queue.try_reserve().expect("credit");
    assert_eq!(used.load(Ordering::SeqCst), 1);
    drop(slot);
    assert_eq!(used.load(Ordering::SeqCst), 0);
    drop(receiver);
    assert!(queue.try_reserve().is_none());
}

#[tokio::test]
async fn new_connections_follow_memory_recovery_and_old_credit_does_not_move() {
    for carrier in [Carrier::H2, Carrier::H3] {
        tokio::time::timeout(Duration::from_secs(15), adaptive_connections(carrier))
            .await
            .expect("adaptive connection test");
    }
}

async fn adaptive_connections(carrier: Carrier) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("certificate");
    let pem = cert.cert.pem();
    let key = cert.signing_key.serialize_pem();
    let tls = tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("TLS");
    let shares = Arc::new(AtomicUsize::new(1));
    let capacity = shares.clone();
    let settings = ListenerSettings::live(tls.clone(), move || {
        let bytes = capacity.load(Ordering::SeqCst) * passgo_protocol::WINDOW;
        Parameters::new(bytes, Congestion::Cubic).with_budget(bytes)
    })
    .expect("live settings");
    let (tcp, udp, addr) = server_listeners_with_parameters(
        "127.0.0.1:0".parse().expect("address"),
        tls,
        settings.current(),
    )
    .expect("listeners");
    let waiting = Arc::new(AtomicUsize::new(0));
    let active = waiting.clone();
    let limit = shares.clone();
    let (incoming, mut requests) = RequestQueue::charged(move || {
        active
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < limit.load(Ordering::SeqCst)).then_some(n + 1)
            })
            .ok()?;
        Some(Reservation(active.clone()))
    });
    let (observed, mut phases) = mpsc::unbounded_channel();
    let token = "ab".repeat(32);
    let secret = token.clone();
    let gateway = Gateway {
        reserve_connection: Arc::new(move |phase| {
            if let ConnectionPhase::Authenticated(c, parameters) = phase {
                assert!(c == carrier);
                observed.send(parameters).ok()?;
            }
            Some(Box::new(()))
        }),
        authenticate: Arc::new(move |value| {
            (value == secret).then(|| Identity {
                id: "fixture".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::from_static(b"caps")),
        download: None,
        incoming,
        path: "/passgo".into(),
    };
    let stop = CancellationToken::new();
    let task = match carrier {
        Carrier::H2 => {
            drop(udp);
            let tls = tls::server(pem.as_bytes(), key.as_bytes(), b"h2").expect("TLS");
            tokio::spawn(serve_h2_with_parameters(
                tcp,
                tls,
                gateway,
                stop.clone(),
                settings,
            ))
        }
        Carrier::H3 => {
            drop(tcp);
            tokio::spawn(serve_h3_with_parameters(
                udp,
                gateway,
                stop.clone(),
                settings,
            ))
        }
    };
    let connect = || ClientConnection::connect(addr, "localhost", Some(pem.as_bytes()), carrier);
    let open = |client: Arc<ClientConnection>| {
        let token = token.clone();
        async move {
            client
                .open("localhost", "/passgo", &token, Protocol::Anchor)
                .await
        }
    };
    let small = connect().await.expect("constrained handshake");
    // Memory changes between negotiation and auth. Charge the actual settings.
    shares.store(5, Ordering::SeqCst);
    let first = open(small.clone()).await.expect("original credit");
    let low = phases.recv().await.expect("first");
    assert_eq!(low.request_credit(), 1);
    assert!(matches!(open(small.clone()).await, Err(Error::Busy)));
    let larger = connect().await.expect("recovered handshake");
    let mut streams = vec![first];
    for _ in 0..4 {
        streams.push(open(larger.clone()).await.expect("new credit"));
    }
    let high = phases.recv().await.expect("second");
    assert_eq!(high.request_credit(), 5);
    assert!(high.datagram_bytes() > low.datagram_bytes());
    assert_eq!(waiting.load(Ordering::SeqCst), 5);
    shares.store(1, Ordering::SeqCst);
    let pressured = connect().await.expect("pressure handshake");
    assert!(open(pressured.clone()).await.is_err());
    assert_eq!(phases.recv().await.expect("third").request_credit(), 1);
    let mut peers = Vec::new();
    while let Ok((peer, charge)) = requests.try_recv() {
        drop(charge);
        peers.push(peer);
    }
    assert_eq!(peers.len(), 5);
    assert_eq!(waiting.load(Ordering::SeqCst), 0);
    // A pre-existing larger connection can still use its fifth negotiated stream.
    streams.push(
        open(larger.clone())
            .await
            .expect("unused negotiated credit"),
    );
    assert!(matches!(open(larger.clone()).await, Err(Error::Busy)));
    assert!(matches!(open(small.clone()).await, Err(Error::Busy)));
    assert_eq!(requests.len(), 1);
    drop(requests);
    assert_eq!(waiting.load(Ordering::SeqCst), 0);
    drop((peers, streams, pressured, small, larger));
    stop.cancel();
    task.await.expect("task").expect("server");
}
#[tokio::test]
async fn authenticated_connections_exceed_sixty_four_and_resources_release_on_disconnect() {
    for carrier in [Carrier::H2, Carrier::H3] {
        tokio::time::timeout(Duration::from_secs(20), async {
            let cert =
                rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("certificate");
            let pem = cert.cert.pem();
            let tls = tls::server(
                pem.as_bytes(),
                cert.signing_key.serialize_pem().as_bytes(),
                b"h3",
            )
            .expect("TLS");
            let (tcp, udp, address) =
                server_listeners("127.0.0.1:0".parse().expect("address"), tls).expect("listeners");
            let used = Arc::new(AtomicUsize::new(0));
            let count = used.clone();
            let revoke = CancellationToken::new();
            let identity_cancel = revoke.clone();
            let (incoming, _requests) = mpsc::channel(1);
            let gateway = Gateway {
                reserve_connection: Arc::new(move |phase| {
                    if matches!(phase, ConnectionPhase::Handshake) {
                        return Some(Box::new(()));
                    }
                    let mut current = count.load(Ordering::SeqCst);
                    loop {
                        if current >= 65 {
                            return None;
                        }
                        match count.compare_exchange_weak(
                            current,
                            current + 1,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => break,
                            Err(actual) => current = actual,
                        }
                    }
                    Some(Box::new(Reservation(count.clone())))
                }),
                authenticate: Arc::new(move |token| {
                    (token == "ab".repeat(32)).then(|| Identity {
                        id: "fixture".into(),
                        cancel: identity_cancel.clone(),
                    })
                }),
                capabilities: Arc::new(|_| Bytes::from_static(b"caps")),
                download: None,
                incoming: incoming.into(),
                path: "/passgo".into(),
            };
            let stop = CancellationToken::new();
            let serving = match carrier {
                Carrier::H2 => {
                    drop(udp);
                    let tls = tls::server(
                        pem.as_bytes(),
                        cert.signing_key.serialize_pem().as_bytes(),
                        b"h2",
                    )
                    .expect("TLS");
                    tokio::spawn(serve_h2(tcp, tls, gateway, stop.clone()))
                }
                Carrier::H3 => {
                    drop(tcp);
                    tokio::spawn(serve_h3(udp, gateway, stop.clone()))
                }
            };
            let mut peers = Vec::new();
            for _ in 0..65 {
                let peer =
                    ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                        .await
                        .expect("connection");
                assert_eq!(
                    peer.capabilities("localhost", &"ab".repeat(32))
                        .await
                        .expect("capabilities"),
                    Bytes::from_static(b"caps")
                );
                peers.push(peer);
            }
            assert_eq!(used.load(Ordering::SeqCst), 65);
            let extra =
                ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                    .await
                    .expect("extra connection");
            assert!(
                extra
                    .capabilities("localhost", &"cd".repeat(32))
                    .await
                    .is_err()
            );
            assert_eq!(
                used.load(Ordering::SeqCst),
                65,
                "authentication precedes resource admission"
            );
            assert!(
                extra
                    .capabilities("localhost", &"ab".repeat(32))
                    .await
                    .is_err(),
                "resource exhaustion is explicit"
            );
            assert_eq!(
                peers[0]
                    .capabilities("localhost", &"ab".repeat(32))
                    .await
                    .expect("old connection"),
                Bytes::from_static(b"caps")
            );
            drop(extra);
            drop(peers);
            tokio::time::timeout(Duration::from_secs(3), async {
                while used.load(Ordering::SeqCst) != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("connection reservations released");
            let revoked =
                ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                    .await
                    .expect("revocable connection");
            revoked
                .capabilities("localhost", &"ab".repeat(32))
                .await
                .expect("authenticated owner");
            revoke.cancel();
            tokio::time::timeout(Duration::from_secs(3), async {
                while used.load(Ordering::SeqCst) != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("revocation releases idle connection storage");
            drop(revoked);
            stop.cancel();
            serving.await.expect("server task").expect("server");
        })
        .await
        .expect("bounded connection admission regression");
    }
}
