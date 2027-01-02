#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
#[path = "support/relay.rs"]
mod relay;
use relay::{Path, Stats as RelayStats, run as relay_path};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test]
async fn folio_udp_repairs_one_real_downstream_erasure_without_replaying_plain_udp() {
    downstream_erasure(&[false, true], false).await;
}

#[tokio::test]
async fn folio_udp_accepts_delayed_originals_after_the_repair_deadline() {
    downstream_erasure(&[true], true).await;
}

#[path = "adaptive_repair/downstream.rs"]
mod downstream;
use downstream::{downstream_erasure, single_source_erasure};

#[tokio::test]
async fn folio_sparse_udp_repairs_empty_tiny_and_regular_single_symbols_once() {
    for length in [0, 1, 900] {
        single_source_erasure(length).await;
    }
}

#[tokio::test]
async fn udp_long_path_does_not_pay_for_late_cancellation_records() {
    let fixture = support::Fixture::new(false).await;
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = relay.local_addr().unwrap();
    let stats = Arc::new(RelayStats::default());
    let relaying = tokio::spawn(relay_path(
        relay,
        fixture.server.addresses[0],
        stats.clone(),
        Path {
            delay: Duration::from_millis(30),
            ..Default::default()
        },
    ));
    let mut config = fixture.config(Protocol::Folio, Carrier::H3);
    config.nodes[0].host = address.ip().to_string();
    config.nodes[0].port = address.port();
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let mut options = FlowOptions::udp(true);
    options.require_repair = true;
    options.repair = true;
    let mut flow = client
        .open_udp(
            Target::new(addr.ip().to_string(), addr.port()).unwrap(),
            options,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        flow.send(bytes::Bytes::from_static(b"seed")).await.unwrap();
        let (_, remote) = peer.recv_from(&mut [0; 8]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = client.snapshot().upload_bytes;
        for burst in 0..4u8 {
            for i in 0..4 {
                peer.send_to(&[burst * 4 + i; 128], remote).await.unwrap();
            }
            let mut seen = [false; 4];
            for _ in 0..4 {
                let data = flow.recv().await.unwrap();
                assert_eq!(data.len(), 128);
                assert_eq!(data[0] / 4, burst);
                assert!(data.iter().all(|b| *b == data[0]));
                assert!(!std::mem::replace(&mut seen[(data[0] % 4) as usize], true));
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), flow.recv())
                .await
                .is_err()
        );
        assert_eq!(stats.overflow.load(Ordering::Relaxed), 0);
        assert_eq!(
            client.snapshot().upload_bytes - before,
            0,
            "late UDP DONE bytes"
        );
    })
    .await
    .unwrap();
    flow.close().await;
    assert!(!relaying.is_finished(), "relay exited: {}", stats.view());
    relaying.abort();
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folio_tcp_survives_real_packet_loss_and_live_path_reads_send_no_application_records() {
    let fixture = support::Fixture::new(false).await;
    let mut server_events = fixture.server.server.subscribe_event_log();
    let server = fixture.server.addresses[0];
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = relay.local_addr().unwrap();
    let stats = Arc::new(RelayStats::default());
    let relaying = tokio::spawn(relay_path(
        relay,
        server,
        stats.clone(),
        Path {
            delay: Duration::from_millis(2),
            loss_interval: Some(17),
            ..Default::default()
        },
    ));
    let mut config: ClientConfig = fixture.config(Protocol::Folio, Carrier::H3);
    config.nodes[0].host = address.ip().to_string();
    config.nodes[0].port = address.port();
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let mut options = FlowOptions::tcp();
    options.require_repair = true;
    let tunnel = client
        .open_tcp(
            Target::new(target.ip().to_string(), target.port()).unwrap(),
            options,
        )
        .await
        .unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let echo = tokio::spawn(async move {
        let mut buffer = [0; 8192];
        loop {
            let size = peer.read(&mut buffer).await.unwrap();
            if size == 0 {
                break;
            }
            peer.write_all(&buffer[..size]).await.unwrap();
        }
        peer.shutdown().await.unwrap();
    });
    let (mut app, io) = tokio::io::duplex(16384);
    let mut transfer = tokio::spawn(tunnel.forward_io(Box::new(io)));
    let bytes: Vec<u8> = (0..524288).map(|i| (i % 251) as u8).collect();
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let (mut read, mut write) = tokio::io::split(&mut app);
        let upload = async { write.write_all(&bytes).await };
        let download = async {
            let mut received = vec![0; bytes.len()];
            read.read_exact(&mut received).await?;
            assert_eq!(received, bytes);
            Ok::<_, std::io::Error>(())
        };
        tokio::try_join!(upload, download)?;
        Ok::<_, std::io::Error>(())
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        let snapshot = client.snapshot();
        let forwarding = if transfer.is_finished() {
            format!("{:?}", (&mut transfer).await)
        } else {
            transfer.abort();
            format!("{:?}", (&mut transfer).await)
        };
        let mut failures = Vec::new();
        while let Ok(event) = server_events.try_recv() {
            failures.push(event.reason);
        }
        echo.abort();
        relaying.abort();
        panic!(
            "Folio loss transfer failed: result={result:?} forwarding={forwarding} server={failures:?} events={:?} uploaded={} downloaded={} relay={} backpressure={}",
            snapshot
                .events
                .iter()
                .map(|event| &event.reason)
                .collect::<Vec<_>>(),
            snapshot.application_upload_bytes,
            snapshot.application_download_bytes,
            stats.view(),
            serde_json::to_string(&client.budget.backpressure()).unwrap()
        );
    }
    assert_eq!(
        stats.overflow.load(Ordering::Relaxed),
        0,
        "the fixture must not add unplanned packet loss"
    );
    eprintln!("loss relay: {}", stats.view());
    let snapshot = client.snapshot();
    let quality = snapshot
        .paths
        .iter()
        .find_map(|p| p.quality.as_ref())
        .unwrap();
    assert!(quality.rtt_ms > 0 && quality.sent_packets > 64 && quality.lost_packets > 0);
    assert!(quality.datagram_mtu >= 1200);
    let before = snapshot.upload_bytes;
    for _ in 0..8 {
        client.snapshot();
    }
    assert_eq!(client.snapshot().upload_bytes, before);
    app.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        transfer.await.unwrap().unwrap();
        echo.await.unwrap();
    })
    .await
    .unwrap();
    assert!(!relaying.is_finished(), "relay exited: {}", stats.view());
    drop(client);
    fixture.server.shutdown().await;
    relaying.abort();
}
