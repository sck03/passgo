#![allow(clippy::unwrap_used)]
use super::*;
use passgo_protocol::wire::Value as V;
use tokio_util::sync::CancellationToken;

#[test]
fn prepared_native_bytes_match_http_datagrams_at_every_id_width() {
    use passgo_protocol::Protocol;
    for quarter in [
        0,
        63,
        64,
        16_383,
        16_384,
        (1 << 30) - 1,
        1 << 30,
        (1u64 << 60) - 1,
    ] {
        let id = h3::quic::StreamId::try_from(quarter * 4).unwrap();
        for protocol in Protocol::ALL {
            let mut fields = vec![V::U(42), V::B(vec![0xab; 1000].into())];
            if protocol == Protocol::Anchor {
                fields.insert(0, V::U(1));
            }
            let frame = Frame::new(protocol, "PACKET", fields);
            let mut standard =
                h3_datagram::datagram::Datagram::new(id, frame.encode().unwrap()).encode();
            let bytes = encode_datagram(id, frame.prepare().unwrap()).unwrap();
            assert_eq!(bytes, standard.copy_to_bytes(standard.remaining()));
            let decoded = h3_datagram::datagram::Datagram::decode(bytes).unwrap();
            assert_eq!(decoded.stream_id(), id);
            assert!(Frame::decode(&decoded.into_payload()).unwrap().fields == frame.fields);
        }
    }
}

struct Loopback {
    connection: Arc<crate::ClientConnection>,
    requests: mpsc::Receiver<crate::Incoming>,
    stop: CancellationToken,
    serving: tokio::task::JoinHandle<Result<()>>,
}

async fn loopback(carrier: crate::Carrier) -> Loopback {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let alpn: &[u8] = if carrier == crate::Carrier::H2 {
        b"h2"
    } else {
        b"h3"
    };
    let tls = crate::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        alpn,
    )
    .unwrap();
    let stop = CancellationToken::new();
    let (incoming, requests) = mpsc::channel(1);
    let gateway = crate::Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        path: "/passgo".into(),
        authenticate: Arc::new(|_| {
            Some(crate::Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::new()),
        incoming,
    };
    let (address, serving) = if carrier == crate::Carrier::H2 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (
            address,
            tokio::spawn(crate::serve_h2(listener, tls, gateway, stop.clone())),
        )
    } else {
        let endpoint = crate::h3_transport::endpoint("127.0.0.1:0".parse().unwrap(), tls).unwrap();
        let address = endpoint.local_addr().unwrap();
        (
            address,
            tokio::spawn(crate::h3_transport::serve(endpoint, gateway, stop.clone())),
        )
    };
    let connection = crate::ClientConnection::connect(
        address,
        "localhost",
        Some(cert.cert.pem().as_bytes()),
        carrier,
    )
    .await
    .unwrap();
    Loopback {
        connection,
        requests,
        stop,
        serving,
    }
}

