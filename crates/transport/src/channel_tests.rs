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

async fn expiring_packet_stall(
    carrier: crate::Carrier,
    protocol: passgo_protocol::Protocol,
    aged: bool,
) {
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
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = crate::Gateway {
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
    let stream = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let mut peer = requests.recv().await.unwrap().stream;
    let first = match protocol {
        passgo_protocol::Protocol::Anchor => {
            Frame::new(protocol, "STATUS", vec![V::U(1), V::B(vec![0; 32].into())])
        }
        passgo_protocol::Protocol::Quota => Frame::new(protocol, "GRANT", vec![V::U(65536)]),
        passgo_protocol::Protocol::Folio => Frame::new(protocol, "COMMIT", vec![V::U(0)]),
    };
    stream.send(&first).await.unwrap();
    let fields = if protocol == passgo_protocol::Protocol::Anchor {
        vec![V::U(1), V::U(0), V::B(vec![19; 16000].into())]
    } else {
        vec![V::U(0), V::B(vec![19; 16000].into())]
    };
    let packet = Frame::new(protocol, "PACKET", fields).record().unwrap();
    // An expired complete packet is skipped without poisoning the request.
    stream
        .send_expiring(
            packet.clone(),
            Some(tokio::time::Instant::now() - std::time::Duration::from_secs(1)),
        )
        .await
        .unwrap();
    let mut complete = 0usize;
    let mut stalled = None;
    for _ in 0..256 {
        let deadline =
            aged.then(|| tokio::time::Instant::now() + std::time::Duration::from_secs(10));
        let mut sending = Box::pin(stream.send_expiring(packet.clone(), deadline));
        tokio::select! {
            result = &mut sending => { result.unwrap(); complete += 1; },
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
    for protocol in [
        passgo_protocol::Protocol::Anchor,
        passgo_protocol::Protocol::Quota,
        passgo_protocol::Protocol::Folio,
    ] {
        for aged in [false, true] {
            expiring_packet_stall(crate::Carrier::H2, protocol, aged).await;
        }
    }
}

#[tokio::test]
async fn expiring_udp_records_have_bounded_stalls_on_h3_for_all_protocols() {
    for protocol in [
        passgo_protocol::Protocol::Anchor,
        passgo_protocol::Protocol::Quota,
        passgo_protocol::Protocol::Folio,
    ] {
        for aged in [false, true] {
            expiring_packet_stall(crate::Carrier::H3, protocol, aged).await;
        }
    }
}

#[tokio::test]
async fn a_stalled_record_resets_only_its_request_and_cannot_be_reused_or_deliver_a_partial_frame()
{
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = crate::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h2",
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = crate::Gateway {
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
    let serving = tokio::spawn(crate::serve_h2(listener, tls, gateway, stop.clone()));
    let connection = crate::ClientConnection::connect(
        address,
        "localhost",
        Some(cert.cert.pem().as_bytes()),
        crate::Carrier::H2,
    )
    .await
    .unwrap();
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
        vec![V::U(1), V::B(vec![0; 32].into())],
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
    let mut stalled = None;
    for _ in 0..32 {
        let mut sending = Box::pin(stream.send(&data));
        tokio::select! {
            result = &mut sending => { result.unwrap();complete+=1; },
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => { stalled=Some(sending);break; },
        }
    }
    let sending = stalled.take().expect("bounded peer window must stall");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(30)).await;
    assert!(matches!(sending.await, Err(Error::Timeout)));
    drop(stalled);
    assert!(matches!(stream.send(&status).await, Err(Error::Closed)));
    assert!(matches!(stream.recv().await, Err(Error::Closed)));
    tokio::time::resume();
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
