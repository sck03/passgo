#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[derive(Default)]
struct RelayStats {
    received: [AtomicU64; 2],
    dropped: [AtomicU64; 2],
    forwarded: AtomicU64,
    overflow: AtomicU64,
    peak_packets: AtomicUsize,
    peak_bytes: AtomicUsize,
    delay_micros: AtomicU64,
}
impl RelayStats {
    fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "received": self.received.each_ref().map(|v| v.load(Ordering::Relaxed)),
            "intentional_drops": self.dropped.each_ref().map(|v| v.load(Ordering::Relaxed)),
            "forwarded": self.forwarded.load(Ordering::Relaxed),
            "queue_overflows": self.overflow.load(Ordering::Relaxed),
            "peak_packets": self.peak_packets.load(Ordering::Relaxed),
            "peak_bytes": self.peak_bytes.load(Ordering::Relaxed),
            "delay_micros": self.delay_micros.load(Ordering::Relaxed),
        })
    }
}
struct Delayed {
    due: tokio::time::Instant,
    received: std::time::Instant,
    destination: SocketAddr,
    bytes: Vec<u8>,
}

#[tokio::test]
async fn folio_udp_repairs_one_real_downstream_erasure_without_replaying_plain_udp() {
    downstream_erasure(&[false, true], false).await;
}

#[tokio::test]
async fn folio_udp_accepts_delayed_originals_after_the_repair_deadline() {
    downstream_erasure(&[true], true).await;
}

async fn downstream_erasure(modes: &[bool], delay_pair: bool) {
    let fixture = support::Fixture::new(false).await;
    let server = fixture.server.addresses[0];
    for &repair in modes {
        let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let address = relay.local_addr().unwrap();
        let (arm, mut armed) = tokio::sync::oneshot::channel::<usize>();
        let (notify, mut held) = tokio::sync::mpsc::channel(2);
        let forward = relay.clone();
        let relaying = tokio::spawn(async move {
            let mut client = None;
            let mut buffer = vec![0; 65536];
            let mut remaining = 0;
            loop {
                let (size, source) = forward.recv_from(&mut buffer).await.unwrap();
                let destination = if source == server {
                    // Two 900-byte symbols cannot share this path's QUIC packet.
                    // Exclude control-only packets and padded MTU probes.
                    if let Ok(n) = armed.try_recv() {
                        remaining = n;
                    }
                    if (900..1200).contains(&size) && remaining != 0 {
                        remaining -= 1;
                        notify
                            .try_send((buffer[..size].to_vec(), client.unwrap()))
                            .unwrap();
                        continue;
                    }
                    client.unwrap()
                } else {
                    client = Some(source);
                    server
                };
                forward.send_to(&buffer[..size], destination).await.unwrap();
            }
        });
        let mut config = fixture.config(Protocol::Folio, Carrier::H3);
        config.nodes[0].host = address.ip().to_string();
        config.nodes[0].port = address.port();
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer = target.local_addr().unwrap();
        let mut options = FlowOptions::udp(true);
        options.require_repair = repair;
        options.repair = repair;
        let mut flow = client
            .open_udp(
                Target::new(peer.ip().to_string(), peer.port()).unwrap(),
                options,
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            flow.send(bytes::Bytes::from_static(b"seed")).await.unwrap();
            let (_, remote) = target.recv_from(&mut [0; 8]).await.unwrap();
            arm.send(if delay_pair { 2 } else { 1 }).unwrap();
            for seq in 0..4u8 {
                target.send_to(&[seq; 900], remote).await.unwrap();
            }
            let first = held.recv().await.unwrap();
            let mut seen = [false; 4];
            let expected = if repair { 4 } else { 3 };
            for received in 0..expected {
                if delay_pair && received == 2 {
                    // Two missing originals defeat one XOR. Leave the reliable
                    // stream and remaining symbols flowing, then release the
                    // original ciphertext once, after the 100 ms repair TTL.
                    let second = held.recv().await.unwrap();
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    for (bytes, peer) in [&second, &first] {
                        relay.send_to(bytes, *peer).await.unwrap();
                    }
                }
                let bytes = flow.recv().await.unwrap();
                assert_eq!(bytes.len(), 900);
                assert!(bytes.iter().all(|b| *b == bytes[0]));
                assert!(!std::mem::replace(&mut seen[bytes[0] as usize], true));
            }
            assert_eq!(seen.iter().filter(|v| **v).count(), expected);
            assert!(
                tokio::time::timeout(Duration::from_millis(150), flow.recv())
                    .await
                    .is_err()
            );
            eprintln!("downstream repair={repair} delay_pair={delay_pair} unique={expected}/4");
        })
        .await
        .unwrap();
        flow.close().await;
        relaying.abort();
    }
    fixture.server.shutdown().await;
}

