#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_control::Command;
use passgo_core::{Error, client::FlowOptions};
use passgo_protocol::{Error as Reject, Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_client_six_live_flows_share_budget_and_survive_protocol_reload() {
    let fixture = support::Fixture::new(false).await;
    let instance = fixture.server.server.capabilities().instance;
    for carrier in [Carrier::H2, Carrier::H3] {
        let client = fixture.client(Protocol::Anchor, carrier);
        let original_budget = client.budget.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = |a: std::net::SocketAddr| Target::new(a.ip().to_string(), a.port()).unwrap();
        let tcp_target = target(listener.local_addr().unwrap());
        let udp_target = target(udp_peer.local_addr().unwrap());
        let mut streams = Vec::new();
        let mut packets = Vec::new();
        for protocol in Protocol::ALL {
            let response = client
                .command(Command::Select {
                    expected_instance: client.snapshot().instance,
                    expected_generation: client.snapshot().generation,
                    protocol: format!("{protocol:?}"),
                    strategy: "manual".into(),
                })
                .await;
            assert!(response.error.is_none());
            let tunnel = client
                .open_tcp(tcp_target.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let (peer, _) = listener.accept().await.unwrap();
            let echo = tokio::spawn(async move {
                let (mut read, mut write) = peer.into_split();
                tokio::io::copy(&mut read, &mut write).await.unwrap();
                write.shutdown().await.unwrap();
            });
            let (app, socket) = tokio::io::duplex(128);
            let forwarding = tokio::spawn(tunnel.forward_io(Box::new(socket)));
            streams.push((app, forwarding, echo));
            packets.push(
                client
                    .open_udp(udp_target.clone(), FlowOptions::udp(carrier == Carrier::H3))
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(client.snapshot().flows.len(), Protocol::ALL.len() * 2);
        let charged = client.snapshot().upload_bytes;
        let limit = client
            .command(Command::UploadLimit {
                expected_instance: client.snapshot().instance,
                expected_generation: client.snapshot().generation,
                bytes_per_second: 1_000_000,
            })
            .await;
        assert!(limit.error.is_none());
        assert!(Arc::ptr_eq(&original_budget, &client.budget));
        assert!(client.snapshot().upload_bytes >= charged);
        for rate in [0, 1, 1023, 1_000_000_001, u64::MAX, 1_000_000] {
            let observed = client.snapshot();
            let response = client
                .command(Command::UploadLimit {
                    expected_instance: observed.instance,
                    expected_generation: observed.generation,
                    bytes_per_second: rate,
                })
                .await;
            assert!(response.error.is_none());
            assert_eq!(client.snapshot().generation, observed.generation + 1);
            assert_eq!(client.snapshot().upload_bytes_per_second, rate);
            assert!(Arc::ptr_eq(&original_budget, &client.budget));
            assert!(client.snapshot().upload_bytes >= charged);
        }

        let mut config = fixture.server_config.clone();
        config.protocols.retain(|p| *p != Protocol::Quota);
        fixture.server.server.reload(config).unwrap();
        assert_eq!(fixture.server.server.capabilities().instance, instance);
        // Every previously admitted protocol keeps working, including Quota.
        tokio::time::timeout(Duration::from_secs(8), async {
            for (i, ((stream, _, _), packet)) in streams.iter_mut().zip(&mut packets).enumerate() {
                let payload = Bytes::from(format!("{carrier:?}/flow-{i}"));
                stream.write_all(&payload).await.unwrap();
                let mut echo = vec![0; payload.len()];
                stream.read_exact(&mut echo).await.unwrap();
                assert_eq!(echo, payload);
                packet.send(payload.clone()).await.unwrap();
                let mut buffer = [0; 128];
                let (n, source) = udp_peer.recv_from(&mut buffer).await.unwrap();
                assert_eq!(&buffer[..n], payload.as_ref());
                udp_peer.send_to(&buffer[..n], source).await.unwrap();
                assert_eq!(packet.recv().await.unwrap(), payload);
            }
        })
        .await
        .unwrap();
        client
            .command(Command::Select {
                expected_instance: client.snapshot().instance,
                expected_generation: client.snapshot().generation,
                protocol: "quota".into(),
                strategy: "manual".into(),
            })
            .await;
        assert!(matches!(
            client.open_tcp(tcp_target, FlowOptions::tcp()).await,
            Err(Error::Protocol(
                Reject::Capability | Reject::ModeUnavailable
            ))
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(8), async {
            for packet in packets {
                packet.close().await;
            }
            for (mut stream, forward, echo) in streams {
                stream.shutdown().await.unwrap();
                assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
                forward.await.unwrap().unwrap();
                echo.await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(client.snapshot().flows.is_empty());
        fixture
            .server
            .server
            .reload(fixture.server_config.clone())
            .unwrap();
    }
    fixture.server.shutdown().await;
}