#[tokio::test]
async fn a_congestion_window_of_pending_datagrams_outweighs_free_memory_until_drain() {
    let Loopback {
        connection,
        mut requests,
        stop,
        serving,
    } = loopback(crate::Carrier::H3).await;
    let stream = connection
        .open(
            "localhost",
            "/passgo",
            &"a".repeat(64),
            passgo_protocol::Protocol::Anchor,
        )
        .await
        .unwrap();
    let mut peer = requests.recv().await.unwrap().stream;
    stream.activate_datagrams();
    peer.activate_datagrams();
    let frame = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "PACKET",
        vec![V::U(1), V::U(0), V::B(Bytes::from(vec![9; 900]))],
    );
    let (conn, _) = stream.datagram.as_ref().unwrap();
    let capacity = conn.datagram_send_buffer_space();
    let cwnd = conn.stats().path.cwnd as usize;
    assert!(cwnd > 0 && capacity / 2 > cwnd);
    let lifetime = Some(Duration::from_millis(30));
    assert!(stream.parity_ready(lifetime));
    assert!(!stream.parity_ready(Some(Duration::ZERO)));
    assert!(!connection.submission_backlogged());
    // Stay on this task so the real Quinn driver cannot drain its send queue.
    let mut count = 0;
    while capacity - conn.datagram_send_buffer_space() < cwnd {
        let mut send = std::pin::pin!(stream.send_native(&frame));
        match std::future::Future::poll(
            send.as_mut(),
            &mut std::task::Context::from_waker(std::task::Waker::noop()),
        ) {
            std::task::Poll::Ready(result) => result.unwrap(),
            std::task::Poll::Pending => panic!("blocked before the path window was queued"),
        }
        count += 1;
    }
    assert!(conn.datagram_send_buffer_space() > capacity / 2);
    let observation = connection.native_datagram_observation().unwrap();
    assert_eq!(observation.datagram_send_capacity_bytes, capacity);
    assert_eq!(
        observation.datagram_send_queued_bytes,
        capacity - conn.datagram_send_buffer_space()
    );
    assert_eq!(observation.quic_congestion_window_bytes as usize, cwnd);
    assert_eq!(observation.quic_path_mtu, conn.stats().path.current_mtu);
    assert!(stream.parity_ready(None), "TCP policy is unchanged");
    if conn.stats().path.congestion_events == 0 {
        assert!(
            stream.parity_ready(lifetime),
            "a healthy burst keeps repair"
        );
    }
    assert!(
        connection.submission_backlogged(),
        "capacity={capacity}, queued={}, cwnd={cwnd}, count={count}",
        capacity - conn.datagram_send_buffer_space()
    );
    // Pressure only affects preferences. Another original is still admissible.
    stream.send_native(&frame).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        for _ in 0..=count {
            let packet = peer.recv().await.unwrap();
            assert!(packet.native && packet.frame.fields == frame.fields);
        }
    })
    .await
    .unwrap();
    assert!(!connection.submission_backlogged());
    assert!(stream.parity_ready(lifetime));
    assert_eq!(
        connection
            .native_datagram_observation()
            .unwrap()
            .datagram_send_queued_bytes,
        0
    );
    drop((stream, peer, connection));
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[test]
fn udp_repair_needs_recent_congestion_and_backlog_and_recovers_after_drain() {
    let pressure = RepairPressure::default();
    let mut path = quinn::PathStats::default();
    path.cwnd = 12000;
    path.current_mtu = 1200;
    path.rtt = Duration::from_millis(160);
    let left = Duration::from_millis(30);
    assert!(pressure.permits(18000, &path, left));
    assert!(!pressure.permits(0, &path, Duration::ZERO));
    path.congestion_events = 1;
    assert!(pressure.permits(18000, &path, left));
    path.congestion_events = 2;
    assert_eq!(pressure.denials.load(Ordering::Relaxed), 0);
    assert!(!pressure.permits(12000, &path, left));
    assert_eq!(pressure.denials.load(Ordering::Relaxed), 1);
    assert_eq!(pressure.max_denied_queue.load(Ordering::Relaxed), 12000);
    assert!(pressure.permits(12000, &path, path.rtt * 2));
    assert!(pressure.permits(23999, &path, path.rtt * 2));
    assert!(!pressure.permits(24000, &path, path.rtt * 2));
    path.rtt = Duration::ZERO;
    assert!(pressure.permits(24000, &path, left));
    path.rtt = Duration::from_millis(160);
    path.cwnd *= 2;
    // Less than one window, but still too slow to clear in 30 ms.
    assert!(pressure.permits(18000, &path, left));
    assert!(!pressure.permits(24000, &path, left));
    // 4,499 bytes at this rate drain in just under the remaining lifetime.
    assert!(pressure.permits(4499, &path, left));
    assert!(pressure.permits(24000, &path, left));
    path.congestion_events = 3;
    assert!(pressure.permits(24000, &path, left));
    path.congestion_events = 4;
    assert!(!pressure.permits(24000, &path, left));
    assert!(pressure.permits(23999, &path, left));
    assert!(!pressure.permits(24000, &path, left));
    assert!(pressure.permits(4499, &path, left));
    assert!(pressure.permits(24000, &path, left));
    path.cwnd = 1200;
    path.congestion_events = 6;
    assert!(!pressure.permits(1201, &path, left));
    assert!(pressure.permits(1200, &path, left));
    assert!(pressure.permits(1201, &path, left));
    assert!(pressure.permits(0, &path, left));
    assert!(pressure.permits(24000, &path, left));
    assert_eq!(pressure.denied(), (6, 24000));
}

#[test]
fn delayed_path_samples_cannot_revive_old_pressure_or_suppress_isolated_loss() {
    let pressure = RepairPressure::default();
    let mut path = quinn::PathStats::default();
    path.cwnd = 16000;
    path.current_mtu = 1200;
    path.rtt = Duration::from_millis(100);
    let left = Duration::from_millis(25);
    path.congestion_events = 5;
    let delayed = path;
    path.congestion_events = 8;
    assert!(pressure.permits(3999, &path, left));
    assert!(pressure.permits(0, &delayed, left));
    assert!(pressure.permits(64000, &delayed, left));
    path.congestion_events = 9;
    assert!(pressure.permits(64000, &path, left));
    assert_eq!(pressure.denied(), (0, 0));
    path.congestion_events = 10;
    assert!(pressure.permits(4000, &path, left));
    assert!(!pressure.permits(16000, &path, left));
    path.cwnd = 0;
    assert!(pressure.permits(64000, &path, left));
    assert_eq!(pressure.denied(), (1, 16000));
}