async fn relay_path(
    relay: UdpSocket,
    server: SocketAddr,
    stats: Arc<RelayStats>,
    delay: Duration,
    inject_loss: bool,
) {
    const PACKETS: usize = 128;
    const BYTES: usize = 128 * 1024;
    let mut client = None;
    let mut buffer = vec![0; 65536];
    let mut delayed: VecDeque<Delayed> = VecDeque::new();
    let mut queued_bytes = 0;
    loop {
        let deadline = delayed.front().map(|p| p.due);
        tokio::select! { biased;
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(60))), if deadline.is_some() => {
                let packet = delayed.pop_front().unwrap();
                queued_bytes -= packet.bytes.len();
                relay.send_to(&packet.bytes, packet.destination).await.unwrap();
                stats.forwarded.fetch_add(1, Ordering::Relaxed);
                stats.delay_micros.fetch_add(packet.received.elapsed().as_micros().min(u64::MAX as u128) as u64, Ordering::Relaxed);
            }
            received = relay.recv_from(&mut buffer) => {
                let (size, source) = received.unwrap();
                let direction = usize::from(source == server);
                let count = stats.received[direction].fetch_add(1, Ordering::Relaxed) + 1;
                let destination = if source == server { client.unwrap() } else { client = Some(source); server };
                // Preserve the handshake and the same encrypted-packet loss schedule.
                if inject_loss && count > 40 && count.is_multiple_of(17) {
                    stats.dropped[direction].fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if delayed.len() >= PACKETS || size > BYTES - queued_bytes {
                    stats.overflow.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                // Delay each packet independently. A serial sleep would turn
                // latency into a packet-rate cap amplified by OS timer granularity.
                delayed.push_back(Delayed { due: tokio::time::Instant::now() + delay, received: std::time::Instant::now(), destination, bytes: buffer[..size].to_vec() });
                queued_bytes += size;
                stats.peak_packets.fetch_max(delayed.len(), Ordering::Relaxed);
                stats.peak_bytes.fetch_max(queued_bytes, Ordering::Relaxed);
            }
        }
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
        Duration::from_millis(30),
        false,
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
    relaying.abort();
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folio_tcp_survives_real_packet_loss_and_live_path_reads_send_no_application_records() {
    let fixture = support::Fixture::new(false).await;
    let server = fixture.server.addresses[0];
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = relay.local_addr().unwrap();
    let stats = Arc::new(RelayStats::default());
    let relaying = tokio::spawn(relay_path(
        relay,
        server,
        stats.clone(),
        Duration::from_millis(2),
        true,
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
    let transfer = tokio::spawn(tunnel.forward_io(Box::new(io)));
    let bytes: Vec<u8> = (0..524288).map(|i| (i % 251) as u8).collect();
    let result = tokio::time::timeout(Duration::from_secs(30), async {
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
    .await;
    if result.is_err() {
        let snapshot = client.snapshot();
        transfer.abort();
        let _ = transfer.await;
        echo.abort();
        relaying.abort();
        panic!(
            "Folio loss transfer exceeded its unchanged 30 s bound: uploaded={} downloaded={} relay={} backpressure={}",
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
    drop(client);
    fixture.server.shutdown().await;
    relaying.abort();
}
