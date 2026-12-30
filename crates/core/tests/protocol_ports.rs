#![allow(clippy::unwrap_used)]
mod support;

use passgo_control::Command;
use passgo_core::{
    client::{Client, FlowOptions},
    server::Capabilities,
};
use passgo_protocol::{Protocol, Target, session};
use passgo_transport::{Carrier, ClientConnection, Error as TransportError};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

async fn grouped_fixture() -> (support::Fixture, BTreeMap<Protocol, Vec<u16>>) {
    let mut reservations = Vec::new();
    let mut ports = Vec::new();
    for _ in 0..Protocol::ALL.len() + 1 {
        let pair = support::tcp_udp_pair().await;
        ports.push(pair.0.local_addr().unwrap().port());
        reservations.push(pair);
    }
    let groups = BTreeMap::from([
        (Protocol::Anchor, vec![ports[0], ports[1]]),
        (Protocol::Quota, vec![ports[2]]),
        (Protocol::Folio, vec![ports[3]]),
        (Protocol::Weave, vec![ports[4]]),
        (Protocol::Mosaic, vec![ports[5]]),
    ]);
    let configured_groups = groups.clone();
    let fixture = support::Fixture::configured(false, move |config| {
        config.listen = ports
            .into_iter()
            .map(|port| ([127, 0, 0, 1], port).into())
            .collect();
        config.protocol_ports = configured_groups;
        drop(reservations);
    })
    .await;
    (fixture, groups)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_protocol_uses_its_group_with_one_shared_client_per_carrier() {
    timeout(Duration::from_secs(30), async {
        let (fixture, groups) = grouped_fixture().await;
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = target.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            for _ in 0..Protocol::ALL.len() * 2 {
                let (mut socket, _) = target.accept().await.unwrap();
                let (mut read, mut write) = socket.split();
                tokio::io::copy(&mut read, &mut write).await.unwrap();
                write.shutdown().await.unwrap();
            }
        });
        for carrier in [Carrier::H2, Carrier::H3] {
            let mut config = fixture.config(Protocol::Anchor, carrier);
            config.protocols = Protocol::ALL.to_vec();
            // The common endpoint belongs to Mosaic. Every other protocol
            // must override it, including when a pooled carrier is alive.
            config.nodes[0].port = groups[&Protocol::Mosaic][0];
            config.nodes[0].ports = fixture
                .server
                .addresses
                .iter()
                .map(|address| address.port())
                .collect();
            config.nodes[0].protocol_ports = groups.clone();
            let token = fixture.token.clone();
            let client =
                Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
            for protocol in Protocol::ALL {
                let snapshot = client.snapshot();
                assert!(
                    client
                        .command(Command::Select {
                            expected_instance: snapshot.instance,
                            expected_generation: snapshot.generation,
                            protocol: format!("{protocol:?}"),
                            strategy: "manual".into(),
                        })
                        .await
                        .error
                        .is_none()
                );
                let tunnel = client
                    .open_tcp(
                        Target::new(address.ip().to_string(), address.port()).unwrap(),
                        FlowOptions::tcp(),
                    )
                    .await
                    .unwrap();
                let view = client.flow_view(tunnel.flow_id()).unwrap();
                assert!(groups[&protocol].contains(&view.node_port.unwrap()));
                let payload = format!("{protocol:?} over {carrier:?}").into_bytes();
                let (mut app, core) = tokio::io::duplex(4096);
                let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
                app.write_all(&payload).await.unwrap();
                app.shutdown().await.unwrap();
                let mut output = Vec::new();
                app.read_to_end(&mut output).await.unwrap();
                assert_eq!(output, payload);
                forward.await.unwrap().unwrap();
            }
            assert_eq!(client.snapshot().resources.flows_used, 0);
        }
        echo.await.unwrap();
        fixture.server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capabilities_and_open_authorization_follow_the_actual_listener_port() {
    timeout(Duration::from_secs(30), async {
        let (fixture, groups) = grouped_fixture().await;
        let ca = std::fs::read(&fixture.ca).unwrap();
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = target.local_addr().unwrap();
        let destination = Target::new(address.ip().to_string(), address.port()).unwrap();
        for carrier in [Carrier::H2, Carrier::H3] {
            for &listener in &fixture.server.addresses {
                let connection =
                    ClientConnection::connect(listener, "localhost", Some(&ca), carrier)
                        .await
                        .unwrap();
                let capabilities: Capabilities = serde_json::from_slice(
                    &connection
                        .capabilities("localhost", &fixture.token)
                        .await
                        .unwrap(),
                )
                .unwrap();
                let expected: Vec<_> = Protocol::ALL
                    .into_iter()
                    .filter(|protocol| groups[protocol].contains(&listener.port()))
                    .collect();
                assert_eq!(capabilities.protocols, expected);
                assert_eq!(
                    capabilities.anchor_attach,
                    expected.contains(&Protocol::Anchor)
                );
                assert_eq!(
                    capabilities.folio_repair,
                    expected.contains(&Protocol::Folio)
                );
                assert!(capabilities.resources.is_some());
                for protocol in Protocol::ALL {
                    if expected.contains(&protocol) {
                        continue;
                    }
                    // A forged HTTP authority naming the protocol's real port
                    // cannot change which listener accepted this connection.
                    let authority = format!("localhost:{}", groups[&protocol][0]);
                    let mut stream = connection
                        .open(&authority, "/passgo", &fixture.token, protocol)
                        .await
                        .unwrap();
                    let opening =
                        session::open_frame(protocol, &destination, &session::Offer::tcp(), 1000);
                    let _ = stream.send(&opening).await;
                    let rejection = stream.recv().await.unwrap();
                    assert!(!rejection.native);
                    assert_eq!(rejection.frame.protocol, protocol);
                    assert_eq!(rejection.frame.op, protocol.error_op());
                    assert_eq!(rejection.frame.text(0).unwrap(), "CAPABILITY");
                    stream.finish().await.unwrap();
                    assert!(matches!(stream.recv().await, Err(TransportError::Eof)));
                }
                // Authorization must reject a wrong port before reading an
                // OPEN, while leaving time for the peer to consume the error.
                let protocol = Protocol::ALL
                    .into_iter()
                    .find(|protocol| !expected.contains(protocol))
                    .unwrap();
                let mut stream = connection
                    .open("localhost", "/passgo", &fixture.token, protocol)
                    .await
                    .unwrap();
                let rejection = stream.recv().await.unwrap();
                assert!(!rejection.native);
                assert_eq!(rejection.frame.protocol, protocol);
                assert_eq!(rejection.frame.op, protocol.error_op());
                assert_eq!(rejection.frame.text(0).unwrap(), "CAPABILITY");
                stream.finish().await.unwrap();
                assert!(matches!(stream.recv().await, Err(TransportError::Eof)));
            }
        }
        assert!(
            timeout(Duration::from_millis(100), target.accept())
                .await
                .is_err()
        );
        fixture.server.shutdown().await;
    })
    .await
    .unwrap();
}