#[tokio::test]
async fn native_observations_explain_unknown_routes_and_preserve_valid_delivery() {
    let Loopback {
        connection,
        mut requests,
        stop,
        serving,
    } = loopback(crate::Carrier::H3).await;
    let mut stream = connection
        .open(
            "localhost",
            "/passgo",
            &"a".repeat(64),
            passgo_protocol::Protocol::Anchor,
        )
        .await
        .unwrap();
    let peer = requests.recv().await.unwrap().stream;
    stream.activate_datagrams();
    let frame = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "PACKET",
        vec![V::U(1), V::U(0), V::B(Bytes::from_static(b"valid"))],
    );
    let (conn, _) = peer.datagram.as_ref().unwrap();
    let mut unknown = h3_datagram::datagram::Datagram::new(
        h3::quic::StreamId::try_from(400u64).unwrap(),
        frame.encode().unwrap(),
    )
    .encode();
    conn.send_datagram_wait(unknown.copy_to_bytes(unknown.remaining()))
        .await
        .unwrap();
    peer.send_native(&frame).await.unwrap();
    let received = tokio::time::timeout(std::time::Duration::from_secs(2), stream.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(received.native);
    assert!(received.frame.fields == frame.fields);
    let observed = connection.native_datagram_observation().unwrap();
    assert_eq!(
        (
            observed.received_records,
            observed.matched_records,
            observed.unmatched_records,
            observed.malformed_records
        ),
        (2, 1, 1, 0)
    );
    assert!(observed.quic_datagram_frames >= 2);
    conn.send_datagram_wait(Bytes::from_static(b"\xff"))
        .await
        .unwrap();
    let crate::ClientInner::H3 { conn: client, .. } = &connection.inner else {
        unreachable!()
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), client.closed())
        .await
        .unwrap();
    assert_eq!(
        connection
            .native_datagram_observation()
            .unwrap()
            .malformed_records,
        1
    );
    drop((stream, peer));
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn h3_ready_control_and_native_records_take_turns_without_delaying_handshakes() {
    let Loopback {
        connection,
        mut requests,
        stop,
        serving,
    } = loopback(crate::Carrier::H3).await;
    let protocol = passgo_protocol::Protocol::Anchor;
    let mut stream = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let peer = requests.recv().await.unwrap().stream;
    stream.activate_datagrams();
    let packet = |id| {
        Frame::new(
            protocol,
            "PACKET",
            vec![V::U(1), V::U(id), V::B(Bytes::new())],
        )
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for i in 0..16 {
            peer.send_native(&packet(i)).await.unwrap();
            peer.send(&packet(i)).await.unwrap();
            // Ensure both receives are immediately ready. Network arrival
            // order alone must not determine the result of this test.
            while stream.rx.is_empty() || stream.native_rx.as_ref().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            let reliable = if i == 0 {
                stream.recv_control().await.unwrap()
            } else {
                stream.recv().await.unwrap()
            };
            assert!(!reliable.native);
            assert_eq!(reliable.frame.uint(1).unwrap(), i);
            if i == 0 {
                // Control-only reads leave the quarantined native record alone.
                assert!(stream.recv().await.unwrap().native);
                continue;
            }
            peer.send(&packet(i + 100)).await.unwrap();
            while stream.rx.is_empty() {
                tokio::task::yield_now().await;
            }
            let native = stream.recv().await.unwrap();
            assert!(native.native);
            assert_eq!(native.frame.uint(1).unwrap(), i);
            let next = stream.recv().await.unwrap();
            assert!(!next.native);
            assert_eq!(next.frame.uint(1).unwrap(), i + 100);
            // With no control ready, a native record proceeds immediately.
            peer.send_native(&packet(i + 100)).await.unwrap();
            assert!(stream.recv().await.unwrap().native);
        }
    })
    .await
    .unwrap();
    assert_eq!(
        stream
            .datagram_counters
            .queued_bytes
            .load(Ordering::Relaxed),
        0
    );
    drop((stream, peer));
    stop.cancel();
    serving.await.unwrap().unwrap();
}

