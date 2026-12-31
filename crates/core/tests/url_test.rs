#![allow(clippy::unwrap_used)]
mod support;

use passgo_control::Command;
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
    config::{ClientConfig, Strategy, UrlTestConfig},
};
use passgo_protocol::{Error as Reject, Protocol, Target};
use passgo_transport::Carrier;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

struct ProbeServer {
    config: UrlTestConfig,
    count: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    delay: Arc<AtomicU64>,
    task: JoinHandle<()>,
}

impl ProbeServer {
    async fn start(status: u16) -> Self {
        Self::with_shutdown(status, 0, Duration::ZERO).await
    }
    async fn with_shutdown(status: u16, tail: usize, linger: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = toml::from_str(&format!(
            "url='http://{address}/check?group=1'\ntolerance_ms=0"
        ))
        .unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let delay = Arc::new(AtomicU64::new(0));
        let requests = count.clone();
        let max_active = peak.clone();
        let delay_ms = delay.clone();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let requests = requests.clone();
                let (peak, active) = (max_active.clone(), active.clone());
                let delay = delay_ms.load(SeqCst);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    assert_eq!(line, "HEAD /check?group=1 HTTP/1.1\r\n");
                    loop {
                        line.clear();
                        assert!(reader.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    requests.fetch_add(1, SeqCst);
                    peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
                    sleep(Duration::from_millis(delay)).await;
                    active.fetch_sub(1, SeqCst);
                    let response = format!("HTTP/1.1 {status} Test\r\nContent-Length: 0\r\n\r\n");
                    let _ = reader.get_mut().write_all(response.as_bytes()).await;
                    if tail > 0 {
                        let _ = reader.get_mut().write_all(&vec![0; tail]).await;
                    }
                    if !linger.is_zero() {
                        sleep(linger).await;
                    }
                });
            }
        });
        Self {
            config,
            count,
            peak,
            delay,
            task,
        }
    }
}
impl Drop for ProbeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn target() -> (TcpListener, Target) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    (listener, target)
}
async fn expect_connections(listener: &TcpListener, count: usize) {
    for _ in 0..count {
        timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(
        timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err()
    );
}
fn client(mut config: ClientConfig, token: &str, probe: &ProbeServer) -> Arc<Client> {
    config.url_test = Some(probe.config.clone());
    let token = token.to_owned();
    Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_head_completes_without_server_reset_on_every_path() {
    let f = support::Fixture::new(false).await;
    let mut events = f.server.server.subscribe_event_log();
    let probe = ProbeServer::start(204).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let client = client(f.config(protocol, carrier), &f.token, &probe);
            let snapshot = client.snapshot();
            let response = client
                .command(Command::TestNode {
                    expected_instance: snapshot.instance,
                    expected_generation: snapshot.generation,
                    name: snapshot.nodes[0].clone(),
                    protocol: format!("{protocol:?}").to_ascii_lowercase(),
                })
                .await;
            let result = response.probe.expect("fresh HEAD measurement");
            assert!(!result.cached);
            assert_eq!(result.carrier, format!("{carrier:?}"));
            if let Ok(event) = timeout(Duration::from_millis(100), events.recv()).await {
                panic!("{protocol:?}/{carrier:?}: {}", event.unwrap().reason);
            }
        }
    }
    assert_eq!(probe.count.load(SeqCst), Protocol::ALL.len() * 2);
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smallest_client_buffer_budget_completes_anchor_head_on_both_carriers() {
    let f = support::Fixture::new(false).await;
    let mut events = f.server.server.subscribe_event_log();
    let probe = ProbeServer::start(204).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        let mut config = f.config(Protocol::Anchor, carrier);
        config.resources.buffer_bytes = 4 * 1024 * 1024;
        config.resources.flows = 1;
        config.resources.pending = Some(0);
        let client = client(config, &f.token, &probe);
        let snapshot = client.snapshot();
        let response = client
            .command(Command::TestNode {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
                name: snapshot.nodes[0].clone(),
                protocol: "anchor".into(),
            })
            .await;
        assert!(
            response.probe.is_some(),
            "{carrier:?}: {:?}",
            response.error
        );
        if let Ok(event) = timeout(Duration::from_millis(100), events.recv()).await {
            panic!("{carrier:?}: {}", event.unwrap().reason);
        }
    }
    assert_eq!(probe.count.load(SeqCst), 2);
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_head_releases_anchor_target_before_lease_expiry() {
    let f = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        let (listener, target) = target().await;
        let mut config = f.config(Protocol::Anchor, carrier);
        config.url_test =
            Some(toml::from_str(&format!("url='http://127.0.0.1:{}/check'", target.port)).unwrap());
        let token = f.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let target_closed = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            reader.read(&mut [0u8; 1]).await
        });
        let snapshot = client.snapshot();
        let response = client
            .command(Command::TestNode {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
                name: snapshot.nodes[0].clone(),
                protocol: "anchor".into(),
            })
            .await;
        assert_eq!(response.error.as_deref(), Some("PROBE_UNAVAILABLE"));
        // A detached Anchor would retain this socket for its 15-second lease.
        let closed = timeout(Duration::from_secs(2), target_closed)
            .await
            .unwrap_or_else(|_| {
                panic!("{carrier:?}: failed HEAD did not promptly release the target")
            })
            .unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)), "{carrier:?}");
    }
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_shutdown_bounds_excess_bytes_and_unresponsive_peers() {
    let f = support::Fixture::new(false).await;
    for (tail, linger) in [(8192, Duration::ZERO), (0, Duration::from_secs(10))] {
        let probe = ProbeServer::with_shutdown(204, tail, linger).await;
        let client = client(f.config(Protocol::Quota, Carrier::H2), &f.token, &probe);
        let snapshot = client.snapshot();
        let result = timeout(
            Duration::from_secs(5),
            client.command(Command::TestNode {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
                name: snapshot.nodes[0].clone(),
                protocol: "quota".into(),
            }),
        )
        .await
        .expect("bounded shutdown");
        assert!(result.probe.is_none());
        assert!(result.error.is_some());
        assert_eq!(probe.count.load(SeqCst), 1);
    }
    f.server.shutdown().await;
}

