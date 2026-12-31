#![allow(clippy::unwrap_used)]
#[path = "udp_burst/matrix.rs"]
mod matrix;
mod support;
use bytes::Bytes;
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{collections::HashSet, time::Duration};
use tokio::net::UdpSocket;

#[tokio::test]
async fn negotiated_native_receive_buffer_drops_oversize_without_truncation_or_teardown() {
    let fixture = support::Fixture::new(false).await;
    for (protocol, repair) in [
        (Protocol::Quota, false),
        (Protocol::Folio, false),
        (Protocol::Folio, true),
    ] {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = peer.local_addr().unwrap();
        let client = fixture.client(protocol, Carrier::H3);
        let mut options = FlowOptions::udp(true);
        options.require_repair = repair;
        let mut flow = client
            .open_udp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                options,
            )
            .await
            .unwrap();
        let limit = flow.packet_limit();
        assert!((1..=16000).contains(&limit));
        let id = flow.flow_id();
        flow.send(Bytes::from_static(b"seed")).await.unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            let (_, remote) = peer.recv_from(&mut [0; 8]).await.unwrap();
            for size in [limit + 1, 16_000, 65_000]
                .into_iter()
                .filter(|size| *size > limit)
            {
                peer.send_to(&vec![42; size], remote).await.unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
                let valid = vec![7; limit];
                peer.send_to(&valid, remote).await.unwrap();
                assert_eq!(flow.recv().await.unwrap(), valid);
                assert_eq!(flow.flow_id(), id);
            }
        })
        .await
        .unwrap();
        flow.close().await;
    }
    fixture.server.shutdown().await;
}

async fn reply_burst() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let mut seed = [0; 16];
        let (size, remote) = socket.recv_from(&mut seed).await.unwrap();
        assert_eq!(&seed[..size], b"seed");
        for sequence in 0..64u64 {
            let mut packet = vec![sequence as u8; 800];
            packet[..8].copy_from_slice(&sequence.to_be_bytes());
            socket.send_to(&packet, remote).await.unwrap();
        }
    });
    (address, peer)
}

#[tokio::test]
async fn a_ready_udp_consumer_survives_reply_bursts() {
    let fixture = support::Fixture::new(false).await;
    for carrier in [Carrier::H3, Carrier::H2] {
        for (protocol, repair) in [
            (Protocol::Anchor, false),
            (Protocol::Quota, false),
            (Protocol::Folio, false),
            (Protocol::Folio, true),
        ] {
            if repair && carrier == Carrier::H2 {
                continue;
            }
            let (address, peer) = reply_burst().await;
            let client = fixture.client(protocol, carrier);
            let mut options = FlowOptions::udp(carrier == Carrier::H3);
            options.repair = repair;
            options.require_repair = repair;
            let mut flow = client
                .open_udp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    options,
                )
                .await
                .unwrap();
            flow.send(Bytes::from_static(b"seed")).await.unwrap();
            let mut received = HashSet::new();
            for _ in 0..64 {
                let packet = tokio::time::timeout(Duration::from_secs(2), flow.recv()).await;
                let Ok(Ok(packet)) = packet else {
                    let snapshot = client.snapshot();
                    let observed = snapshot
                        .flows
                        .iter()
                        .find(|f| f.id == flow.flow_id())
                        .unwrap();
                    panic!(
                        "ready consumer lost a burst packet: {protocol:?}/{carrier:?}/repair={repair}, received={}, reply_drops={:?}",
                        received.len(),
                        observed.udp.as_ref().map(|u| u.dropped)
                    );
                };
                assert_eq!(packet.len(), 800);
                let sequence = u64::from_be_bytes(packet[..8].try_into().unwrap());
                assert!(sequence < 64);
                assert!(packet[8..].iter().all(|byte| *byte == sequence as u8));
                assert!(
                    received.insert(sequence),
                    "a reply must never be duplicated"
                );
            }
            let snapshot = client.snapshot();
            let observed = snapshot
                .flows
                .iter()
                .find(|f| f.id == flow.flow_id())
                .unwrap();
            assert_eq!(observed.udp.as_ref().unwrap().dropped, 0);
            if let Some(records) = &observed.datagrams {
                assert_eq!(records.queue_dropped, 0);
            }
            peer.await.unwrap();
            flow.close().await;
        }
    }
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn a_stopped_udp_consumer_stays_bounded_and_the_association_can_close() {
    let fixture = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        let (address, peer) = reply_burst().await;
        let client = fixture.client(protocol, Carrier::H3);
        let mut flow = client
            .open_udp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::udp(true),
            )
            .await
            .unwrap();
        flow.send(Bytes::from_static(b"seed")).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snapshot = client.snapshot();
                let observed = snapshot
                    .flows
                    .iter()
                    .find(|f| f.id == flow.flow_id())
                    .unwrap()
                    .udp
                    .as_ref()
                    .unwrap();
                assert_eq!(observed.dropped, 0);
                if observed.received == 64 {
                    assert!(observed.reply_queue_bytes >= 64 * 800);
                    assert!(observed.reply_queue_bytes <= snapshot.resources.flow_buffer_used);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("slow consumers must not stall the receive driver");
        let mut received = HashSet::new();
        for _ in 0..64 {
            let packet = flow.recv().await.unwrap();
            assert!(received.insert(u64::from_be_bytes(packet[..8].try_into().unwrap())));
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(30), flow.recv())
                .await
                .is_err()
        );
        peer.await.unwrap();
        flow.close().await;
        assert!(client.snapshot().flows.is_empty());
    }
    fixture.server.shutdown().await;
}
