#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_protocol::{
    Protocol, Target,
    wire::{self, Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection, Stream};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
fn frame(op: &str, fields: Vec<V>) -> Frame {
    Frame::new(Protocol::Anchor, op, fields)
}
async fn recv(s: &mut Stream) -> Frame {
    tokio::time::timeout(Duration::from_secs(3), s.recv())
        .await
        .unwrap()
        .unwrap()
        .frame
}
async fn open(c: &Arc<ClientConnection>, token: &str) -> Stream {
    c.open("localhost", "/passgo", token, Protocol::Anchor)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn detached_leases_expire_and_release_the_original_sockets() {
    let f = support::Fixture::new(false).await;
    let ca = std::fs::read(&f.ca).unwrap();
    let mut pending = Vec::new();
    for carrier in [Carrier::H2, Carrier::H3] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connection =
            ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
                .await
                .unwrap();
        let mut stream = open(&connection, &f.token).await;
        stream
            .send(&frame(
                "OPEN",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
                    V::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        let lease = recv(&mut stream).await.data(1).unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        drop(stream);
        pending.push((connection, lease, peer, listener));
    }
    for (connection, lease, mut peer, listener) in pending {
        let mut byte = [0];
        let closed = tokio::time::timeout(Duration::from_secs(20), peer.read(&mut byte))
            .await
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)));
        let mut status = open(&connection, &f.token).await;
        status
            .send(&frame(
                "STATUS",
                vec![V::U(passgo_protocol::WIRE_VERSION), V::B(lease)],
            ))
            .await
            .unwrap();
        assert_eq!(recv(&mut status).await.text(0).unwrap(), "EXPIRED");
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    }
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarted_server_cannot_restore_an_old_lease_or_redial_its_target() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let ca = std::fs::read(&f.ca).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connection =
            ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
                .await
                .unwrap();
        let mut stream = open(&connection, &f.token).await;
        stream
            .send(&frame(
                "OPEN",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
                    V::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        let lease = recv(&mut stream).await.data(1).unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut config = f.server_config;
        config.listen = f.server.addresses.clone();
        let instance = f.server.server.capabilities().instance;
        f.server.shutdown().await;
        drop(stream);
        drop(connection);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let server = loop {
            match passgo_core::server::Server::start(config.clone()).await {
                Ok(server) => break server,
                Err(passgo_core::Error::Transport(passgo_transport::Error::Io(error)))
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("restart {carrier:?}: {error:?}"),
            }
        };
        assert_ne!(server.server.capabilities().instance, instance);
        let new = ClientConnection::connect(server.addresses[0], "localhost", Some(&ca), carrier)
            .await
            .unwrap();
        let mut attached = open(&new, &f.token).await;
        attached
            .send(&frame(
                "ATTACH",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::B(lease),
                    V::U(1),
                    V::B(vec![5; 16].into()),
                    V::U(0),
                    V::Null,
                    wire::list(&["stream"]),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(recv(&mut attached).await.text(0).unwrap(), "EXPIRED");
        let mut byte = [0];
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), peer.read(&mut byte))
                .await
                .unwrap(),
            Ok(0) | Err(_)
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
        server.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn final_ack_loss_keeps_completed_lease_until_peer_confirms_http_end() {
    let f = support::Fixture::new(false).await;
    let ca = std::fs::read(&f.ca).unwrap();
    for (before, after) in [(Carrier::H2, Carrier::H3), (Carrier::H3, Carrier::H2)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let old = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), before)
            .await
            .unwrap();
        let mut stream = open(&old, &f.token).await;
        stream
            .send(&frame(
                "OPEN",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
                    V::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        let lease = recv(&mut stream).await.data(1).unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        peer.shutdown().await.unwrap();
        assert_eq!(recv(&mut stream).await.op, "FIN");
        stream
            .send(&frame("FIN_ACK", vec![V::U(1), V::U(0)]))
            .await
            .unwrap();
        stream
            .send(&frame(
                "BYTES",
                vec![V::U(1), V::U(0), V::B(Bytes::from_static(b"final"))],
            ))
            .await
            .unwrap();
        stream
            .send(&frame("FIN", vec![V::U(1), V::U(5)]))
            .await
            .unwrap();
        let mut received = Vec::new();
        peer.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"final");
        // Deliberately lose the last acknowledgement at the application boundary.
        while recv(&mut stream).await.op != "FIN_ACK" {}
        drop(stream);
        drop(old);
        let next = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), after)
            .await
            .unwrap();
        let mut resumed = open(&next, &f.token).await;
        resumed
            .send(&frame(
                "ATTACH",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::B(lease),
                    V::U(1),
                    V::B(vec![9; 16].into()),
                    V::U(0),
                    V::U(0),
                    wire::list(&["stream"]),
                ],
            ))
            .await
            .unwrap();
        let attached = recv(&mut resumed).await;
        assert_eq!(
            attached.op,
            "ATTACHED",
            "{before:?}->{after:?}: {:?}",
            attached.text(0)
        );
        assert_eq!(attached.uint(2).unwrap(), 5);
        assert_eq!(attached.get(3).unwrap().opt_u().unwrap(), Some(5));
        resumed.finish().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err()
        );
    }
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_commit_and_fin_ack_resume_across_carriers_without_a_second_target() {
    let f = support::Fixture::new(false).await;
    let ca = std::fs::read(&f.ca).unwrap();
    for (before, after) in [(Carrier::H2, Carrier::H3), (Carrier::H3, Carrier::H2)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let old = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), before)
            .await
            .unwrap();
        let mut stream = open(&old, &f.token).await;
        stream
            .send(&frame(
                "OPEN",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
                    V::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        let ok = recv(&mut stream).await;
        let lease = ok.data(1).unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        stream
            .send(&frame(
                "BYTES",
                vec![V::U(1), V::U(0), V::B(Bytes::from_static(b"once"))],
            ))
            .await
            .unwrap();
        stream
            .send(&frame("FIN", vec![V::U(1), V::U(4)]))
            .await
            .unwrap();
        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), peer.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, b"once");
        // Deliberately lose both acknowledgements at the application boundary.
        drop(stream);
        drop(old);
        let next = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), after)
            .await
            .unwrap();
        let mut resumed = open(&next, &f.token).await;
        resumed
            .send(&frame(
                "ATTACH",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::B(lease),
                    V::U(1),
                    V::B(vec![1; 16].into()),
                    V::U(0),
                    V::Null,
                    wire::list(&["stream"]),
                ],
            ))
            .await
            .unwrap();
        let attached = recv(&mut resumed).await;
        assert_eq!(attached.op, "ATTACHED");
        assert_eq!(attached.uint(2).unwrap(), 4);
        assert_eq!(attached.get(3).unwrap().opt_u().unwrap(), Some(4));
        let epoch = attached.uint(1).unwrap();
        // A duplicate committed prefix/FIN must not write after the target EOF.
        resumed
            .send(&frame(
                "BYTES",
                vec![V::U(epoch), V::U(0), V::B(Bytes::from_static(b"once"))],
            ))
            .await
            .unwrap();
        resumed
            .send(&frame("FIN", vec![V::U(epoch), V::U(4)]))
            .await
            .unwrap();
        peer.write_all(b"reply").await.unwrap();
        peer.shutdown().await.unwrap();
        let mut reply = Vec::new();
        let mut acked = false;
        let mut finished = false;
        while !acked || !finished {
            let response = recv(&mut resumed).await;
            match response.op.as_str() {
                "COMMIT" => {}
                "FIN_ACK" => {
                    assert_eq!(response.uint(1).unwrap(), 4);
                    acked = true;
                }
                "BYTES" => {
                    assert_eq!(response.uint(1).unwrap(), reply.len() as u64);
                    reply.extend_from_slice(&response.data(2).unwrap());
                    resumed
                        .send(&frame(
                            "COMMIT",
                            vec![V::U(epoch), V::U(reply.len() as u64), V::Bool(false)],
                        ))
                        .await
                        .unwrap();
                }
                "FIN" => {
                    assert_eq!(response.uint(1).unwrap(), reply.len() as u64);
                    resumed
                        .send(&frame(
                            "FIN_ACK",
                            vec![V::U(epoch), V::U(reply.len() as u64)],
                        ))
                        .await
                        .unwrap();
                    finished = true;
                }
                _ => panic!("unexpected {}", response.op),
            }
        }
        assert_eq!(reply, b"reply");
        resumed.finish().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn udp_attach_keeps_socket_and_cannot_widen_previously_narrowed_modes() {
    let f = support::Fixture::new(false).await;
    let target = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let ca = std::fs::read(&f.ca).unwrap();
    let c = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), Carrier::H3)
        .await
        .unwrap();
    let mut original = open(&c, &f.token).await;
    original
        .send(&frame(
            "OPEN",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                wire::encode_target(
                    &Target::new(address.ip().to_string(), address.port()).unwrap(),
                ),
                V::from("udp"),
                wire::list(&["native-dgram", "stream-dgram"]),
                wire::limits(1000, 65536),
            ],
        ))
        .await
        .unwrap();
    let ok = recv(&mut original).await;
    let lease = ok.data(1).unwrap();
    original.activate_datagrams();
    original
        .send_native(&frame(
            "PACKET",
            vec![V::U(1), V::U(0), V::B(Bytes::from_static(b"before"))],
        ))
        .await
        .unwrap();
    let mut bytes = [0; 32];
    let (_, source) = tokio::time::timeout(Duration::from_secs(2), target.recv_from(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let request = |epoch, modes| {
        frame(
            "ATTACH",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::B(lease.clone()),
                V::U(epoch),
                V::B(Bytes::copy_from_slice(&rand::random::<[u8; 16]>())),
                V::U(0),
                V::Null,
                wire::list(modes),
            ],
        )
    };
    let mut narrowed = open(&c, &f.token).await;
    narrowed.send(&request(1, &["stream-dgram"])).await.unwrap();
    assert_eq!(recv(&mut narrowed).await.op, "ATTACHED");
    narrowed
        .send(&frame(
            "PACKET",
            vec![V::U(2), V::U(0), V::B(Bytes::from_static(b"after"))],
        ))
        .await
        .unwrap();
    let (n, resumed_source) =
        tokio::time::timeout(Duration::from_secs(2), target.recv_from(&mut bytes))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(source, resumed_source);
    assert_eq!(&bytes[..n], b"after");
    let mut widening = open(&c, &f.token).await;
    widening
        .send(&request(2, &["native-dgram", "stream-dgram"]))
        .await
        .unwrap();
    let error = recv(&mut widening).await;
    assert_eq!(error.op, "ERROR");
    assert_eq!(error.text(0).unwrap(), "MODE_UNAVAILABLE");
    narrowed
        .send(&frame(
            "PACKET",
            vec![V::U(2), V::U(1), V::B(Bytes::from_static(b"still owned"))],
        ))
        .await
        .unwrap();
    let (n, after_rejection) =
        tokio::time::timeout(Duration::from_secs(2), target.recv_from(&mut bytes))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(source, after_rejection);
    assert_eq!(&bytes[..n], b"still owned");
    f.server.shutdown().await;
}

