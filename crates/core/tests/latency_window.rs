//! Opt-in H2 delayed relay and H3 loopback. No host network changes.
#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::BackpressureView;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::{Carrier, Congestion};
use serde_json::json;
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
const APP_BUFFER: usize = 3 * CHUNK;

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
                            target(socket).await;
                        }
                    });
                }
            }
        }
    });
    Peer { address, task }
}
async fn target(socket: TcpStream) {
    let (mut read, mut write) = socket.into_split();
    match read.read_u8().await.unwrap() {
        0 => {
            let count = tokio::io::copy(&mut read, &mut write).await.unwrap();
            assert_eq!(count, BYTES as u64);
        }
        1 => {
            receive(&mut read).await;
            write.write_u8(1).await.unwrap();
        }
        2 => {
            assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
            send(&mut write).await;
        }
        _ => panic!("invalid direction"),
    }
    write.shutdown().await.unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Echo,
    Upload,
    Download,
}
async fn send(write: &mut (impl AsyncWrite + Unpin)) {
    let mut bytes = vec![0; CHUNK];
    for i in 0..BYTES / CHUNK {
        bytes.fill(i as u8);
        write.write_all(&bytes).await.unwrap();
    }
}
async fn receive(read: &mut (impl AsyncRead + Unpin)) {
    let mut bytes = vec![0; CHUNK];
    for i in 0..BYTES / CHUNK {
        read.read_exact(&mut bytes).await.unwrap();
        assert!(bytes.iter().all(|b| *b == i as u8));
    }
    assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
}
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(stream: S, direction: Direction) -> f64 {
    let (mut read, mut write) = tokio::io::split(stream);
    let start = Instant::now();
    write.write_u8(direction as u8).await.unwrap();
    tokio::join!(
        async {
            if direction != Direction::Download {
                send(&mut write).await;
            }
            write.shutdown().await.unwrap();
        },
        async {
            if direction == Direction::Upload {
                // Time the upload through target verification, including its acknowledgement.
                assert_eq!(read.read_u8().await.unwrap(), 1);
                assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
            } else {
                receive(&mut read).await;
            }
        }
    );
    start.elapsed().as_secs_f64()
}
fn mbps(seconds: f64) -> f64 {
    BYTES as f64 * 8.0 / seconds / 1e6
}
fn delta(before: BackpressureView, after: BackpressureView) -> serde_json::Value {
    json!({
        "outbound_budget_us":after.budget_wait_micros-before.budget_wait_micros,
        "outbound_transport_submission_us":after.transport_send_wait_micros-before.transport_send_wait_micros,
        "outbound_window_blocked_us":after.tcp_window_blocked_micros-before.tcp_window_blocked_micros,
        "inbound_socket_pending_us":after.tcp_write_pending_micros-before.tcp_write_pending_micros,
        "inbound_socket_bytes":after.tcp_socket_written_bytes-before.tcp_socket_written_bytes,
    })
}

async fn run_group(
    fixture: &support::Fixture,
    client: &Arc<Client>,
    case: &serde_json::Value,
    flows: &[(Protocol, Peer)],
    direction: Direction,
) {
    let shared = flows.len() > 1;
    let mut ready = Vec::new();
    for (protocol, peer) in flows {
        let tunnel = client
            .open_tcp(
                Target::new("127.0.0.1", peer.address.port()).unwrap(),
                FlowOptions::tcp().require_proxy(),
            )
            .await
            .unwrap();
        let flow = client.flow_view(tunnel.flow_id()).unwrap();
        assert_eq!(flow.protocol, format!("{protocol:?}"));
        assert_eq!(case["carrier"], flow.carrier);
        ready.push((flow.protocol, tunnel));
    }
    let before = client.budget.backpressure();
    let server = &fixture.server.server;
    let remote = server.backpressure();
    // All OPENs finish before any timed payload is released.
    let results =
        futures_util::future::join_all(ready.into_iter().map(|(protocol, tunnel)| async move {
            let (app, core) = tokio::io::duplex(APP_BUFFER);
            let (seconds, windows) = tokio::join!(
                exchange(app, direction),
                tunnel.forward_io_with_windows(Box::new(core)),
            );
            (protocol, seconds, windows.unwrap().unwrap())
        }))
        .await;

    let mut sum = 0.0;
    let mut squares = 0.0;
    for (protocol, seconds, windows) in &results {
        let rate = mbps(*seconds);
        sum += rate;
        squares += rate * rate;
        assert!((windows.initial..=windows.negotiated).contains(&windows.send_peak));
        assert!((windows.initial..=windows.negotiated).contains(&windows.receive_peak));
        println!(
            "{}",
            json!({"case":case, "protocol":protocol, "direction":format!("{direction:?}"),
            "shared":shared, "seconds":seconds, "payload_bytes_per_active_direction":BYTES,
            "application_mbps_per_active_direction":rate, "app_buffer_bytes_per_direction":APP_BUFFER,
            "initial_bytes":windows.initial, "negotiated_bytes":windows.negotiated,
            "send_peak_bytes":windows.send_peak, "receive_peak_bytes":windows.receive_peak})
        );
    }
    let mut group = json!({"case":case, "direction":format!("{direction:?}"),
        "protocols":results.iter().map(|r| &r.0).collect::<Vec<_>>(),
        "scope":"group deltas, overlapping waits; transport includes submission",
        "client":delta(before,client.budget.backpressure()), "server":delta(remote,server.backpressure())});
    if shared {
        group["jain_equal_payload_goodput"] = json!(sum * sum / (results.len() as f64 * squares));
    }
    println!("{group}");
    assert!(client.snapshot().flows.is_empty());
}

