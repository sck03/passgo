#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::config::Device;
use passgo_protocol::{
    Protocol, Target,
    wire::{self, Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection, Stream};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::net::TcpListener;

async fn receive(stream: &mut Stream) -> Frame {
    tokio::time::timeout(Duration::from_secs(3), stream.recv())
        .await
        .unwrap()
        .unwrap()
        .frame
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_business_capacity_preserves_control_admission_and_revocation_reclaims_slots() {
    let f = support::Fixture::configured(false, |config| {
        config.resources.flows = 64;
        config.resources.queue_ms = 0;
    })
    .await;
    let ca = std::fs::read(&f.ca).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let target = Target::new(address.ip().to_string(), address.port()).unwrap();
    let mut config = f.server_config.clone();
    let mut tokens = vec![f.token.clone()];
    for i in 1..8 {
        let raw = rand::random::<[u8; 32]>();
        tokens.push(hex::encode(raw));
        config.devices.push(Device {
            id: format!("capacity-{i}"),
            token_sha256: hex::encode(Sha256::digest(raw)),
        });
    }
    f.server.server.reload(config.clone()).unwrap();
    let mut connections = Vec::new();
    let mut streams = Vec::new();
    let mut peers = Vec::new();
    let mut lease = None;
    for (i, token) in tokens.iter().enumerate() {
        let carrier = if i % 2 == 0 { Carrier::H2 } else { Carrier::H3 };
        let connection =
            ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
                .await
                .unwrap();
        for _ in 0..8 {
            let mut stream = connection
                .open("localhost", "/passgo", token, Protocol::Anchor)
                .await
                .unwrap();
            stream
                .send(&Frame::new(
                    Protocol::Anchor,
                    "OPEN",
                    vec![
                        V::U(passgo_protocol::WIRE_VERSION),
                        wire::encode_target(&target),
                        V::from("tcp"),
                        wire::list(&["stream"]),
                        wire::limits(0, 65536),
                    ],
                ))
                .await
                .unwrap();
            let ok = receive(&mut stream).await;
            assert_eq!(ok.op, "OK");
            if lease.is_none() {
                lease = Some(ok.data(1).unwrap());
            }
            peers.push(listener.accept().await.unwrap().0);
            streams.push(stream);
        }
        connections.push(connection);
    }
    // All 64 business permits are held. A read-only control request needs its own admission.
    for i in [0, 1] {
        let mut status = connections[i]
            .open("localhost", "/passgo", &tokens[0], Protocol::Anchor)
            .await
            .unwrap();
        status
            .send(&Frame::new(
                Protocol::Anchor,
                "STATUS",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::B(lease.clone().unwrap()),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(receive(&mut status).await.op, "STATE");
    }
    let mut attached = connections[1]
        .open("localhost", "/passgo", &tokens[0], Protocol::Anchor)
        .await
        .unwrap();
    attached
        .send(&Frame::new(
            Protocol::Anchor,
            "ATTACH",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::B(lease.unwrap()),
                V::U(1),
                V::B(vec![3; 16].into()),
                V::U(0),
                V::Null,
                wire::list(&["stream"]),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(receive(&mut attached).await.op, "ATTACHED");
    assert!(
        tokio::time::timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err()
    );
    // Revocation releases live and detached sockets as well as admission permits.
    config.devices.clear();
    f.server.server.reload(config).unwrap();
    use tokio::io::AsyncReadExt;
    for mut peer in peers {
        let mut byte = [0];
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), peer.read(&mut byte))
                .await
                .unwrap(),
            Ok(0) | Err(_)
        ));
    }
    f.server.server.reload(f.server_config.clone()).unwrap();
    let client = f.client(Protocol::Quota, Carrier::H2);
    let tunnel = client
        .open_tcp(target, passgo_core::client::FlowOptions::tcp())
        .await
        .unwrap();
    let _peer = listener.accept().await.unwrap();
    drop(tunnel);
    drop(streams);
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_limit_is_terminal_and_never_marks_the_node_unhealthy() {
    use passgo_core::{Error, client::FlowOptions};
    let f = support::Fixture::configured(false, |config| {
        config.resources.device_flows = Some(8);
        config.resources.queue_ms = 0;
    })
    .await;
    let client = f.client(Protocol::Quota, Carrier::H2);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let mut tunnels = Vec::new();
    let mut peers = Vec::new();
    for _ in 0..8 {
        tunnels.push(
            client
                .open_tcp(target.clone(), FlowOptions::tcp())
                .await
                .unwrap(),
        );
        peers.push(listener.accept().await.unwrap().0);
    }
    for _ in 0..3 {
        assert!(matches!(
            client.open_tcp(target.clone(), FlowOptions::tcp()).await,
            Err(Error::Protocol(passgo_protocol::Error::DeviceLimit))
        ));
    }
    let snapshot = client.snapshot();
    assert_eq!(snapshot.resources.flows_limit, 0);
    assert_eq!(snapshot.resources.flows_used, 8);
    assert_eq!(snapshot.flows.len(), 8);
    assert!(
        snapshot
            .events
            .iter()
            .any(|e| e.reason.starts_with("OPEN_DEVICE_LIMIT "))
    );
    assert!(
        snapshot
            .cooldowns
            .iter()
            .all(|c| c.cooling_scopes == 0 && c.awaiting_confirmation_scopes == 0)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err()
    );
    drop(tunnels);
    drop(peers);
    f.server.shutdown().await;
}
