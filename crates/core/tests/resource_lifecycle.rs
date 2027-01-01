//! Real peers verify shared admission, per-pool connection ownership and UDP termination.
#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::{Command, Strategy};
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
    config::NodeGroup,
    route::FlowMetadata,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use tokio_util::sync::CancellationToken;

async fn socks_request(proxy: std::net::SocketAddr, command: u8, port: u16) -> (TcpStream, u16) {
    let mut socket = TcpStream::connect(proxy).await.unwrap();
    socket.write_all(&[5, 1, 0]).await.unwrap();
    assert_eq!(socket.read_u16().await.unwrap(), 0x0500);
    let mut req = vec![5, command, 0, 1, 127, 0, 0, 1];
    req.extend_from_slice(&port.to_be_bytes());
    socket.write_all(&req).await.unwrap();
    let mut response = [0; 10];
    socket.read_exact(&mut response).await.unwrap();
    assert_eq!(&response[..4], &[5, 0, 0, 1]);
    (socket, u16::from_be_bytes([response[8], response[9]]))
}

#[tokio::test]
async fn established_socks_flows_return_setup_permits_and_expand_full_h3_after_refresh() {
    let f = support::Fixture::new(false).await;
    let mut config = f.config(Protocol::Quota, Carrier::H3);
    config.resources.streams = 32;
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(passgo_core::socks::serve(
        listener,
        client.clone(),
        cancel.clone(),
    ));
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port();
    let mut live = Vec::new();
    for index in 0..65 {
        if index == 32 {
            // The first H3 carrier is full and its capability sample expires.
            tokio::time::sleep(Duration::from_millis(5100)).await;
        }
        let (mut socket, _) =
            tokio::time::timeout(Duration::from_secs(4), socks_request(proxy, 1, port))
                .await
                .unwrap();
        let mut peer = target.accept().await.unwrap().0;
        socket.write_u8(index).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), peer.read_u8())
                .await
                .unwrap()
                .unwrap(),
            index
        );
        live.push((socket, peer));
    }
    let snapshot = client.snapshot();
    assert_eq!(snapshot.flows_total, 65);
    assert!(snapshot.resources.connections_used >= 3);
    assert!(client.try_admit_ingress().is_some());
    live[0].1.write_u8(123).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), live[0].0.read_u8())
            .await
            .unwrap()
            .unwrap(),
        123
    );
    cancel.cancel();
    task.await.unwrap().unwrap();
    drop(live);
    let released = client.snapshot().resources;
    assert_eq!(released.flow_buffer_used, released.connection_buffer_used);
    f.server.shutdown().await;
}

