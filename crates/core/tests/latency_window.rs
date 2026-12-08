//! Opt-in local H2 experiment: scheduled one-way delay, bounded queues, no OS network changes.
#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target, WINDOW};
use passgo_transport::Carrier;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep_until, timeout},
};
const BYTES: usize = 1024 * 1024;
const CHUNK: usize = 16 * 1024;
const QUEUE: usize = 64;

struct Peer {
    address: SocketAddr,
    task: JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn delayed<R, W>(mut reader: R, mut writer: W, delay: Duration)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Instant, Vec<u8>)>(QUEUE);
    let read = async move {
        loop {
            let mut bytes = vec![0; CHUNK];
            let size = reader.read(&mut bytes).await.unwrap();
            if size == 0 {
                break;
            }
            bytes.truncate(size);
            if tx.send((Instant::now() + delay, bytes)).await.is_err() {
                break;
            }
        }
    };
    let write = async {
        while let Some((at, bytes)) = rx.recv().await {
            sleep_until(at).await;
            writer.write_all(&bytes).await.unwrap();
        }
        writer.shutdown().await.unwrap();
    };
    tokio::join!(read, write);
}
async fn peer(upstream: Option<SocketAddr>, delay: Duration) -> Peer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                result = tasks.join_next(), if !tasks.is_empty() => { result.unwrap().unwrap(); }
                incoming = listener.accept(), if tasks.len() < 8 => {
                    let (socket, _) = incoming.unwrap();
                    socket.set_nodelay(true).unwrap();
                    tasks.spawn(async move {
                        if let Some(upstream) = upstream {
                            let target = TcpStream::connect(upstream).await.unwrap();
                            target.set_nodelay(true).unwrap();
                            let (a, b) = socket.into_split();
                            let (c, d) = target.into_split();
                            tokio::join!(delayed(a, d, delay), delayed(c, b, delay));
                        } else {
                            let (mut read, mut write) = socket.into_split();
                            tokio::io::copy(&mut read, &mut write).await.unwrap();
                            write.shutdown().await.unwrap();
                        }
                    });
                }
            }
        }
    });
    Peer { address, task }
}
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(stream: S) -> f64 {
    let (mut read, mut write) = tokio::io::split(stream);
    let start = Instant::now();
    tokio::join!(
        async {
            for i in 0..BYTES / CHUNK {
                write.write_all(&vec![i as u8; CHUNK]).await.unwrap();
            }
            write.shutdown().await.unwrap();
        },
        async {
            let mut bytes = vec![0; CHUNK];
            for i in 0..BYTES / CHUNK {
                read.read_exact(&mut bytes).await.unwrap();
                assert!(bytes.iter().all(|b| *b == i as u8));
            }
            assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
        }
    );
    start.elapsed().as_secs_f64()
}
async fn proxied(client: Arc<Client>, address: SocketAddr) -> f64 {
    let tunnel = client
        .open_tcp(
            Target::new("127.0.0.1", address.port()).unwrap(),
            FlowOptions::tcp(),
        )
        .await
        .unwrap();
    let (app, core) = tokio::io::duplex(WINDOW);
    let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
    let seconds = timeout(Duration::from_secs(30), exchange(app))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), forward)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    seconds
}
fn record(rtt: u64, mode: &str, seconds: f64) {
    println!(
        "{}",
        serde_json::json!({
            "scope":"local H2 delayed byte relay; not WAN", "configured_rtt_ms":rtt,
            "mode":mode, "bytes_each_direction":BYTES, "seconds":seconds,
            "application_mbps_each_direction":BYTES as f64 * 8.0 / seconds / 1e6,
            "credit_window_bytes":WINDOW, "relay_queue_bytes_per_direction":QUEUE * CHUNK,
            "window_over_configured_rtt_mbps_theoretical": WINDOW as f64 * 8.0 / rtt as f64 / 1000.0
        })
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in controlled latency experiment; run with --ignored --nocapture"]
async fn delayed_single_flows_and_three_protocol_competition() {
    let fixture = support::Fixture::new(false).await;
    let targets = [
        peer(None, Duration::ZERO).await,
        peer(None, Duration::ZERO).await,
        peer(None, Duration::ZERO).await,
    ];
    for rtt in [20, 100] {
        let delay = Duration::from_millis(rtt / 2);
        let relay = peer(Some(fixture.server.addresses[0]), delay).await;
        let raw = peer(Some(targets[0].address), delay).await;
        let socket = TcpStream::connect(raw.address).await.unwrap();
        socket.set_nodelay(true).unwrap();
        record(
            rtt,
            "raw_tcp_control",
            timeout(Duration::from_secs(30), exchange(socket))
                .await
                .unwrap(),
        );
        let mut config = fixture.config(Protocol::Anchor, Carrier::H2);
        config.nodes[0].port = relay.address.port();
        config.protocol_strategy = passgo_core::config::Strategy::Fallback;
        config.protocols = Protocol::ALL.to_vec();
        config.rules = Protocol::ALL
            .iter()
            .zip(&targets)
            .map(|(p, target)| {
                toml::from_str(&format!(
                    "name='fixture-{p:?}'\nports=[{}]\naction='proxy'\nprotocol='{}'",
                    target.address.port(),
                    format!("{p:?}").to_ascii_lowercase()
                ))
                .unwrap()
            })
            .collect();
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let budget = client.budget.clone();
        for (p, target) in Protocol::ALL.iter().zip(&targets) {
            let before = client.budget.backpressure();
            record(
                rtt,
                &format!("single_{p:?}"),
                proxied(client.clone(), target.address).await,
            );
            let after = client.budget.backpressure();
            println!(
                "{}",
                serde_json::json!({"kind":"backpressure_delta","protocol":format!("{p:?}"),
                "configured_rtt_ms":rtt,"budget_wait_us":after.budget_wait_micros-before.budget_wait_micros,
                "transport_submission_wait_us":after.transport_send_wait_micros-before.transport_send_wait_micros,
                "window_blocked_us":after.tcp_window_blocked_micros-before.tcp_window_blocked_micros,
                "socket_write_pending_us":after.tcp_write_pending_micros-before.tcp_write_pending_micros,
                "socket_written_bytes":after.tcp_socket_written_bytes-before.tcp_socket_written_bytes,
                "pending_peak_bytes":after.tcp_pending_peak_bytes,
                "scope":"client only; overlapping cumulative waits; H2 submission is not isolated H2 flow control; TUN and remote target writer not measured"})
            );
        }
        let mut tasks = JoinSet::new();
        for target in &targets {
            tasks.spawn(proxied(client.clone(), target.address));
        }
        while let Some(result) = tasks.join_next().await {
            record(rtt, "shared_client_competition", result.unwrap());
        }
        assert!(Arc::ptr_eq(&budget, &client.budget));
        assert!(client.snapshot().flows.is_empty());
    }
    fixture.server.shutdown().await;
}
