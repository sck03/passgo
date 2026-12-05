#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::Command;
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test]
async fn all_protocols_keep_live_tcp_across_network_change_and_account_only_application_bytes() {
    let f = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (mut r, mut w) = socket.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
            let client = f.client(protocol, carrier);
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let (mut app, io) = tokio::io::duplex(1024);
            let flow = tokio::spawn(tunnel.forward_io(Box::new(io)));
            app.write_all(b"before").await.unwrap();
            let mut bytes = [0; 6];
            app.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"before");
            assert!(
                client
                    .command(Command::NetworkChanged {
                        expected_instance: client.snapshot().instance,
                        expected_generation: 1
                    })
                    .await
                    .error
                    .is_none()
            );
            app.write_all(b"after!").await.unwrap();
            app.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"after!");
            let snapshot = client.snapshot();
            assert_eq!(snapshot.application_upload_bytes, 12);
            assert_eq!(snapshot.application_download_bytes, 12);
            assert_eq!(snapshot.flows[0].network_generation, 1);
            assert_eq!(snapshot.network_generation, 2);
            let id = snapshot.flows[0].id;
            client.network_changed().await.unwrap();
            let notified = client.snapshot();
            assert_eq!((notified.generation, notified.network_generation), (2, 3));
            assert_eq!(notified.flows[0].id, id);
            app.write_all(b"stable").await.unwrap();
            app.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"stable");
            assert!(
                client
                    .command(Command::CloseFlow {
                        expected_instance: client.snapshot().instance,
                        expected_generation: 2,
                        flow_id: id
                    })
                    .await
                    .error
                    .is_none()
            );
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(2), flow)
                    .await
                    .unwrap()
                    .unwrap(),
                Err(Error::Cancelled)
            ));
            assert!(client.snapshot().flows.is_empty());
            let encoded = serde_json::to_string(&client.snapshot()).unwrap();
            assert!(!encoded.contains(&f.token));
            assert!(!encoded.contains(&address.to_string()));
            peer.abort();
        }
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn udp_control_cancellation_releases_every_protocols_task_and_queue() {
    let f = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let client = f.client(protocol, Carrier::H3);
        let mut tunnel = client
            .open_udp(
                Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                FlowOptions::udp(true),
            )
            .await
            .unwrap();
        tunnel
            .send(bytes::Bytes::from_static(b"packet"))
            .await
            .unwrap();
        let mut buffer = [0; 64];
        let (n, peer) = socket.recv_from(&mut buffer).await.unwrap();
        socket.send_to(&buffer[..n], peer).await.unwrap();
        assert_eq!(tunnel.recv().await.unwrap().as_ref(), b"packet");
        let s = client.snapshot();
        assert_eq!(s.application_upload_bytes, 6);
        assert_eq!(s.application_download_bytes, 6);
        assert!(
            client
                .command(Command::CloseFlow {
                    expected_instance: client.snapshot().instance,
                    expected_generation: s.generation,
                    flow_id: s.flows[0].id
                })
                .await
                .error
                .is_none()
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(2), tunnel.recv())
                .await
                .unwrap()
                .is_err()
        );
        tunnel.close().await;
        assert!(client.snapshot().flows.is_empty());
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn route_requirements_select_before_open_and_incompatible_locks_do_not_dial() {
    let f = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    for (field, expected) in [("resumable", Protocol::Anchor), ("repair", Protocol::Folio)] {
        let mut config = f.config(Protocol::Quota, Carrier::H3);
        config.protocols = vec![Protocol::Quota, Protocol::Folio, Protocol::Anchor];
        config.protocol_strategy = passgo_core::config::Strategy::Fallback;
        config.rules.push(
            toml::from_str(&format!(
                "name='required'\naction='proxy'\n[requirements]\n{field}=true\nclass='bulk'\n"
            ))
            .unwrap(),
        );
        let token = f.token.clone();
        let client =
            Client::with_credentials(config.clone(), Arc::new(move |_| Some(token.clone())))
                .unwrap();
        let flow = client
            .open_tcp(
                Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await
            .unwrap();
        let _socket = listener.accept().await.unwrap();
        assert_eq!(client.snapshot().flows[0].protocol, format!("{expected:?}"));
        drop(flow);
        config.protocol_strategy = passgo_core::config::Strategy::Manual;
        let token = f.token.clone();
        let locked =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        assert!(
            locked
                .open_tcp(
                    Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                    FlowOptions::tcp()
                )
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn route_pins_intersect_manual_locks_and_enabled_protocols_before_dial() {
    use passgo_core::config::Strategy;
    let f = support::Fixture::new(false).await;
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = peer.local_addr().unwrap();
    for (pin, strategy, enabled) in [
        ("node='other'", Strategy::Manual, vec![Protocol::Anchor]),
        (
            "protocol='folio'",
            Strategy::Manual,
            vec![Protocol::Anchor, Protocol::Folio],
        ),
        (
            "protocol='folio'",
            Strategy::Fallback,
            vec![Protocol::Anchor],
        ),
    ] {
        let mut config = f.config(Protocol::Anchor, Carrier::H2);
        let mut other = config.nodes[0].clone();
        other.name = "other".into();
        config.nodes.push(other);
        config.protocols = enabled;
        config.protocol_strategy = strategy;
        config
            .rules
            .push(toml::from_str(&format!("name='pin'\naction='proxy'\n{pin}")).unwrap());
        let token = f.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let result = client
            .open_tcp(
                Target::new("127.0.0.1", address.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await;
        assert!(matches!(
            result,
            Err(Error::Protocol(passgo_protocol::Error::ModeUnavailable))
        ));
        assert!(client.snapshot().flows.is_empty());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), peer.accept())
            .await
            .is_err()
    );
    f.server.shutdown().await;
}
