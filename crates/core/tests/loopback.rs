#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

async fn tcp_roundtrip(
    f: &support::Fixture,
    p: Protocol,
    carrier: Carrier,
    target_v6: bool,
    repair: bool,
) {
    let listener = TcpListener::bind(if target_v6 { "[::1]:0" } else { "127.0.0.1:0" })
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let (mut r, mut w) = s.split();
        tokio::io::copy(&mut r, &mut w).await.unwrap();
        w.shutdown().await.unwrap();
    });
    let client = f.client(p, carrier);
    let mut options = FlowOptions::tcp();
    options.repair = repair;
    options.require_repair = repair;
    let tunnel = client
        .open_tcp(
            Target::new(addr.ip().to_string(), addr.port()).unwrap(),
            options,
        )
        .await
        .unwrap();
    let (a, b) = tokio::io::duplex(4096);
    let flow = tokio::spawn(tunnel.forward_io(Box::new(b)));
    let (mut reader, mut writer) = tokio::io::split(a);
    let payload: Vec<u8> = (0..262_193).map(|n| (n % 251) as u8).collect();
    let expected = payload.clone();
    let send = tokio::spawn(async move {
        writer.write_all(&payload).await.unwrap();
        writer.shutdown().await.unwrap();
    });
    let mut received = Vec::new();
    if tokio::time::timeout(Duration::from_secs(10), reader.read_to_end(&mut received))
        .await
        .is_err()
    {
        let snapshot = client.snapshot();
        let flow_finished = flow.is_finished();
        flow.abort();
        send.abort();
        echo.abort();
        // Drop the current wait guard before reading diagnostics, so a pending
        // window, budget or transport wait is included in the failure evidence.
        let _ = flow.await;
        let pressure = serde_json::to_string(&client.budget.backpressure()).unwrap();
        panic!(
            "TCP receive stalled {p:?}/{carrier:?}: received={} upload={} download={} flow_finished={} budget={} backpressure={pressure}",
            received.len(),
            snapshot.application_upload_bytes,
            snapshot.application_download_bytes,
            flow_finished,
            snapshot.upload_bytes
        );
    }
    assert_eq!(received, expected, "TCP {p:?}/{carrier:?}/repair={repair}");
    send.await.unwrap();
    flow.await.unwrap().unwrap();
    echo.await.unwrap();
}
async fn udp_roundtrip(f: &support::Fixture, p: Protocol, carrier: Carrier, target_v6: bool) {
    let socket = UdpSocket::bind(if target_v6 { "[::1]:0" } else { "127.0.0.1:0" })
        .await
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let mut b = [0u8; 65536];
        for _ in 0..3 {
            let (n, peer) = socket.recv_from(&mut b).await.unwrap();
            socket.send_to(&b[..n], peer).await.unwrap();
        }
    });
    let client = f.client(p, carrier);
    let mut flow = client
        .open_udp(
            Target::new(addr.ip().to_string(), addr.port()).unwrap(),
            FlowOptions::udp(carrier == Carrier::H3),
        )
        .await
        .unwrap();
    for data in [vec![], vec![23], vec![42; 700]] {
        flow.send(data.clone().into()).await.unwrap();
        assert_eq!(flow.recv().await.unwrap().as_ref(), data);
    }
    flow.close().await;
    echo.await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_protocols_both_carriers_and_address_families() {
    for node_v6 in [false, true] {
        let f = support::Fixture::new(node_v6).await;
        for carrier in [Carrier::H2, Carrier::H3] {
            for p in Protocol::ALL {
                for target_v6 in [false, true] {
                    eprintln!("case node_v6={node_v6} {p:?}/{carrier:?} target_v6={target_v6}");
                    tokio::time::timeout(
                        Duration::from_secs(20),
                        tcp_roundtrip(&f, p, carrier, target_v6, false),
                    )
                    .await
                    .expect("TCP timed out");
                    tokio::time::timeout(
                        Duration::from_secs(10),
                        udp_roundtrip(&f, p, carrier, target_v6),
                    )
                    .await
                    .expect("UDP timed out");
                }
            }
        }
        tokio::time::timeout(
            Duration::from_secs(20),
            tcp_roundtrip(&f, Protocol::Folio, Carrier::H3, node_v6, true),
        )
        .await
        .expect("Folio repair timed out");
        f.server.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_datagrams_are_isolated_across_nonzero_request_ids() {
    let f = support::Fixture::new(false).await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let mut b = [0; 2048];
        for _ in 0..60 {
            let (n, p) = socket.recv_from(&mut b).await.unwrap();
            socket.send_to(&b[..n], p).await.unwrap();
        }
    });
    let client = f.client(Protocol::Anchor, Carrier::H3);
    let mut flows = Vec::new();
    for _ in 0..6 {
        flows.push(
            client
                .open_udp(
                    Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                    FlowOptions::udp(true),
                )
                .await
                .unwrap(),
        );
    }
    for iteration in 0..10 {
        for (id, flow) in flows.iter_mut().enumerate() {
            let b = vec![id as u8, iteration];
            flow.send(b.clone().into()).await.unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(3), flow.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.as_ref(), b);
        }
    }
    for flow in flows {
        flow.close().await;
    }
    echo.await.unwrap();
    f.server.shutdown().await;
}