#[tokio::test]
async fn one_socks_udp_association_reaches_many_destinations_and_releases_queues() {
    let f = support::Fixture::new(false).await;
    let client = f.client(Protocol::Quota, Carrier::H2);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(passgo_core::socks::serve(
        listener,
        client.clone(),
        cancel.clone(),
    ));
    let (control, port) = socks_request(proxy, 3, 0).await;
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut peers = Vec::new();
    for index in 0..40 {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut packet = vec![0, 0, 0, 1, 127, 0, 0, 1];
        packet.extend_from_slice(&peer.local_addr().unwrap().port().to_be_bytes());
        packet.push(index);
        sender.send_to(&packet, ("127.0.0.1", port)).await.unwrap();
        let mut data = [0; 32];
        let (n, from) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut data))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&data[..n], &[index]);
        peer.send_to(&data[..n], from).await.unwrap();
        let n = tokio::time::timeout(Duration::from_secs(2), sender.recv(&mut data))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&data[..n], packet);
        peers.push(peer);
    }
    assert_eq!(client.snapshot().flows_total, 40);
    assert_eq!(client.snapshot().resources.udp_ingress.packets, 0);
    drop(control);
    tokio::time::timeout(Duration::from_secs(4), async {
        while client.snapshot().resources.flow_buffer_used > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}

#[tokio::test]
async fn negotiated_buffers_follow_replay_delivery_and_repair_requirements() {
    let f = support::Fixture::new(false).await;
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    let used = |protocol, native_only, repair| {
        let client = f.client(protocol, Carrier::H3);
        let target = target.clone();
        async move {
            let mut options = FlowOptions::udp(native_only);
            options.require_repair = repair;
            let flow = client.open_udp(target, options).await.unwrap();
            let view = client.snapshot();
            assert_eq!(view.flows[0].mode, "native-dgram");
            flow.close().await;
            let after = client.snapshot().resources;
            assert_eq!(after.flow_buffer_used, after.connection_buffer_used);
            view.resources.flow_buffer_used - view.resources.connection_buffer_used
        }
    };
    let quota = used(Protocol::Quota, false, false).await;
    let plain = used(Protocol::Folio, false, false).await;
    let repair = used(Protocol::Folio, false, true).await;
    assert_eq!(quota, plain);
    assert!(repair > plain);
    assert_eq!(used(Protocol::Anchor, true, false).await, quota);
    assert!(used(Protocol::Anchor, false, false).await > quota);
    f.server.shutdown().await;
}

#[tokio::test]
async fn default_identity_reuses_h2_beyond_old_stream_count_and_pages_all_flows() {
    let f = support::Fixture::new(false).await;
    let client = f.client(Protocol::Quota, Carrier::H2);
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    let mut flows = Vec::new();
    let mut sockets = Vec::new();
    let source = "[2001:db8::10]:12345".parse().unwrap();
    for _ in 0..40 {
        flows.push(
            client
                .open_tcp(
                    target.clone(),
                    FlowOptions::tcp().metadata(FlowMetadata {
                        application: Some("private-application".into()),
                        process: Some("private-process".into()),
                        ..FlowMetadata::ingress("tun", source)
                    }),
                )
                .await
                .unwrap(),
        );
        sockets.push(peer.accept().await.unwrap().0);
    }
    let snapshot = client.snapshot();
    assert_eq!(snapshot.resources.flows_used, 40);
    assert_eq!(snapshot.flows.len(), passgo_control::FLOW_PAGE_SIZE);
    assert_eq!(snapshot.flows_total, 40);
    assert!(snapshot.flows.iter().all(|flow| flow.endpoints.is_none()));
    assert!(
        client
            .flow_view(snapshot.flows[0].id)
            .unwrap()
            .endpoints
            .is_none()
    );
    let page = client
        .command(Command::FlowPage {
            expected_instance: snapshot.instance.clone(),
            expected_generation: snapshot.generation,
            after: None,
        })
        .await
        .flow_page
        .unwrap();
    let mut seen = std::collections::BTreeSet::new();
    let mut page = page;
    loop {
        assert!(!page.flows.is_empty());
        assert!(page.flows.len() <= passgo_control::FLOW_ENDPOINT_PAGE_SIZE);
        assert_eq!(page.health.active_flows, 40);
        let encoded = serde_json::to_string(&page).unwrap();
        assert!(!encoded.contains("private-application") && !encoded.contains("private-process"));
        for flow in &page.flows {
            assert!(seen.insert(flow.id), "pages must not repeat an active flow");
            let endpoints = flow.endpoints.as_ref().unwrap();
            assert_eq!(endpoints.target.host, target.host);
            assert_eq!(endpoints.target.port, target.port);
            assert_eq!(endpoints.source.as_ref().unwrap().host, "2001:db8::10");
            assert_eq!(endpoints.source.as_ref().unwrap().port, source.port());
            assert_eq!(endpoints.ingress.as_deref(), Some("tun"));
            assert_eq!(endpoints.network, "tcp");
            assert!(endpoints.connected_peer.is_none());
        }
        assert!(seen.len() <= 40);
        let Some(after) = page.next else { break };
        page = client
            .command(Command::FlowPage {
                expected_instance: snapshot.instance.clone(),
                expected_generation: snapshot.generation,
                after: Some(after),
            })
            .await
            .flow_page
            .unwrap();
    }
    assert_eq!(seen.len(), 40);
    assert_eq!(
        snapshot.resources.connections_used, 1,
        "the negotiated H2 settings allow forty requests on the same connection"
    );
    assert!(snapshot.resources.remote.is_none());
    let sampled = client
        .command(Command::Diagnostics {
            expected_instance: snapshot.instance,
            expected_generation: snapshot.generation,
        })
        .await;
    let sampled = sampled.snapshot.unwrap();
    assert!(sampled.flows.iter().all(|flow| flow.endpoints.is_none()));
    assert_eq!(
        sampled.resources.remote.unwrap().capacity.device_limit,
        None
    );
    let watched = client
        .command(Command::Watch {
            after_instance: "previous-instance".into(),
            after_sequence: 0,
        })
        .await
        .snapshot
        .unwrap();
    assert!(watched.flows.iter().all(|flow| flow.endpoints.is_none()));
    assert!(client.command(Command::Health).await.snapshot.is_none());
    drop((flows, sockets));
    f.server.shutdown().await;
}

#[tokio::test]
async fn explicit_connection_pages_report_only_successful_direct_socket_peers() {
    let f = support::Fixture::new(false).await;
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.rules = vec![toml::from_str("name='direct'\naction='direct'").unwrap()];
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let udp = UdpSocket::bind("[::1]:0").await.unwrap();
    let tcp_peer = tcp.local_addr().unwrap();
    let udp_peer = udp.local_addr().unwrap();
    let source = "192.0.2.10:23456".parse().unwrap();
    let tcp_flow = client
        .open_tcp(
            Target::new(tcp_peer.ip().to_string(), tcp_peer.port()).unwrap(),
            FlowOptions::tcp().metadata(FlowMetadata::ingress("socks", source)),
        )
        .await
        .unwrap();
    let socket = tcp.accept().await.unwrap().0;
    let udp_flow = client
        .open_udp(
            Target::new(udp_peer.ip().to_string(), udp_peer.port()).unwrap(),
            FlowOptions::udp(false).metadata(FlowMetadata::ingress("tun", source)),
        )
        .await
        .unwrap();
    let state = client.snapshot();
    assert!(state.flows.iter().all(|flow| flow.endpoints.is_none()));
    let page = client
        .command(Command::FlowPage {
            expected_instance: state.instance.clone(),
            expected_generation: state.generation,
            after: None,
        })
        .await
        .flow_page
        .unwrap();
    assert_eq!(page.flows.len(), 2);
    for (flow, peer, network, ingress) in [
        (&page.flows[0], tcp_peer, "tcp", "socks"),
        (&page.flows[1], udp_peer, "udp", "tun"),
    ] {
        let endpoints = flow.endpoints.as_ref().unwrap();
        assert_eq!(endpoints.target.host, peer.ip().to_string());
        assert_eq!(endpoints.target.port, peer.port());
        assert_eq!(
            endpoints.connected_peer.as_deref(),
            Some(peer.to_string().as_str())
        );
        assert_eq!(
            endpoints.source.as_ref().unwrap().host,
            source.ip().to_string()
        );
        assert_eq!(endpoints.source.as_ref().unwrap().port, source.port());
        assert_eq!(endpoints.network, network);
        assert_eq!(endpoints.ingress.as_deref(), Some(ingress));
    }
    udp_flow.close().await;
    drop((tcp_flow, socket));
    assert_eq!(client.snapshot().flows_total, 0);
    f.server.shutdown().await;
}

#[tokio::test]
async fn a_full_connection_expands_the_pool_and_active_requests_keep_their_owners() {
    let f = support::Fixture::new(false).await;
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.resources.streams = 1;
    config.nodes[0].name = "first".into();
    let mut second = config.nodes[0].clone();
    second.name = "second".into();
    config.nodes.push(second);
    config.proxy_groups = vec![NodeGroup {
        name: "fixed".into(),
        strategy: Strategy::Manual,
        proxies: vec!["first".into(), "second".into()],
        selected: Some("first".into()),
    }];
    config.rules = vec![toml::from_str("name='fixed'\naction='proxy'\nnode='fixed'").unwrap()];
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    let first = client
        .open_tcp(target.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let socket1 = peer.accept().await.unwrap().0;
    let state = client.snapshot();
    let selected = client
        .command(Command::SelectGroup {
            expected_instance: state.instance,
            expected_generation: state.generation,
            group: "fixed".into(),
            member: "second".into(),
        })
        .await;
    assert!(selected.error.is_none());
    let second = client
        .open_tcp(target.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let socket2 = peer.accept().await.unwrap().0;
    let third = client.open_tcp(target, FlowOptions::tcp()).await.unwrap();
    let socket3 = peer.accept().await.unwrap().0;
    let released = client
        .command(Command::ReleaseMemory {
            expected_instance: client.snapshot().instance,
            expected_generation: client.snapshot().generation,
        })
        .await;
    assert!(released.error.is_none());
    assert_eq!(
        client.snapshot().resources.connections_used,
        3,
        "the full second node connection expands without a global connection ceiling"
    );
    drop((first, second, third, socket1, socket2, socket3));
    tokio::time::timeout(Duration::from_secs(3), async {
        while client.snapshot().resources.connections_used != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.server.shutdown().await;
}

#[tokio::test]
async fn native_udp_pool_expands_for_new_requests_and_preserves_existing_targets() {
    let f = support::Fixture::new(false).await;
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    for protocol in Protocol::ALL {
        let mut config = f.config(protocol, Carrier::H3);
        config.resources.streams = 2;
        let token = f.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut flows = Vec::new();
            let mut sources = std::collections::HashSet::new();
            let mut buf = [0u8; 64];
            for id in 0..5u8 {
                let mut flow = client
                    .open_udp(target.clone(), FlowOptions::udp(true))
                    .await
                    .unwrap();
                flow.send(vec![id].into()).await.unwrap();
                let (len, addr) = peer.recv_from(&mut buf).await.unwrap();
                assert_eq!(&buf[..len], &[id]);
                assert!(sources.insert(addr));
                peer.send_to(&[id], addr).await.unwrap();
                assert_eq!(flow.recv().await.unwrap().as_ref(), &[id]);
                flows.push((flow, addr));
                assert_eq!(
                    client.snapshot().resources.connections_used,
                    usize::from(id / 2 + 1)
                );
            }
            // Make room in a previously full carrier. A new association must
            // use available credit instead of creating another connection.
            flows.remove(0).0.close().await;
            let fresh = client
                .open_udp(target.clone(), FlowOptions::udp(true))
                .await
                .unwrap();
            assert_eq!(client.snapshot().resources.connections_used, 3);
            for (id, (flow, addr)) in flows.iter_mut().enumerate() {
                let data = vec![id as u8 + 11; 32];
                flow.send(data.clone().into()).await.unwrap();
                let (len, src) = peer.recv_from(&mut buf).await.unwrap();
                assert_eq!(
                    src, *addr,
                    "{protocol:?} changed the target-side association"
                );
                assert_eq!(&buf[..len], data);
                peer.send_to(&data, src).await.unwrap();
                assert_eq!(flow.recv().await.unwrap(), data);
            }
            fresh.close().await;
            for (flow, _) in flows {
                flow.close().await;
            }
            assert_eq!(client.snapshot().resources.flows_used, 0);
        })
        .await
        .expect("native UDP pool progress");
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn full_carriers_expand_past_eight_physical_connections() {
    let f = support::Fixture::new(false).await;
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    for carrier in [Carrier::H2, Carrier::H3] {
        let mut config = f.config(Protocol::Quota, carrier);
        config.resources.streams = 1;
        let token = f.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let mut flows = Vec::new();
        let mut sockets = Vec::new();
        for _ in 0..10 {
            flows.push(
                client
                    .open_tcp(target.clone(), FlowOptions::tcp())
                    .await
                    .unwrap(),
            );
            sockets.push(peer.accept().await.unwrap().0);
        }
        assert_eq!(client.snapshot().resources.connections_used, 10);
        assert_eq!(client.snapshot().resources.flows_used, 10);
        drop((flows, sockets));
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_server_waiter_releases_its_ticket_without_a_target_dial() {
    use passgo_protocol::wire::{self, Frame, Value};
    use passgo_transport::ClientConnection;
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::configured(false, |c| {
            c.resources.flows = 1;
            c.resources.pending = Some(1);
            c.resources.device_pending = 1;
        })
        .await;
        let client = f.client(Protocol::Quota, carrier);
        let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
        let held = client
            .open_tcp(target.clone(), FlowOptions::tcp())
            .await
            .unwrap();
        let socket = peer.accept().await.unwrap().0;
        let ca = std::fs::read(&f.ca).unwrap();
        let connection =
            ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
                .await
                .unwrap();
        let stream = connection
            .open("localhost", "/passgo", &f.token, Protocol::Anchor)
            .await
            .unwrap();
        stream
            .send(&Frame::new(
                Protocol::Anchor,
                "OPEN",
                vec![
                    Value::U(passgo_protocol::WIRE_VERSION),
                    wire::encode_target(&target),
                    Value::from("tcp"),
                    wire::list(&["stream"]),
                    wire::limits(0, 65536),
                ],
            ))
            .await
            .unwrap();
        async fn pending(connection: &Arc<ClientConnection>, token: &str, want: usize) {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let body = connection.capabilities("localhost", token).await.unwrap();
                    let caps: passgo_core::server::Capabilities =
                        serde_json::from_slice(&body).unwrap();
                    if caps.resources.unwrap().pending_used == want {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        pending(&connection, &f.token, 1).await;
        drop(stream);
        pending(&connection, &f.token, 0).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(40), peer.accept())
                .await
                .is_err()
        );
        assert_eq!(client.snapshot().resources.flows_used, 1);
        drop((held, socket));
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn server_idle_udp_close_is_normal_on_all_protocols_and_carriers() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::configured(false, |c| c.udp_idle_secs = 1).await;
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
        for protocol in Protocol::ALL {
            let client = f.client(protocol, carrier);
            let mut flow = client
                .open_udp(target.clone(), FlowOptions::udp(false))
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_secs(4), flow.recv())
                    .await
                    .unwrap()
                    .is_err()
            );
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.snapshot().resources.flows_used != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let events = client.snapshot().events;
            assert!(events.iter().any(|e| e.reason == "COMPLETED"));
            assert!(!events.iter().any(|e| e.reason.contains("RECOVERY")
                || e.reason.starts_with("TRANSPORT_CLOSED")
                || e.reason.starts_with("EXPIRED")));
        }
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn rejected_tcp_dials_keep_original_server_error_and_matching_request_ids() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let mut events = f.server.server.subscribe_event_log();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
        drop(listener);
        for protocol in Protocol::ALL {
            let client = f.client(protocol, carrier);
            let mut local_events = client.subscribe_event_log();
            assert!(matches!(
                client.open_tcp(target.clone(), FlowOptions::tcp()).await,
                Err(Error::Protocol(passgo_protocol::Error::Dial))
            ));
            let remote = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(remote.reason.contains("stage=target-dial"));
            assert!(remote.reason.contains("cause=connection-refused"));
            let trace = remote
                .reason
                .split_whitespace()
                .find(|s| s.starts_with("trace="))
                .unwrap();
            let local = local_events.recv().await.unwrap();
            assert!(
                local.reason.starts_with("OPEN_DIAL ")
                    && local.reason.split_whitespace().any(|part| part == trace)
            );
            assert_eq!(client.snapshot().resources.flows_used, 0);
        }
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn reset_tcp_targets_are_terminal_and_preserve_the_shared_carrier() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let mut server_events = f.server.server.subscribe_event_log();
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
        for protocol in Protocol::ALL {
            let client = f.client(protocol, carrier);
            let tunnel = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let mut peer = target.accept().await.unwrap().0;
            let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut app = TcpStream::connect(local.local_addr().unwrap())
                .await
                .unwrap();
            let io = local.accept().await.unwrap().0;
            let forwarding = tokio::spawn(tunnel.forward(io));
            app.write_u8(7).await.unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), peer.read_u8())
                    .await
                    .unwrap()
                    .unwrap(),
                7
            );
            socket2::SockRef::from(&peer)
                .set_linger(Some(Duration::ZERO))
                .unwrap();
            drop(peer);
            let result = tokio::time::timeout(Duration::from_secs(4), forwarding)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(result, Err(Error::Protocol(passgo_protocol::Error::Dial))),
                "{protocol:?}/{carrier:?}: {result:?}"
            );
            let event = tokio::time::timeout(Duration::from_secs(4), server_events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.reason.contains("cause=connection-reset"));
            assert!(event.reason.contains("stage=forward"));
            assert!(
                event.reason.contains("reset_result=peer-eof"),
                "{}",
                event.reason
            );
            assert!(event.reason.contains("reset_total_ms="));
            assert!(event.reason.contains("reset_submit_ms="));
            assert!(!event.reason.contains("reset_submit_ms=none"));
            assert!(event.reason.contains("reset_stage=peer-eof"));
            assert!(event.reason.contains("flow_release_us="));
            assert!(event.reason.contains("reset_cancel_ms=none"));
            for field in ["reset_finish_ms=", "reset_eof_wait_ms="] {
                assert!(event.reason.split_whitespace().any(|part| {
                    part.strip_prefix(field)
                        .is_some_and(|s| s.parse::<u64>().is_ok())
                }));
            }
            let snapshot = client.snapshot();
            assert_eq!(snapshot.resources.flows_used, 0);
            assert!(!snapshot.events.iter().any(|event| {
                event.reason.contains("RECOVERY") || event.reason.starts_with("EXPIRED")
            }));

            // The reset terminates one request; another flow on the same carrier
            // must still deliver data in both directions.
            let healthy = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let mut peer = target.accept().await.unwrap().0;
            let mut app = TcpStream::connect(local.local_addr().unwrap())
                .await
                .unwrap();
            let io = local.accept().await.unwrap().0;
            let forwarding = tokio::spawn(healthy.forward(io));
            app.write_u8(9).await.unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), 9);
            peer.write_u8(11).await.unwrap();
            assert_eq!(app.read_u8().await.unwrap(), 11);
            app.shutdown().await.unwrap();
            peer.shutdown().await.unwrap();
            assert_eq!(
                app.read_u8().await.unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            tokio::time::timeout(Duration::from_secs(4), forwarding)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn target_reset_reaches_a_stalled_reader_at_full_download_credit() {
    use passgo_protocol::WINDOW;
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    let mut server_events = f.server.server.subscribe_event_log();
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let mut config = f.config(protocol, carrier);
            config.resources.window_bytes = WINDOW;
            let token = f.token.clone();
            let client =
                Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
            let stalled = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let mut peer = target.accept().await.unwrap().0;
            // The application accepts one byte, then stops reading. The peer
            // exhausts the initial grant and the one byte of returned credit.
            let (_app, io) = tokio::io::duplex(1);
            let forwarding = tokio::spawn(stalled.forward_io(Box::new(io)));
            peer.write_all(&vec![7; WINDOW + 1]).await.unwrap();
            tokio::time::timeout(Duration::from_secs(4), async {
                while client.budget.backpressure().tcp_pending_peak_bytes < WINDOW as u64 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(client.budget.backpressure().tcp_socket_written_bytes, 1);
            socket2::SockRef::from(&peer)
                .set_linger(Some(Duration::ZERO))
                .unwrap();
            drop(peer);
            let result = tokio::time::timeout(Duration::from_secs(4), forwarding)
                .await
                .unwrap_or_else(|_| panic!("stalled reset: {protocol:?}/{carrier:?}"))
                .unwrap();
            assert!(
                matches!(result, Err(Error::Protocol(passgo_protocol::Error::Dial))),
                "{protocol:?}/{carrier:?}: {result:?}"
            );
            let event = tokio::time::timeout(Duration::from_secs(4), server_events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.reason.contains("cause=connection-reset"));
            assert_eq!(client.budget.backpressure().tcp_socket_written_bytes, 1);
            assert_eq!(client.snapshot().resources.flows_used, 0);
        }
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn full_download_credit_preserves_queued_bytes_half_close_and_reverse_progress() {
    use passgo_protocol::WINDOW;
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    let data: Vec<_> = (0..3 * WINDOW + 17)
        .map(|index| (index % 251) as u8)
        .collect();
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let mut config = f.config(protocol, carrier);
            config.resources.window_bytes = WINDOW;
            let token = f.token.clone();
            let client =
                Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
            let flow = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let mut peer = target.accept().await.unwrap().0;
            let capacity = WINDOW / 8 + 7;
            let (mut app, io) = tokio::io::duplex(capacity);
            let forward = tokio::spawn(flow.forward_io(Box::new(io)));
            tokio::time::timeout(Duration::from_secs(6), async {
                let (mut rx, mut tx) = peer.split();
                let write = async {
                    tx.write_all(&data).await.unwrap();
                    tx.shutdown().await.unwrap();
                };
                let drain = async {
                    while client.budget.backpressure().tcp_pending_peak_bytes < WINDOW as u64 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    // Leave a readable byte beyond the last grant. It must stay
                    // in the socket while the opposite direction makes progress.
                    app.write_u8(12).await.unwrap();
                    assert_eq!(rx.read_u8().await.unwrap(), 12);
                    assert_eq!(
                        client.budget.backpressure().tcp_socket_written_bytes,
                        capacity as u64
                    );
                    let mut received = vec![0; data.len()];
                    app.read_exact(&mut received).await.unwrap();
                    assert!(received == data, "{protocol:?}/{carrier:?}");
                    assert_eq!(app.read(&mut [0]).await.unwrap(), 0);
                    app.write_u8(34).await.unwrap();
                    app.shutdown().await.unwrap();
                    assert_eq!(rx.read_u8().await.unwrap(), 34);
                    assert_eq!(rx.read(&mut [0]).await.unwrap(), 0);
                };
                tokio::join!(write, drain);
                forward.await.unwrap().unwrap();
            })
            .await
            .unwrap_or_else(|_| panic!("stalled drain: {protocol:?}/{carrier:?}"));
            assert_eq!(
                client.budget.backpressure().tcp_socket_written_bytes,
                data.len() as u64
            );
            assert_eq!(client.snapshot().resources.flows_used, 0);
        }
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn tcp_policy_denial_reaches_the_peer_without_anchor_recovery() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
        for protocol in Protocol::ALL {
            let client = f.client(protocol, carrier);
            let tunnel = client
                .open_tcp(destination.clone(), FlowOptions::tcp())
                .await
                .unwrap();
            let mut peer = target.accept().await.unwrap().0;
            let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut app = TcpStream::connect(local.local_addr().unwrap())
                .await
                .unwrap();
            let forwarding = tokio::spawn(tunnel.forward(local.accept().await.unwrap().0));
            app.write_u8(7).await.unwrap();
            assert_eq!(peer.read_u8().await.unwrap(), 7);
            let mut denied = f.server_config.clone();
            denied.egress.deny = vec!["127.0.0.1/32".parse().unwrap()];
            f.server.server.reload(denied).unwrap();
            let result = tokio::time::timeout(Duration::from_secs(4), forwarding)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(result, Err(Error::Protocol(passgo_protocol::Error::Denied))),
                "{protocol:?}/{carrier:?}: {result:?}"
            );
            let snapshot = client.snapshot();
            assert_eq!(snapshot.resources.flows_used, 0);
            assert!(!snapshot.events.iter().any(|event| {
                event.reason.contains("RECOVERY") || event.reason.starts_with("EXPIRED")
            }));
            f.server.server.reload(f.server_config.clone()).unwrap();
        }
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn client_capacity_timeout_logs_pressure_without_expanding_control_events() {
    let f = support::Fixture::new(false).await;
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.resources.flows = 1;
    config.resources.queue_ms = 30;
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let mut logs = client.subscribe_event_log();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    let held = client
        .open_tcp(destination.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let _peer = target.accept().await.unwrap().0;
    assert!(matches!(
        client.open_tcp(destination, FlowOptions::tcp()).await,
        Err(Error::Protocol(passgo_protocol::Error::QueueTimeout))
    ));
    let logged = logs.try_recv().unwrap();
    assert!(logged.reason.starts_with("OPEN_QUEUE_TIMEOUT"));
    assert!(logged.reason.contains("global_used=1 global_limit=1"));
    assert!(logged.reason.contains("buffer_used="));
    assert!(logged.reason.contains("pending_used=0 pending_limit="));
    assert!(!logged.reason.contains("127.0.0.1"));
    assert!(
        !client
            .snapshot()
            .events
            .last()
            .unwrap()
            .reason
            .contains("buffer_used=")
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(40), target.accept())
            .await
            .is_err()
    );
    drop(held);
    f.server.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "mandatory CI test runs alone in an owned network namespace with deterministic ICMP"]
async fn refused_udp_targets_end_with_the_original_error_without_anchor_recovery() {
    // Linux reports the real peer's ICMP refusal through the connected UDP socket.
    // A released ephemeral port can become the client's QUIC endpoint, consuming
    // the test datagram instead of producing ICMP. Keep it reserved through OPEN
    // and choose outside the host's automatic port range; never replay the packet.
    use std::io::Read as _;
    let mut range = String::new();
    std::fs::File::open("/proc/sys/net/ipv4/ip_local_port_range")
        .unwrap()
        .take(128)
        .read_to_string(&mut range)
        .unwrap();
    let mut fields = range.split_whitespace();
    let first: u16 = fields.next().unwrap().parse().unwrap();
    let last: u16 = fields.next().unwrap().parse().unwrap();
    assert!(first <= last);
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        let mut events = f.server.server.subscribe_event_log();
        for protocol in Protocol::ALL {
            let mut reserved = None;
            for port in (last.saturating_add(1)..=u16::MAX)
                .chain(1024..first)
                .filter(|port| !(first..=last).contains(port))
                .take(128)
            {
                match UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, port)).await {
                    Ok(socket) => {
                        reserved = Some(socket);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
                    Err(error) => panic!("cannot reserve UDP refusal fixture: {error}"),
                }
            }
            let socket = reserved.expect("a non-ephemeral loopback port must be available");
            let target_port = socket.local_addr().unwrap().port();
            let target = Target::new("127.0.0.1", target_port).unwrap();
            let client = f.client(protocol, carrier);
            let mut flow = client
                .open_udp(target, FlowOptions::udp(false))
                .await
                .unwrap();
            drop(socket);
            flow.send(bytes::Bytes::from_static(b"one attempt"))
                .await
                .unwrap();
            let error = tokio::time::timeout(Duration::from_secs(4), flow.recv())
                .await
                .unwrap_or_else(|_| {
                    let snapshot = client.snapshot();
                    let recent: Vec<_> = snapshot.events.iter().map(|e| e.reason.as_str()).collect();
                    let server = events.try_recv().ok().map(|e| e.reason);
                    panic!("{protocol:?}/{carrier:?}: missing connected UDP refusal; client={recent:?}, server={server:?}, traffic={}/{}",snapshot.application_upload_bytes,snapshot.application_download_bytes)
                })
                .unwrap_err();
            assert!(
                matches!(error, Error::Protocol(passgo_protocol::Error::Dial)),
                "{protocol:?}/{carrier:?}: {error}"
            );
            drop(flow);
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.snapshot().resources.flows_used != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(
                !client
                    .snapshot()
                    .events
                    .iter()
                    .any(|event| event.reason.contains("RECOVERY")
                        || event.reason.starts_with("EXPIRED"))
            );
            let event = tokio::time::timeout(Duration::from_secs(4), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                event.reason.contains("cause=connection-refused")
                    && event.reason.contains("stage=forward")
            );
        }
        f.server.shutdown().await;
    }
}

#[tokio::test]
async fn udp_policy_denial_is_terminal_on_all_protocols_and_carriers() {
    for carrier in [Carrier::H2, Carrier::H3] {
        let f = support::Fixture::new(false).await;
        for protocol in Protocol::ALL {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let target = Target::new("127.0.0.1", socket.local_addr().unwrap().port()).unwrap();
            let client = f.client(protocol, carrier);
            let mut flow = client
                .open_udp(target, FlowOptions::udp(false))
                .await
                .unwrap();
            flow.send(bytes::Bytes::from_static(b"before denial"))
                .await
                .unwrap();
            let mut data = [0; 32];
            tokio::time::timeout(Duration::from_secs(2), socket.recv(&mut data))
                .await
                .unwrap()
                .unwrap();
            let mut denied = f.server_config.clone();
            denied.egress.deny = vec!["127.0.0.1/32".parse().unwrap()];
            f.server.server.reload(denied).unwrap();
            let error = tokio::time::timeout(Duration::from_secs(4), flow.recv())
                .await
                .unwrap()
                .unwrap_err();
            assert!(
                matches!(error, Error::Protocol(passgo_protocol::Error::Denied)),
                "{protocol:?}/{carrier:?}: {error}"
            );
            drop(flow);
            tokio::time::timeout(Duration::from_secs(2), async {
                while client.snapshot().resources.flows_used != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(
                !client
                    .snapshot()
                    .events
                    .iter()
                    .any(|event| event.reason.contains("RECOVERY")
                        || event.reason.starts_with("EXPIRED"))
            );
            f.server.server.reload(f.server_config.clone()).unwrap();
        }
        f.server.shutdown().await;
    }
}