#[tokio::test]
async fn revoking_last_device_closes_detached_lease_without_waiting_for_expiry() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ca = std::fs::read(&f.ca).unwrap();
        let c = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
            .await
            .unwrap();
        let mut stream = open(&c, &f.token).await;
        stream
            .send(&frame(
                "OPEN",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
                    V::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        let ok = recv(&mut stream).await;
        let lease = ok.data(1).unwrap();
        let (mut target, _) = listener.accept().await.unwrap();
        drop(stream);
        let mut detached = false;
        for _ in 0..20 {
            let mut status = open(&c, &f.token).await;
            status
                .send(&frame(
                    "STATUS",
                    vec![V::U(passgo_protocol::WIRE_VERSION), V::B(lease.clone())],
                ))
                .await
                .unwrap();
            let response = recv(&mut status).await;
            if response.text(2).unwrap() == "detached" {
                detached = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(detached, "test must exercise a detached lease");
        let mut config = f.server_config.clone();
        config.devices.clear();
        f.server.server.reload(config).unwrap();
        let mut byte = [0];
        let closed = tokio::time::timeout(Duration::from_secs(1), target.read(&mut byte))
            .await
            .unwrap();
        assert!(
            matches!(closed, Ok(0) | Err(_)),
            "revoked target must close"
        );
        assert!(c.capabilities("localhost", &f.token).await.is_err());
        f.server.shutdown().await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_attach_keeps_original_socket_and_replays_only_uncommitted_bytes() {
    let f = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (mut r, mut w) = socket.split();
        tokio::io::copy(&mut r, &mut w).await.unwrap();
        w.shutdown().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    });
    let ca = std::fs::read(&f.ca).unwrap();
    let c = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), Carrier::H2)
        .await
        .unwrap();
    let mut s = open(&c, &f.token).await;
    s.send(&frame(
        "OPEN",
        vec![
            V::U(passgo_protocol::WIRE_VERSION),
            wire::encode_target(&Target::new(addr.ip().to_string(), addr.port()).unwrap()),
            V::from("tcp"),
            wire::list(&["stream"]),
            wire::limits(0, 65536),
        ],
    ))
    .await
    .unwrap();
    let ok = recv(&mut s).await;
    assert_eq!(ok.op, "OK");
    let lease = ok.data(1).unwrap();
    let epoch = ok.uint(2).unwrap();
    s.send(&frame(
        "BYTES",
        vec![V::U(epoch), V::U(0), V::B(Bytes::from_static(b"first"))],
    ))
    .await
    .unwrap();
    let mut committed = false;
    let mut echoed = false;
    while !committed || !echoed {
        let next = recv(&mut s).await;
        match next.op.as_str() {
            "COMMIT" => committed = next.uint(1).unwrap() == 5,
            "BYTES" => {
                assert_eq!(next.data(2).unwrap(), b"first"[..]);
                echoed = true;
            }
            _ => panic!("unexpected frame"),
        }
    }
    drop(s);
    let mut one = open(&c, &f.token).await;
    let mut two = open(&c, &f.token).await;
    for (s, id) in [(&mut one, 1u8), (&mut two, 2u8)] {
        s.send(&frame(
            "ATTACH",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::B(lease.clone()),
                V::U(epoch),
                V::B(vec![id; 16].into()),
                V::U(5),
                V::Null,
                wire::list(&["stream"]),
            ],
        ))
        .await
        .unwrap();
    }
    let a = recv(&mut one).await;
    let b = recv(&mut two).await;
    let (mut active, response) = if a.op == "ATTACHED" {
        assert_eq!(b.op, "ERROR");
        (one, a)
    } else {
        assert_eq!(a.op, "ERROR");
        assert_eq!(b.op, "ATTACHED");
        (two, b)
    };
    let epoch = response.uint(1).unwrap();
    assert_eq!(response.uint(2).unwrap(), 5);
    // Deliberately include an already committed prefix. The target must see it once.
    active
        .send(&frame(
            "BYTES",
            vec![
                V::U(epoch),
                V::U(0),
                V::B(Bytes::from_static(b"firstsecond")),
            ],
        ))
        .await
        .unwrap();
    active
        .send(&frame("FIN", vec![V::U(epoch), V::U(11)]))
        .await
        .unwrap();
    let mut delivered = Vec::new();
    let mut acked = false;
    let mut fin = false;
    while !acked || !fin {
        let next = recv(&mut active).await;
        match next.op.as_str() {
            "BYTES" => {
                delivered.extend_from_slice(&next.data(2).unwrap());
                active
                    .send(&frame(
                        "COMMIT",
                        vec![
                            V::U(epoch),
                            V::U(5 + delivered.len() as u64),
                            V::Bool(false),
                        ],
                    ))
                    .await
                    .unwrap();
            }
            "FIN" => {
                fin = true;
                active
                    .send(&frame(
                        "FIN_ACK",
                        vec![V::U(epoch), V::U(next.uint(1).unwrap())],
                    ))
                    .await
                    .unwrap();
            }
            "FIN_ACK" => acked = true,
            "COMMIT" => {}
            _ => panic!("unexpected frame"),
        }
    }
    assert_eq!(delivered, b"second");
    echo.await.unwrap();
    f.server.shutdown().await;
}