async fn h2_only(f: &support::Fixture) -> (UdpSocket, tokio::task::JoinHandle<()>) {
    let (relay, udp_blackhole) = support::tcp_udp_pair().await;
    let server_addr = f.server.addresses[0];
    let relay_task = tokio::spawn(async move {
        let mut sessions = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                a=relay.accept()=>{let(mut incoming,_)=a.unwrap(); sessions.spawn(async move {let mut outgoing=tokio::net::TcpStream::connect(server_addr).await.unwrap(); let _=tokio::io::copy_bidirectional(&mut incoming,&mut outgoing).await;});},
                Some(_)=sessions.join_next(),if !sessions.is_empty()=>{}
            }
        }
    });
    (udp_blackhole, relay_task)
}

fn auto_client(f: &support::Fixture, port: u16) -> std::sync::Arc<passgo_core::client::Client> {
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].port = port;
    config.protocol_strategy = passgo_core::config::Strategy::Auto;
    config.carriers = vec![Carrier::H2, Carrier::H3];
    config.default_udp_mode = Some(passgo_protocol::Mode::StreamDgram);
    let token = f.token.clone();
    passgo_core::client::Client::with_credentials(
        config,
        std::sync::Arc::new(move |_| Some(token.clone())),
    )
    .unwrap()
}

