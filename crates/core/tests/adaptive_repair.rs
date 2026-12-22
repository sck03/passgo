#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folio_tcp_survives_real_packet_loss_and_live_path_reads_send_no_application_records() {
    let fixture = support::Fixture::new(false).await;
    let server = fixture.server.addresses[0];
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = relay.local_addr().unwrap();
    let relaying = tokio::spawn(async move {
        let mut client = None;
        let mut buffer = vec![0; 65536];
        let mut counters = [0u64; 2];
        loop {
            let (size, source) = relay.recv_from(&mut buffer).await.unwrap();
            let direction = usize::from(source == server);
            counters[direction] += 1;
            let destination = if source == server {
                client.unwrap()
            } else {
                client = Some(source);
                server
            };
            // Preserve handshake, then drop actual encrypted packets in both directions.
            if counters[direction] > 40 && counters[direction] % 17 == 0 {
                continue;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
            relay.send_to(&buffer[..size], destination).await.unwrap();
        }
    });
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
    let transfer = tokio::spawn(tunnel.forward_io(Box::new(io)));
    let bytes: Vec<u8> = (0..524288).map(|i| (i % 251) as u8).collect();
    tokio::time::timeout(Duration::from_secs(30), async {
        let (mut read, mut write) = tokio::io::split(&mut app);
        let upload = async {
            write.write_all(&bytes).await.unwrap();
        };
        let download = async {
            let mut received = vec![0; bytes.len()];
            read.read_exact(&mut received).await.unwrap();
            assert_eq!(received, bytes);
        };
        tokio::join!(upload, download);
    })
    .await
    .unwrap();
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
    drop(client);
    fixture.server.shutdown().await;
    relaying.abort();
}
