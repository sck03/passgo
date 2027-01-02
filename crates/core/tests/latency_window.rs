//! Opt-in H2 delayed relay and H3 loopback. No host network changes.
#![allow(clippy::unwrap_used)]
#[path = "support/relay.rs"]
mod relay;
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
fn payload() -> usize {
    static BYTES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        let default = match std::env::var("PASSGO_EXPERIMENT_AUDIT").as_deref() {
            Ok("large") => 64,
            Ok("path") => 2,
            Ok(_) => 8,
            Err(_) => 1,
        };
        std::env::var("PASSGO_EXPERIMENT_MIB").map_or(default, |v| v.parse::<usize>().unwrap())
            << 20
    })
}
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
            assert_eq!(count, payload() as u64);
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
    for i in 0..payload() / CHUNK {
        bytes.fill(i as u8);
        write.write_all(&bytes).await.unwrap();
    }
}
async fn receive(read: &mut (impl AsyncRead + Unpin)) {
    let mut bytes = vec![0; CHUNK];
    for i in 0..payload() / CHUNK {
        if let Err(error) = read.read_exact(&mut bytes).await {
            panic!(
                "payload read failed after {} verified bytes of {}: {error:?}",
                i * CHUNK,
                payload()
            );
        }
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
    payload() as f64 * 8.0 / seconds / 1e6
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
    stats: Option<&relay::Stats>,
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
    let relay_before = stats.map(relay::Stats::view);
    let sampled = matches!(case["set"].as_str(), Some("main" | "path" | "large"));
    let before = client.budget.backpressure();
    let server = &fixture.server.server;
    let remote = server.backpressure();
    let cpu = passgo_socket::memory::process_cpu_micros();
    // All OPENs finish before any timed payload is released.
    let results =
        futures_util::future::join_all(ready.into_iter().map(|(protocol, tunnel)| async move {
            let (app, core) = tokio::io::duplex(APP_BUFFER);
            let id = tunnel.flow_id();
            let exchange = async {
                tokio::join!(
                    exchange(app, direction),
                    tunnel.forward_io_with_windows(Box::new(core))
                )
            };
            tokio::pin!(exchange);
            let mut last = None;
            let mut peak_pool = 0;
            let mut peak_resident = None;
            let mut interval = tokio::time::interval(Duration::from_millis(20));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let (seconds, windows) = loop {
                tokio::select! {
                    result = &mut exchange => break result,
                    _ = interval.tick(), if sampled => {
                        if let Some(flow) = client.flow_view(id) {
                            last = flow.datagrams;
                        }
                        peak_pool = peak_pool.max(client.buffer_usage());
                        peak_resident = peak_resident.max(passgo_socket::memory::resident_bytes());
                    }
                }
            };
            (
                protocol,
                seconds,
                windows.unwrap().unwrap(),
                last,
                peak_pool,
                peak_resident,
            )
        }))
        .await;

    let elapsed_cpu = cpu
        .zip(passgo_socket::memory::process_cpu_micros())
        .map(|(a, b)| b.saturating_sub(a));
    let mut sum = 0.0;
    let mut squares = 0.0;
    for (protocol, seconds, windows, last, pool, rss) in &results {
        let rate = mbps(*seconds);
        sum += rate;
        squares += rate * rate;
        assert!((windows.initial..=windows.negotiated).contains(&windows.send_peak));
        assert!((windows.initial..=windows.negotiated).contains(&windows.receive_peak));
        println!(
            "{}",
            json!({"case":case, "protocol":protocol, "direction":format!("{direction:?}"),
            "shared":shared, "seconds":seconds, "payload_bytes_per_active_direction":payload(),
            "last_datagrams":last, "sampled_pool_peak":sampled.then_some(pool), "sampled_resident_peak":rss,
            "application_mbps_per_active_direction":rate, "app_buffer_bytes_per_direction":APP_BUFFER,
            "initial_bytes":windows.initial, "negotiated_bytes":windows.negotiated,
            "send_peak_bytes":windows.send_peak, "receive_peak_bytes":windows.receive_peak})
        );
    }
    let mut group = json!({"case":case, "direction":format!("{direction:?}"),
        "protocols":results.iter().map(|r| &r.0).collect::<Vec<_>>(),
        "scope":"group deltas, overlapping waits; transport includes submission",
        "process_cpu_micros":elapsed_cpu, "pool_after":client.buffer_usage(),
        "client":delta(before,client.budget.backpressure()), "server":delta(remote,server.backpressure())});
    if shared {
        group["jain_equal_payload_goodput"] = json!(sum * sum / (results.len() as f64 * squares));
    }
    if let Some((stats, before)) = stats.zip(relay_before) {
        let after = stats.view();
        assert_eq!(after["queue_overflows"], 0);
        for key in [
            "forwarded",
            "returned",
            "client_port_resets",
            "delay_micros",
            "queue_overflows",
        ] {
            group["relay"][key] =
                json!(after[key].as_u64().unwrap() - before[key].as_u64().unwrap());
        }
        for key in ["received", "intentional_drops"] {
            for (i, side) in ["up", "down"].into_iter().enumerate() {
                group["relay"][format!("{key}_{side}")] =
                    json!(after[key][i].as_u64().unwrap() - before[key][i].as_u64().unwrap());
            }
        }
    }
    println!("{group}");
    assert!(client.snapshot().flows.is_empty());
}

#[derive(Default, Clone, Copy)]
struct Trial {
    set: &'static str,
    mode: &'static str,
    round: usize,
    pool: usize,
}

async fn run_case(
    carrier: Carrier,
    rtt: u64,
    congestion: Congestion,
    ceiling: usize,
    trial: Trial,
) {
    let fixture = support::Fixture::configured(false, |config| {
        config.resources.congestion = congestion;
        config.resources.window_bytes = ceiling;
        config.resources.buffer_bytes = trial.pool;
    })
    .await;
    let mut flows = Vec::new();
    let mut order = if trial.set == "pair" {
        vec![Protocol::Folio, Protocol::Mosaic]
    } else {
        Protocol::ALL.to_vec()
    };
    let len = order.len();
    order.rotate_left(trial.round % len);
    if trial.round / len % 2 == 1 {
        order.reverse();
    }
    for p in order {
        flows.push((p, peer(None, Duration::ZERO).await));
    }
    let mut config = fixture.config(Protocol::Anchor, carrier);
    config.resources.congestion = congestion;
    config.resources.window_bytes = ceiling;
    config.resources.buffer_bytes = trial.pool;
    let mut case = json!({"carrier":format!("{carrier:?}"),"configured_window_bytes":ceiling,
        "set":trial.set,"mode":trial.mode,"cycle":trial.round+1,"pool":trial.pool,
        "target_family":"ipv4","ingress_family":"ipv4",
        "client_quinn":(carrier == Carrier::H3).then_some(config.resources.congestion),
        "server_quinn":(carrier == Carrier::H3).then_some(fixture.server_config.resources.congestion)});
    let mut relay = None;
    let mut stats = None;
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
                "payload_bytes_per_active_direction":payload(), "seconds":seconds,
                "application_mbps_per_active_direction":mbps(seconds)})
            );
        }
    } else {
        case["scope"] = json!("loopback QUIC without added delay");
        case["quinn_congestion"] = json!(congestion);
        if trial.set == "path" {
            let path = relay::Path {
                delay: Duration::from_millis(rtt / 2),
                jitter: Duration::from_millis(if trial.mode == "delay" { 0 } else { 3 }),
                loss_interval: (trial.mode == "loss").then_some(197),
            };
            case["scope"] = json!("delayed loopback QUIC");
            case["configured_relay_rtt_ms"] = json!(rtt);
            case["jitter_ms"] = json!(path.jitter.as_millis());
            case["loss_interval"] = json!(path.loss_interval);
            let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = socket.local_addr().unwrap();
            let counters = Arc::new(relay::Stats::default());
            let task = tokio::spawn(relay::run(
                socket,
                fixture.server.addresses[0],
                counters.clone(),
                path,
            ));
            stats = Some(counters);
            config.nodes[0].port = address.port();
            relay = Some(Peer { address, task });
        }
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
    let measure = async {
        for direction in [Direction::Echo, Direction::Upload, Direction::Download] {
            if trial.set == "pair" && direction != Direction::Download {
                continue;
            }
            if trial.set != "large" || trial.round == 0 {
                for single in flows.chunks(1) {
                    run_group(
                        &fixture,
                        &client,
                        &case,
                        single,
                        direction,
                        stats.as_deref(),
                    )
                    .await;
                }
            }
            if matches!(trial.set, "" | "full" | "large" | "path") {
                run_group(
                    &fixture,
                    &client,
                    &case,
                    &flows,
                    direction,
                    stats.as_deref(),
                )
                .await;
            }
        }
    };
    if let Some(relay) = relay.as_mut() {
        tokio::select! {
            biased;
            result = &mut relay.task => panic!("relay exited before completion: {result:?} case={case} progress={:?}", stats.as_deref().map(relay::Stats::view)),
            () = measure => {}
        }
        assert!(
            !relay.task.is_finished(),
            "relay exited: {case} {:?}",
            stats.as_deref().map(relay::Stats::view)
        );
    } else {
        measure.await;
    }
    drop(client);
    drop(relay);
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn late_reply_to_closed_client_does_not_terminate_the_next_path() {
    use tokio::net::UdpSocket;
    timeout(Duration::from_secs(4), async {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let stats = Arc::new(relay::Stats::default());
        let task = tokio::spawn(relay::run(
            socket,
            server.local_addr().unwrap(),
            stats.clone(),
            relay::Path {
                delay: Duration::from_millis(5),
                ..Default::default()
            },
        ));
        let first = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let second = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        first.send_to(b"first", address).await.unwrap();
        let mut bytes = [0; 32];
        let (n, sender) = server.recv_from(&mut bytes).await.unwrap();
        assert_eq!(&bytes[..n], b"first");
        drop(first);
        server.send_to(b"late", sender).await.unwrap();
        while stats.view()["returned"] == 0 {
            assert!(!task.is_finished(), "{}", stats.view());
            tokio::task::yield_now().await;
        }
        second.send_to(b"second", address).await.unwrap();
        let (n, other) = server.recv_from(&mut bytes).await.unwrap();
        assert_ne!(sender, other);
        assert_eq!(&bytes[..n], b"second");
        server.send_to(b"exact", other).await.unwrap();
        let (n, from) = second.recv_from(&mut bytes).await.unwrap();
        assert_eq!(from, address);
        assert_eq!(&bytes[..n], b"exact");
        let view = stats.view();
        assert_eq!(view["received"], json!([2, 2]));
        assert_eq!(view["forwarded"], 4);
        assert!(view["first_error"].is_null());
        assert!(!task.is_finished());
        task.abort();
        eprintln!("closed client relay {view}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_returns_a_real_socket_error_without_waiting_for_the_business_timeout() {
    use tokio::net::UdpSocket;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let stats = Arc::new(relay::Stats::default());
    // The fixture's upstream socket is IPv4. An IPv6 peer must fail at connect.
    let task = tokio::spawn(relay::run(
        socket,
        "[::1]:443".parse().unwrap(),
        stats.clone(),
        Default::default(),
    ));
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.send_to(b"one", address).await.unwrap();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    let view = stats.view();
    assert_eq!(view["first_error"]["stage"], "connect-server-path");
    assert!(view["first_error"]["os_code"].is_number());
    assert_eq!(view["forwarded"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in local credit and fairness experiment; run with --ignored --nocapture"]
async fn five_protocol_windows_and_competition() {
    if let Ok(selected) = std::env::var("PASSGO_EXPERIMENT_AUDIT") {
        if matches!(selected.as_str(), "path" | "large") {
            let rounds = std::env::var("PASSGO_EXPERIMENT_ROUNDS")
                .map_or(3, |s| s.parse::<usize>().unwrap());
            for round in 0..rounds {
                let cases: &[(_, _, _)] = if selected == "path" {
                    &[
                        ("delay", 20, 0),
                        ("jitter", 20, 0),
                        ("loss", 20, 0),
                        ("constrained", 20, 4 << 20),
                    ]
                } else {
                    &[("auto", 0, 0)]
                };
                for &(mode, rtt, pool) in cases {
                    let trial = Trial {
                        set: if selected == "path" { "path" } else { "large" },
                        mode,
                        round,
                        pool,
                    };
                    timeout(
                        Duration::from_secs(600),
                        run_case(Carrier::H3, rtt, Congestion::Cubic, 0, trial),
                    )
                    .await
                    .expect("extended deadline");
                }
            }
            return;
        }
        assert!(matches!(
            selected.as_str(),
            "all" | "main" | "pair" | "full" | "smoke"
        ));
        for (set, rounds) in [("main", 10), ("full", 6), ("pair", 6)] {
            if selected != "all" && selected != set && selected != "smoke" {
                continue;
            }
            for round in 0..if selected == "smoke" { 1 } else { rounds } {
                for (mode, window, pool) in [
                    ("auto", 0, 0),
                    ("manual512", 512 << 10, 0),
                    ("shared4", 0, 4 << 20),
                    ("manual2m", 2 << 20, 0),
                ] {
                    if set != "main" && matches!(mode, "shared4" | "manual2m") {
                        continue;
                    }
                    let trial = Trial {
                        set,
                        mode,
                        round,
                        pool,
                    };
                    timeout(
                        Duration::from_secs(180),
                        run_case(Carrier::H3, 0, Congestion::Cubic, window, trial),
                    )
                    .await
                    .expect("audit deadline");
                }
            }
        }
        return;
    }
    let ceiling = std::env::var("PASSGO_EXPERIMENT_WINDOW")
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    let congestion = std::env::var("PASSGO_EXPERIMENT_QUINN")
        .map(|s| serde_json::from_value::<Congestion>(json!(s)).unwrap())
        .unwrap_or_default();
    for (carrier, rtt) in [(Carrier::H2, 20), (Carrier::H2, 100), (Carrier::H3, 0)] {
        timeout(
            Duration::from_secs(120),
            run_case(carrier, rtt, congestion, ceiling, Trial::default()),
        )
        .await
        .expect("loopback experiment deadline");
    }
}