async fn slow_path(upstream: SocketAddr) -> (u16, JoinHandle<()>) {
    let (listener, local) = target().await;
    let task = tokio::spawn(async move {
        loop {
            let (mut inbound, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                sleep(Duration::from_millis(450)).await;
                if let Ok(mut outbound) = TcpStream::connect(upstream).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    });
    (local.port, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_urltest_selects_fast_peer_and_coalesces_across_flows() {
    let f = support::Fixture::new(false).await;
    let second = support::Fixture::new(false).await;
    let probe = ProbeServer::start(204).await;
    let (port, relay) = slow_path(f.server.addresses[0]).await;
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.node_strategy = Strategy::UrlTest;
    config.nodes[0].name = "slow".into();
    config.nodes[0].port = port;
    let mut fast = second.config(Protocol::Quota, Carrier::H2).nodes.remove(0);
    fast.name = "fast".into();
    fast.token_env = "FAST_TOKEN".into();
    config.nodes.push(fast);
    config.node_strategy = Strategy::Manual;
    config.proxy_groups = vec![passgo_core::config::NodeGroup {
        name: "daily".into(),
        strategy: Strategy::UrlTest,
        proxies: vec!["slow".into(), "fast".into()],
        selected: None,
    }];
    config.rules = vec![toml::from_str("name='daily'\naction='proxy'\nnode='daily'").unwrap()];
    config.url_test = Some(probe.config.clone());
    let (slow_token, fast_token) = (f.token.clone(), second.token.clone());
    let client = Client::with_credentials(
        config,
        Arc::new(move |key| {
            Some(
                if key == "FAST_TOKEN" {
                    &fast_token
                } else {
                    &slow_token
                }
                .clone(),
            )
        }),
    )
    .unwrap();
    let (a, ta) = target().await;
    let (b, tb) = target().await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(probe.count.load(SeqCst), 0);
    let (one, two) = tokio::join!(
        client.open_tcp(ta.clone(), FlowOptions::tcp()),
        client.open_tcp(tb, FlowOptions::tcp())
    );
    let (_one, _two) = (one.unwrap(), two.unwrap());
    assert_eq!(client.snapshot().flows.len(), 2);
    assert!(
        client
            .snapshot()
            .flows
            .iter()
            .all(|flow| flow.node == "fast")
    );
    assert_eq!(probe.count.load(SeqCst), 2);
    assert!(
        client
            .snapshot()
            .url_test
            .unwrap()
            .samples
            .iter()
            .all(|s| s.source == "新业务按需测量")
    );
    let snapshot = client.snapshot();
    let cached = client
        .command(Command::TestNode {
            expected_instance: snapshot.instance,
            expected_generation: snapshot.generation,
            name: "fast".into(),
            protocol: "quota".into(),
        })
        .await
        .probe
        .unwrap();
    assert!(cached.cached);
    assert_eq!(
        cached.source, "新业务按需测量",
        "reading a cached probe must not relabel its origin"
    );
    expect_connections(&a, 1).await;
    expect_connections(&b, 1).await;
    let _cached = client
        .open_tcp(ta.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    assert_eq!(probe.count.load(SeqCst), 2);
    client.network_changed().await.unwrap();
    assert_eq!(client.snapshot().flows.len(), 3);
    let _fresh = client.open_tcp(ta, FlowOptions::tcp()).await.unwrap();
    assert_eq!(probe.count.load(SeqCst), 4);
    expect_connections(&a, 2).await;
    relay.abort();
    f.server.shutdown().await;
    second.server.shutdown().await;
}

#[tokio::test]
async fn explicit_node_test_uses_one_path_and_keeps_group_selection() {
    let f = support::Fixture::new(false).await;
    let probe = ProbeServer::start(204).await;
    let client = client(f.config(Protocol::Quota, Carrier::H2), &f.token, &probe);
    let initial = client.snapshot();
    let request = |generation, name: String, protocol: &str| Command::TestNode {
        expected_instance: client.snapshot().instance,
        expected_generation: generation,
        name,
        protocol: protocol.into(),
    };
    for (generation, node, p, code) in [
        (0, initial.nodes[0].clone(), "quota", "CONFLICT"),
        (initial.generation, "missing".into(), "quota", "NODE"),
        (
            initial.generation,
            initial.nodes[0].clone(),
            "folio",
            "PROTOCOL",
        ),
    ] {
        assert_eq!(
            client
                .command(request(generation, node, p))
                .await
                .error
                .as_deref(),
            Some(code)
        );
    }
    assert_eq!(probe.count.load(SeqCst), 0);
    for attempt in 0..2 {
        let response = client
            .command(request(
                initial.generation,
                initial.nodes[0].clone(),
                "quota",
            ))
            .await;
        let result = response.probe.unwrap();
        assert_eq!(result.cached, attempt > 0);
        assert_eq!(result.source, "显式测量");
        if attempt == 0 {
            assert_eq!(result.age_ms, 0);
        }
        assert_eq!(result.node, initial.nodes[0]);
        assert_eq!(
            (result.protocol.as_str(), result.carrier.as_str()),
            ("Quota", "H2")
        );
        let snapshot = response.snapshot.unwrap();
        assert_eq!(snapshot.generation, initial.generation);
        assert_eq!(snapshot.protocol_strategy, initial.protocol_strategy);
        assert!(snapshot.flows.is_empty());
    }
    assert_eq!(probe.count.load(SeqCst), 1);
    let changed = client
        .command(Command::UploadLimit {
            expected_instance: initial.instance.clone(),
            expected_generation: initial.generation,
            bytes_per_second: 1_000_000,
        })
        .await
        .snapshot
        .expect("budget changed");
    let cached = client
        .command(request(
            changed.generation,
            initial.nodes[0].clone(),
            "quota",
        ))
        .await
        .probe
        .expect("cached measurement");
    assert!(cached.cached);
    assert_eq!(
        probe.count.load(SeqCst),
        1,
        "budget changes must not trigger a new probe"
    );
    f.server.shutdown().await;
}

#[tokio::test]
async fn protocol_urltest_compares_paths_and_respects_tolerance() {
    let f = support::Fixture::new(false).await;
    for (tolerance, expected) in [(0, "Folio"), (5000, "Quota")] {
        let mut probe = ProbeServer::start(200).await;
        probe.config.tolerance_ms = tolerance;
        let (first, pinned) = target().await;
        let (second, unpinned) = target().await;
        let mut config = f.config(Protocol::Quota, Carrier::H2);
        config.protocol_strategy = Strategy::UrlTest;
        config.protocols.push(Protocol::Folio);
        config.rules.push(
            toml::from_str(&format!(
                "name='pin'\naction='proxy'\nprotocol='quota'\nports=[{}]",
                pinned.port
            ))
            .unwrap(),
        );
        let client = client(config, &f.token, &probe);
        probe.delay.store(400, SeqCst);
        let _pinned = client.open_tcp(pinned, FlowOptions::tcp()).await.unwrap();
        assert_eq!(client.snapshot().flows[0].protocol, "Quota");
        assert_eq!(probe.count.load(SeqCst), 1);
        probe.delay.store(0, SeqCst);
        let _next = client.open_tcp(unpinned, FlowOptions::tcp()).await.unwrap();
        let flows = client.snapshot().flows;
        assert_eq!(flows[0].protocol, "Quota");
        assert_eq!(flows[1].protocol, expected);
        assert_eq!(probe.count.load(SeqCst), 2);
        expect_connections(&first, 1).await;
        expect_connections(&second, 1).await;
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn failed_and_rejected_probe_urls_produce_zero_business_opens() {
    let f = support::Fixture::new(false).await;
    let (business, destination) = target().await;
    for action in ["proxy", "direct", "reject"] {
        let probe = ProbeServer::start(503).await;
        let mut config = f.config(Protocol::Anchor, Carrier::H2);
        config.protocols.push(Protocol::Folio);
        config.protocol_strategy = Strategy::UrlTest;
        config.rules.push(
            toml::from_str(&format!(
                "name='probe'\naction='{action}'\nports=[{}]",
                probe.config.url.target().port
            ))
            .unwrap(),
        );
        let client = client(config, &f.token, &probe);
        for _ in 0..2 {
            let error = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .err()
                .unwrap();
            let expected = if action == "proxy" {
                Reject::ModeUnavailable
            } else {
                Reject::Denied
            };
            assert!(matches!(error, Error::Protocol(e) if e == expected));
            let view = client.snapshot().url_test.unwrap();
            assert!(
                view.samples
                    .iter()
                    .all(|sample| sample.fresh && sample.delay_ms.is_none())
            );
            assert!(view.samples.iter().all(|sample| if action == "proxy" {
                sample.reason == "HTTP_FAILED"
            } else {
                sample.reason.starts_with("TERMINAL_")
            }));
        }
        assert_eq!(
            probe.count.load(SeqCst),
            if action == "proxy" { 2 } else { 0 }
        );
    }
    expect_connections(&business, 0).await;
    f.server.shutdown().await;
}

#[tokio::test]
async fn expires_on_demand_and_bounds_concurrent_measurements() {
    let f = support::Fixture::new(false).await;
    let mut probe = ProbeServer::start(204).await;
    probe.config.interval_secs = 10;
    probe.delay.store(150, SeqCst);
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.node_strategy = Strategy::UrlTest;
    config.nodes = (0..6)
        .map(|i| {
            let mut node = config.nodes[0].clone();
            node.name = format!("candidate-{i}");
            node
        })
        .collect();
    let client = client(config, &f.token, &probe);
    let (listener, business) = target().await;
    let _first = client
        .open_tcp(business.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    assert_eq!(probe.count.load(SeqCst), 6);
    assert!((2..=4).contains(&probe.peak.load(SeqCst)));
    let observed = client.snapshot().url_test.unwrap();
    assert_eq!(observed.total, 6);
    assert!(
        observed
            .samples
            .iter()
            .all(|sample| sample.fresh && sample.delay_ms.is_some())
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    assert_eq!(probe.count.load(SeqCst), 6);
    for _ in 0..4 {
        assert!(
            client
                .snapshot()
                .url_test
                .unwrap()
                .samples
                .iter()
                .all(|sample| !sample.fresh)
        );
    }
    assert_eq!(
        probe.count.load(SeqCst),
        6,
        "telemetry must not generate idle probes"
    );
    let _next = client.open_tcp(business, FlowOptions::tcp()).await.unwrap();
    assert_eq!(probe.count.load(SeqCst), 12);
    expect_connections(&listener, 2).await;
    f.server.shutdown().await;
}

#[tokio::test]
async fn node_test_preserves_protocol_fallback_for_native_udp() {
    use tokio::net::UdpSocket;
    let f = support::Fixture::new(false).await;
    let probe = ProbeServer::start(200).await;
    let mut config = f.config(Protocol::Anchor, Carrier::H3);
    config.node_strategy = Strategy::UrlTest;
    config.protocol_strategy = Strategy::Fallback;
    config.protocols.push(Protocol::Quota);
    config.rules.push(
        toml::from_str(&format!(
            "name='probe-only'\naction='proxy'\nprotocol='quota'\nports=[{}]",
            probe.config.url.target().port
        ))
        .unwrap(),
    );
    let client = client(config, &f.token, &probe);
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    // The probe port is TCP. Ensure our UDP business port is outside its pinning rule.
    let socket = if port == probe.config.url.target().port {
        UdpSocket::bind("127.0.0.1:0").await.unwrap()
    } else {
        socket
    };
    let target = Target::new("127.0.0.1", socket.local_addr().unwrap().port()).unwrap();
    let mut flow = client
        .open_udp(target, FlowOptions::udp(true))
        .await
        .unwrap();
    assert_eq!(client.snapshot().flows[0].protocol, "Anchor");
    assert_eq!(probe.count.load(SeqCst), 1);
    flow.send(bytes::Bytes::from_static(b"only")).await.unwrap();
    let mut buffer = [0; 16];
    let (n, peer) = timeout(Duration::from_secs(2), socket.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buffer[..n], b"only");
    socket.send_to(&buffer[..n], peer).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), flow.recv())
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"only"
    );
    flow.close().await;
    f.server.shutdown().await;
}

#[tokio::test]
async fn both_groups_reject_missing_url_atomically() {
    let f = support::Fixture::new(false).await;
    let client = f.client(Protocol::Anchor, Carrier::H2);
    let old = client.snapshot();
    for command in [
        Command::SelectNode {
            expected_instance: client.snapshot().instance,
            expected_generation: old.generation,
            name: old.nodes[0].clone(),
            strategy: "urltest".into(),
        },
        Command::Select {
            expected_instance: client.snapshot().instance,
            expected_generation: old.generation,
            protocol: "quota".into(),
            strategy: "urltest".into(),
        },
    ] {
        assert_eq!(
            client.command(command).await.error.as_deref(),
            Some("URLTEST_CONFIG_REQUIRED")
        );
        let actual = client.snapshot();
        assert_eq!(actual.generation, old.generation);
        assert_eq!(actual.protocol_order, old.protocol_order);
        assert_eq!(actual.node_strategy, old.node_strategy);
        assert_eq!(actual.protocol_strategy, old.protocol_strategy);
    }
    f.server.shutdown().await;
}