async fn expiring_packet_stall(
    carrier: crate::Carrier,
    protocol: passgo_protocol::Protocol,
    aged: bool,
) {
    let Loopback {
        connection,
        mut requests,
        stop,
        serving,
    } = loopback(carrier).await;
    let stream = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let mut peer = requests.recv().await.unwrap().stream;
    let first = match protocol {
        passgo_protocol::Protocol::Anchor => Frame::new(
            protocol,
            "STATUS",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::B(vec![0; 32].into()),
            ],
        ),
        passgo_protocol::Protocol::Quota => Frame::new(protocol, "GRANT", vec![V::U(65536)]),
        passgo_protocol::Protocol::Folio
        | passgo_protocol::Protocol::Weave
        | passgo_protocol::Protocol::Mosaic => Frame::new(protocol, "COMMIT", vec![V::U(0)]),
    };
    stream.send(&first).await.unwrap();
    let fields = if protocol == passgo_protocol::Protocol::Anchor {
        vec![V::U(1), V::U(0), V::B(vec![19; 16000].into())]
    } else {
        vec![V::U(0), V::B(vec![19; 16000].into())]
    };
    let packet = Frame::new(protocol, "PACKET", fields).record().unwrap();
    // An expired complete packet is skipped without poisoning the request.
    assert!(
        !stream
            .send_expiring(
                packet.clone(),
                Some(tokio::time::Instant::now() - std::time::Duration::from_secs(1)),
            )
            .await
            .unwrap()
    );
    let mut complete = 0usize;
    let mut stalled = None;
    for _ in 0..256 {
        let deadline =
            aged.then(|| tokio::time::Instant::now() + std::time::Duration::from_secs(10));
        let mut sending = Box::pin(stream.send_expiring(packet.clone(), deadline));
        tokio::select! {
            result = &mut sending => { assert!(result.unwrap()); complete += 1; },
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => { stalled = Some(sending); break; },
        }
    }
    let sending = stalled.take().expect("the bounded peer window must stall");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(30)).await;
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), sending).await;
    assert!(
        matches!(result, Ok(Err(Error::Timeout))),
        "a started UDP record must complete or fail within the transport stall bound"
    );
    drop(stalled);
    tokio::time::resume();
    assert!(matches!(
        stream
            .send_expiring(
                packet,
                Some(tokio::time::Instant::now() - std::time::Duration::from_secs(1))
            )
            .await,
        Err(Error::Closed)
    ));
    assert_eq!(peer.recv().await.unwrap().frame.op, first.op);
    let mut delivered = 0;
    loop {
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), peer.recv())
            .await
            .expect("the reset request must finish");
        let Ok(event) = result else {
            break;
        };
        assert_eq!(event.frame.op, "PACKET");
        delivered += 1;
        assert!(
            delivered <= complete,
            "expired or partially written records must not be delivered"
        );
    }
    assert!(!connection.is_closed().await);
    let fresh = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let mut fresh_peer = requests.recv().await.unwrap().stream;
    fresh.send(&first).await.unwrap();
    assert_eq!(fresh_peer.recv().await.unwrap().frame.op, first.op);
    drop(fresh_peer);
    drop(fresh);
    stop.cancel();
    drop(peer);
    drop(stream);
    drop(connection);
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn expiring_udp_records_have_bounded_stalls_on_h2_for_all_protocols() {
    for protocol in passgo_protocol::Protocol::ALL {
        for aged in [false, true] {
            expiring_packet_stall(crate::Carrier::H2, protocol, aged).await;
        }
    }
}

#[tokio::test]
async fn expiring_udp_records_have_bounded_stalls_on_h3_for_all_protocols() {
    for protocol in passgo_protocol::Protocol::ALL {
        for aged in [false, true] {
            expiring_packet_stall(crate::Carrier::H3, protocol, aged).await;
        }
    }
}