async fn run_case(carrier: Carrier, rtt: u64, congestion: Congestion, ceiling: usize) {
    let fixture = support::Fixture::configured(false, |config| {
        config.resources.congestion = congestion;
        config.resources.window_bytes = ceiling;
    })
    .await;
    let mut flows = Vec::new();
    for p in Protocol::ALL {
        flows.push((p, peer(None, Duration::ZERO).await));
    }
    let mut config = fixture.config(Protocol::Anchor, carrier);
    config.resources.congestion = congestion;
    config.resources.window_bytes = ceiling;
    let mut case = json!({"carrier":format!("{carrier:?}"),"configured_window_bytes":ceiling});
    let mut relay = None;
    if carrier == Carrier::H2 {
        let delay = Duration::from_millis(rtt / 2);
        case["scope"] = json!("loopback delayed TCP relay");
        case["configured_relay_rtt_ms"] = json!(rtt);
        case["relay_queue_payload_bound_per_direction"] = json!(QUEUE * CHUNK);
        let proxy = peer(Some(fixture.server.addresses[0]), delay).await;
        config.nodes[0].port = proxy.address.port();
        relay = Some(proxy);
        let raw = peer(Some(flows[0].1.address), delay).await;
        for direction in [Direction::Echo, Direction::Upload, Direction::Download] {
            let socket = TcpStream::connect(raw.address).await.unwrap();
            socket.set_nodelay(true).unwrap();
            let seconds = exchange(socket, direction).await;
            println!(
                "{}",
                json!({"scope":"raw TCP control", "direction":format!("{direction:?}"),
                "configured_relay_rtt_ms":rtt, "relay_queue_payload_bound_per_direction":QUEUE*CHUNK,
                "payload_bytes_per_active_direction":BYTES, "seconds":seconds,
                "application_mbps_per_active_direction":mbps(seconds)})
            );
        }
    } else {
        case["scope"] = json!("loopback QUIC without added delay");
        case["quinn_congestion"] = json!(congestion);
    }
    config.protocol_strategy = passgo_core::config::Strategy::Fallback;
    config.protocols = Protocol::ALL.to_vec();
    config.rules = flows
        .iter()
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
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    for direction in [Direction::Echo, Direction::Upload, Direction::Download] {
        for single in flows.chunks(1) {
            run_group(&fixture, &client, &case, single, direction).await;
        }
        run_group(&fixture, &client, &case, &flows, direction).await;
    }
    drop(client);
    drop(relay);
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in local credit and fairness experiment; run with --ignored --nocapture"]
async fn five_protocol_windows_and_competition() {
    let ceiling = std::env::var("PASSGO_EXPERIMENT_WINDOW")
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    let congestion = std::env::var("PASSGO_EXPERIMENT_QUINN")
        .map(|s| serde_json::from_value::<Congestion>(json!(s)).unwrap())
        .unwrap_or_default();
    for (carrier, rtt) in [(Carrier::H2, 20), (Carrier::H2, 100), (Carrier::H3, 0)] {
        timeout(
            Duration::from_secs(120),
            run_case(carrier, rtt, congestion, ceiling),
        )
        .await
        .expect("loopback experiment deadline");
    }
}