#[tokio::test]
async fn auto_bootstrap_uses_responsive_h3_after_h2_success() {
    let f = support::Fixture::new(false).await;
    let client = auto_client(&f, f.server.addresses[0].port());
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    for expected in ["H2", "H3"] {
        let flow = client
            .open_udp(target.clone(), FlowOptions::udp(false))
            .await
            .unwrap();
        assert!(
            client
                .snapshot()
                .flows
                .iter()
                .any(|f| f.carrier == expected && f.mode == "stream-dgram")
        );
        flow.close().await;
    }
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_bootstrap_does_not_spend_the_entire_reliable_udp_deadline_on_silent_h3() {
    let f = support::Fixture::new(false).await;
    let (blackhole, relay) = h2_only(&f).await;
    let client = auto_client(&f, blackhole.local_addr().unwrap().port());
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    let mut buf = [0; 2048];
    for i in 1..=2 {
        let started = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut flow = client
                .open_udp(target.clone(), FlowOptions::udp(false))
                .await
                .unwrap();
            assert!(
                client
                    .snapshot()
                    .flows
                    .iter()
                    .any(|f| f.carrier == "H2" && f.mode == "stream-dgram")
            );
            flow.send(vec![i; 128].into()).await.unwrap();
            let (len, sender) = peer.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..len], &[i; 128]);
            peer.send_to(&buf[..len], sender).await.unwrap();
            assert_eq!(flow.recv().await.unwrap().as_ref(), &[i; 128]);
            flow.close().await;
        })
        .await
        .unwrap_or_else(|_| panic!("reliable UDP association {i} stalled during Auto bootstrap"));
        eprintln!("reliable UDP association {i}: {:?}", started.elapsed());
    }
    assert!(
        blackhole.try_recv_from(&mut buf).is_ok(),
        "Auto must still sample H3"
    );
    assert_eq!(
        peer.try_recv_from(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    relay.abort();
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_udp_falls_back_to_h2_but_native_only_fails() {
    let f = support::Fixture::new(false).await;
    let (blackhole, relay_task) = h2_only(&f).await;
    let addr = blackhole.local_addr().unwrap();
    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = echo.local_addr().unwrap();
    let echo_task = tokio::spawn(async move {
        let (mut s, _) = echo.accept().await.unwrap();
        s.write_all(b"tcp-survives").await.unwrap();
        s.shutdown().await.unwrap();
    });
    let mut c = f.config(Protocol::Quota, Carrier::H3);
    c.carriers = vec![Carrier::H3, Carrier::H2];
    c.nodes[0].port = addr.port();
    let token = f.token.clone();
    let client = passgo_core::client::Client::with_credentials(
        c,
        std::sync::Arc::new(move |_| Some(token.clone())),
    )
    .unwrap();
    let tunnel = tokio::time::timeout(
        Duration::from_secs(12),
        client.open_tcp(
            Target::new(target.ip().to_string(), target.port()).unwrap(),
            FlowOptions::tcp(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(client.snapshot().flows[0].carrier, "H2");
    let (mut a, b) = tokio::io::duplex(1024);
    let flow = tokio::spawn(tunnel.forward_io(Box::new(b)));
    a.shutdown().await.unwrap();
    let mut b = Vec::new();
    a.read_to_end(&mut b).await.unwrap();
    assert_eq!(b, b"tcp-survives");
    flow.await.unwrap().unwrap();
    echo_task.await.unwrap();
    assert!(
        client
            .open_udp(Target::new("127.0.0.1", 9).unwrap(), FlowOptions::udp(true))
            .await
            .is_err()
    );
    relay_task.abort();
    f.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pinned_node_never_falls_back_to_another_available_node() {
    let fixture = support::Fixture::new(false).await;
    let unavailable = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = unavailable.local_addr().unwrap().port();
    drop(unavailable);
    let mut config = fixture.config(Protocol::Anchor, Carrier::H2);
    let mut pinned = config.nodes[0].clone();
    pinned.name = "pinned".into();
    pinned.port = port;
    config.nodes.push(pinned);
    config.node_strategy = passgo_core::config::Strategy::Fallback;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = target.local_addr().unwrap().port();
    config.rules.push(
        toml::from_str(&format!(
            "name='pin'\nports=[{target_port}]\naction='proxy'\nnode='pinned'"
        ))
        .unwrap(),
    );
    let token = fixture.token.clone();
    let client = passgo_core::client::Client::with_credentials(
        config,
        std::sync::Arc::new(move |_| Some(token.clone())),
    )
    .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        client.open_tcp(
            Target::new("127.0.0.1", target_port).unwrap(),
            FlowOptions::tcp(),
        ),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(client.snapshot().flows.is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quota_udp_expiry_includes_shared_budget_wait_on_both_carriers() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let fixture = support::Fixture::new(false).await;
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let mut config = fixture.config(Protocol::Quota, carrier);
        config.upload_bytes_per_second = 4096;
        let token = fixture.token.clone();
        let client = passgo_core::client::Client::with_credentials(
            config,
            std::sync::Arc::new(move |_| Some(token.clone())),
        )
        .unwrap();
        let mut options = FlowOptions::udp(carrier == Carrier::H3);
        options.queue_ms = 1;
        let flow = client
            .open_udp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                options,
            )
            .await
            .unwrap();
        // Consume the bounded idle burst, leaving a real shared-budget wait.
        client.budget.acquire(17 * 1024).await;
        let before = client.budget.metrics();
        flow.send(vec![0x5a; 900].into()).await.unwrap();
        let mut bytes = [0; 1024];
        assert!(
            tokio::time::timeout(Duration::from_millis(400), socket.recv_from(&mut bytes))
                .await
                .is_err(),
            "{carrier:?}"
        );
        let after = client.budget.metrics();
        assert_eq!(
            after.udp_expired_before_send,
            before.udp_expired_before_send + 1
        );
        assert_eq!(after.encoded_data_bytes, before.encoded_data_bytes);
        drop(flow);
        fixture.server.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmed_half_close_survives_peer_teardown() {
    let fixture = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let client = fixture.client(protocol, carrier);
            for iteration in 0..12 {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let peer = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    socket.write_all(b"final reply").await.unwrap();
                    socket.shutdown().await.unwrap();
                    let mut request = Vec::new();
                    socket.read_to_end(&mut request).await.unwrap();
                    assert!(request.is_empty());
                });
                let tunnel = client
                    .open_tcp(
                        Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                        FlowOptions::tcp(),
                    )
                    .await
                    .unwrap_or_else(|error| {
                        panic!("open {protocol:?}/{carrier:?}/{iteration}: {error:?}")
                    });
                let (mut local, core) = tokio::io::duplex(3);
                let forwarding = tokio::spawn(tunnel.forward_io(Box::new(core)));
                local.shutdown().await.unwrap();
                let mut response = Vec::new();
                tokio::time::timeout(Duration::from_secs(5), local.read_to_end(&mut response))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(response, b"final reply");
                let result = tokio::time::timeout(Duration::from_secs(5), forwarding)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    result.is_ok(),
                    "{protocol:?}/{carrier:?}/{iteration}: {result:?}"
                );
                peer.await.unwrap();
            }
        }
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disconnect_before_peer_fin_remains_an_error() {
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL.into_iter().filter(|p| !p.descriptor().resume) {
            let fixture = support::Fixture::new(false).await;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.write_all(b"partial").await.unwrap();
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(socket);
            });
            let client = fixture.client(protocol, carrier);
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let (mut local, core) = tokio::io::duplex(16);
            let forwarding = tokio::spawn(tunnel.forward_io(Box::new(core)));
            local.shutdown().await.unwrap();
            let mut data = [0; 7];
            tokio::time::timeout(Duration::from_secs(3), local.read_exact(&mut data))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&data, b"partial");
            fixture.server.shutdown().await;
            let result = tokio::time::timeout(Duration::from_secs(3), forwarding)
                .await
                .unwrap_or_else(|error| panic!("shutdown {protocol:?}/{carrier:?}: {error:?}"))
                .unwrap();
            assert!(
                result.is_err(),
                "premature close must fail: {protocol:?}/{carrier:?}"
            );
            peer.abort();
        }
    }
}