#[tokio::test]
async fn duplex_cancellation_and_input_error_only_reset_the_inflight_request() {
    use passgo_protocol::Protocol;
    use std::time::Duration;
    async fn exercise(carrier: crate::Carrier) {
        let Loopback {
            connection,
            mut requests,
            stop,
            serving,
        } = loopback(carrier).await;
        let protocol = Protocol::Folio;
        let frame = Frame::new(protocol, "COMMIT", vec![V::U(0)]);
        let token = "a".repeat(64);
        let open = || connection.open("localhost", "/passgo", &token, protocol);
        let survivor = open().await.unwrap();
        let mut other = requests.recv().await.unwrap().stream;
        for reject in [false, true] {
            let mut stream = open().await.unwrap();
            let peer = requests.recv().await.unwrap().stream;
            stream.activate_datagrams();
            if reject {
                peer.send(&frame).await.unwrap();
                while stream.rx.is_empty() {
                    tokio::task::yield_now().await;
                }
                let result = stream
                    .send_encoded_duplex(frame.record().unwrap(), |f| {
                        assert_eq!(f.op, "COMMIT");
                        Err(Error::Capability)
                    })
                    .await;
                assert!(matches!(result, Err(Error::Capability)));
            } else {
                // On this single-thread runtime the writer cannot acknowledge
                // the record during its first poll. Cancel immediately after enqueue.
                tokio::task::yield_now().await;
                let tx = stream.tx.clone();
                tokio::select! { biased;
                    _ = stream.send_encoded_duplex(frame.record().unwrap(), |_| Ok::<_, Error>(true)) => panic!("unexpected completion"),
                    _ = std::future::ready(()) => assert!(tx.capacity() < tx.max_capacity()),
                }
            }
            stream.activate_datagrams();
            assert!(!stream.native_active.load(Ordering::Acquire));
            assert!(matches!(stream.recv().await, Err(Error::Closed)));
            assert!(matches!(stream.send(&frame).await, Err(Error::Closed)));
            assert!(matches!(stream.finish().await, Err(Error::Closed)));
            survivor.send(&frame).await.unwrap();
            assert_eq!(other.recv().await.unwrap().frame.op, "COMMIT");
            assert!(!connection.is_closed().await);
        }
        // On successful completion keep the trailing EOF for normal shutdown.
        let mut stream = open().await.unwrap();
        let peer = requests.recv().await.unwrap().stream;
        peer.send(&frame).await.unwrap();
        peer.finish().await.unwrap();
        while stream.rx.is_empty() {
            tokio::task::yield_now().await;
        }
        let mut seen = 0;
        stream
            .send_encoded_duplex(frame.record().unwrap(), |_| {
                seen += 1;
                Ok::<_, Error>(false)
            })
            .await
            .unwrap();
        assert_eq!(seen, 1);
        assert!(matches!(stream.recv_control().await, Err(Error::Eof)));
        stop.cancel();
        serving.await.unwrap().unwrap();
    }
    for carrier in [crate::Carrier::H2, crate::Carrier::H3] {
        tokio::time::timeout(Duration::from_secs(8), exercise(carrier))
            .await
            .unwrap_or_else(|_| panic!("bounded request shutdown: {carrier:?}"));
    }
}

#[tokio::test]
async fn a_stalled_record_resets_only_its_request_and_cannot_be_reused_or_deliver_a_partial_frame()
{
    let Loopback {
        connection,
        mut requests,
        stop,
        serving,
    } = loopback(crate::Carrier::H2).await;
    let mut stream = connection
        .open(
            "localhost",
            "/passgo",
            &"a".repeat(64),
            passgo_protocol::Protocol::Anchor,
        )
        .await
        .unwrap();
    let mut peer = requests.recv().await.unwrap().stream;
    let status = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "STATUS",
        vec![
            V::U(passgo_protocol::WIRE_VERSION),
            V::B(vec![0; 32].into()),
        ],
    );
    stream.send(&status).await.unwrap();
    let data = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "BYTES",
        vec![V::U(1), V::U(0), V::B(vec![1; 65500].into())],
    );
    stream.send(&data).await.unwrap();
    // Keep the stalled future alive while exhausting the bounded receive window.
    let mut complete = 1usize;
    let mut stalled = false;
    for _ in 0..32 {
        let sending = stream.send_encoded_duplex(data.record().unwrap(), |_| Ok::<_, Error>(true));
        tokio::pin!(sending);
        tokio::select! {
            result = &mut sending => { result.unwrap();complete+=1; },
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                tokio::time::pause();
                tokio::time::advance(SEND_TIMEOUT).await;
                assert!(matches!(sending.await, Err(Error::Timeout)));
                tokio::time::resume();
                stalled = true;
                break;
            },
        }
    }
    assert!(stalled, "bounded peer window must stall");
    assert!(matches!(stream.send(&status).await, Err(Error::Closed)));
    assert!(matches!(stream.recv().await, Err(Error::Closed)));
    assert_eq!(peer.recv().await.unwrap().frame.op, "STATUS");
    let mut delivered = 0;
    loop {
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), peer.recv())
            .await
            .unwrap();
        if result.is_err() {
            break;
        }
        delivered += 1;
        assert!(
            delivered <= complete,
            "the unfinished record is never delivered as a frame"
        );
    }
    assert!(
        !connection.is_closed().await,
        "other requests retain the shared connection"
    );
    stop.cancel();
    drop(peer);
    drop(stream);
    drop(connection);
    serving.await.unwrap().unwrap();
}
