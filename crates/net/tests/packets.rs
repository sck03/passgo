#![allow(clippy::unwrap_used)]
use etherparse::PacketBuilder;
use passgo_core::{client::Client, config::ClientConfig};
use passgo_net::{PacketPort, packet_port};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};
use tokio_util::sync::CancellationToken;
fn client() -> Arc<Client> {
    configured_client(0, 0)
}
fn configured_client(budget: usize, limit: usize) -> Arc<Client> {
    let mut config: ClientConfig = toml::from_str(
        r#"
listen=["127.0.0.1:0"]
[[nodes]]
name="unused"
host="127.0.0.1"
port=9
server_name="localhost"
token_env="INJECTED"
[[rules]]
name="isolated-loopback"
action="direct"
cidrs=["127.0.0.0/8","::1/128"]
[dns]
listen="127.0.0.1:5353"
direct_resolver="127.0.0.1:9"
proxy_resolver="127.0.0.1:9"
fake_ip=true
"#,
    )
    .unwrap();
    config.resources.buffer_bytes = budget;
    config.resources.window_bytes = limit;
    Client::with_credentials(config, Arc::new(|_| Some("01".repeat(32)))).unwrap()
}
#[test]
fn tun_windows_follow_memory_pressure_and_explicit_limits() {
    let small = configured_client(4 << 20, 0);
    let large = configured_client(64 << 20, 0);
    let limited = configured_client(64 << 20, 8192);
    let reserve = |client: &Client| client.reserve_tun_tcp(1500).unwrap();
    let (first, handoff, guard) = reserve(&small);
    assert_eq!(
        small.snapshot().resources.flow_buffer_used,
        2 * (first + handoff)
    );
    assert!(reserve(&small).0 < first);
    assert!(reserve(&large).0 > first);
    assert!(reserve(&large).1 > handoff);
    assert_eq!(reserve(&limited).0, 8192);
    drop(guard);
    assert_eq!(small.snapshot().resources.flow_buffer_used, 0);
}
#[test]
fn packet_queues_follow_the_budget_and_release_their_charge() {
    let small = configured_client(4 << 20, 0);
    let large = configured_client(64 << 20, 0);
    assert!(packet_port(small.clone(), 1279).is_err());
    assert_eq!(small.snapshot().resources.flow_buffer_used, 0);
    let (port, runner) = packet_port(small.clone(), 1500).unwrap();
    let reserved = small.snapshot().resources.flow_buffer_used;
    let other = packet_port(large.clone(), 1500).unwrap();
    assert_eq!(large.snapshot().resources.flow_buffer_used, reserved);
    // Both runners are stalled. Idle adapters prepay the same progress
    // storage, then borrow in proportion to the traffic they actually hold.
    for n in 0..8192 {
        let packet: &[u8] = match n % 4 {
            0 => &[],
            1 => &[1],
            2 => &[2; 320],
            _ => &[3; 1500],
        };
        port.input.enqueue_packet(&small, packet);
        other.0.input.enqueue_packet(&large, packet);
    }
    let pressured = small.snapshot().resources;
    let growing = large.snapshot().resources;
    assert!(pressured.udp_ingress.queue_full > 0);
    assert!(pressured.flow_buffer_used > reserved);
    assert!(pressured.flow_buffer_used <= 2 << 20);
    assert_eq!(growing.udp_ingress.queue_full, 0);
    assert!(growing.flow_buffer_used > pressured.flow_buffer_used);
    drop(other);
    assert_eq!(large.snapshot().resources.flow_buffer_used, 0);
    drop((port, runner));
    assert_eq!(small.snapshot().resources.flow_buffer_used, 0);
    let (port, runner) = packet_port(small.clone(), 1500).unwrap();
    let mut adapters = Vec::new();
    loop {
        let before = small.snapshot().resources.flow_buffer_used;
        match packet_port(small.clone(), 1500) {
            Ok(adapter) => {
                adapters.push(adapter);
                assert!(
                    adapters.len() < (2 << 20) / (2 * 9000),
                    "packet storage must exhaust the budget"
                );
            }
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory);
                assert_eq!(small.snapshot().resources.flow_buffer_used, before);
                break;
            }
        }
    }
    assert!(small.snapshot().resources.flow_buffer_used <= 2 << 20);
    drop(adapters);
    assert_eq!(small.snapshot().resources.flow_buffer_used, reserved);
    drop((port, runner));
    assert_eq!(small.snapshot().resources.flow_buffer_used, 0);
}
#[tokio::test]
async fn packet_port_charges_empty_packets_and_refunds_on_cancel_and_close() {
    let client = configured_client(4 << 20, 0);
    let (port, runner) = packet_port(client.clone(), 1500).unwrap();
    let reserved = client.snapshot().resources.flow_buffer_used;
    for _ in 0..8192 {
        port.input.enqueue_packet(&client, &[]);
    }
    assert_eq!(client.snapshot().resources.udp_ingress.queue_full, 0);
    assert!(client.snapshot().resources.flow_buffer_used >= reserved + 8192 * 128);
    while client.snapshot().resources.udp_ingress.queue_full == 0 {
        port.input.enqueue_packet(&client, &[1; 1500]);
    }
    let charged = client.snapshot().resources.flow_buffer_used;
    assert!(
        tokio::time::timeout(Duration::from_millis(10), port.input.send(vec![1; 1500]))
            .await
            .is_err()
    );
    assert_eq!(client.snapshot().resources.flow_buffer_used, charged);
    drop(runner);
    assert_eq!(client.snapshot().resources.flow_buffer_used, 0);
    port.input.enqueue_packet(&client, &[]);
    assert_eq!(client.snapshot().resources.udp_ingress.queue_closed, 1);
    assert!(port.input.send(vec![1]).await.is_err());
}
async fn receive(port: &mut PacketPort) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(3), port.output.recv())
        .await
        .unwrap()
        .unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_replies_keep_empty_datagrams_and_outlive_initial_queue_slots() {
    for v6 in [false, true] {
        let socket = UdpSocket::bind(if v6 { "[::1]:0" } else { "127.0.0.1:0" })
            .await
            .unwrap();
        let address = socket.local_addr().unwrap();
        let core = configured_client(4 << 20, 0);
        let (mut port, runner) = packet_port(core.clone(), 1500).unwrap();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(runner.run(false, cancel.clone()));
        let header = if v6 { 48 } else { 28 };
        let mut data = vec![0; 1500];
        // Consume and replenish each queue repeatedly; capacity is a bound on
        // retained storage, never a limit on the number or total bytes relayed.
        for sequence in 0usize..128 {
            let payload = vec![
                sequence as u8;
                if sequence.is_multiple_of(2) {
                    0
                } else {
                    1500 - header
                }
            ];
            let mut packet = Vec::new();
            if v6 {
                PacketBuilder::ipv6(
                    "fd00::2".parse::<std::net::Ipv6Addr>().unwrap().octets(),
                    std::net::Ipv6Addr::LOCALHOST.octets(),
                    64,
                )
                .udp(43000, address.port())
                .write(&mut packet, &payload)
                .unwrap();
            } else {
                PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                    .udp(43000, address.port())
                    .write(&mut packet, &payload)
                    .unwrap();
            }
            port.input.send(packet).await.unwrap();
            let (n, peer) =
                tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut data))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(&data[..n], &payload);
            socket.send_to(&data[..n], peer).await.unwrap();
            let reply = receive(&mut port).await;
            assert_eq!(reply.len(), header + payload.len());
            assert_eq!(&reply[header..], &payload);
        }
        assert_eq!(core.snapshot().resources.udp_ingress.queue_full, 0);
        cancel.cancel();
        task.await.unwrap().unwrap();
        drop(port);
        core.cancellation().cancel();
        tokio::time::timeout(Duration::from_secs(3), async {
            while core.snapshot().resources.flow_buffer_used != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn out_of_order_fragments_reach_one_udp_socket_after_complete_validation() {
    for v6 in [false, true] {
        let socket = UdpSocket::bind(if v6 { "[::1]:0" } else { "127.0.0.1:0" })
            .await
            .unwrap();
        let address = socket.local_addr().unwrap();
        let core = client();
        let (mut port, runner) = packet_port(core.clone(), 1500).unwrap();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(runner.run(false, cancel.clone()));
        let mut whole = Vec::new();
        if v6 {
            PacketBuilder::ipv6(
                "fd00::2".parse::<std::net::Ipv6Addr>().unwrap().octets(),
                std::net::Ipv6Addr::LOCALHOST.octets(),
                64,
            )
            .udp(42000, address.port())
            .write(&mut whole, &[9; 2000])
            .unwrap();
        } else {
            PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                .udp(42000, address.port())
                .write(&mut whole, &[9; 2000])
                .unwrap();
        }
        let h = if v6 { 40 } else { 20 };
        let fragment = |offset: usize, stop: usize, more: bool| {
            let mut out = whole[..h].to_vec();
            if v6 {
                out[6] = 44;
                out[4..6].copy_from_slice(&((stop - offset + 8) as u16).to_be_bytes());
                out.extend_from_slice(&[17, 0]);
                out.extend_from_slice(&((offset as u16) | u16::from(more)).to_be_bytes());
                out.extend_from_slice(&17u32.to_be_bytes());
            } else {
                out[2..4].copy_from_slice(&((h + stop - offset) as u16).to_be_bytes());
                out[6..8].copy_from_slice(
                    &((offset as u16 / 8) | if more { 0x2000 } else { 0 }).to_be_bytes(),
                );
                out[10..12].fill(0);
                let mut sum: u32 = out
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_be_bytes([b[0], b[1]]) as u32)
                    .sum();
                while sum > 0xffff {
                    sum = (sum & 0xffff) + (sum >> 16);
                }
                out[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
            }
            out.extend_from_slice(&whole[h + offset..h + stop]);
            out
        };
        let last = fragment(1000, 2008, false);
        port.input.send(last.clone()).await.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(core.snapshot().resources.flows_used, 0);
        port.input.send(fragment(0, 1000, true)).await.unwrap();
        let mut data = [0; 2048];
        let (n, peer) = tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut data))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&data[..n], &[9; 2000]);
        socket.send_to(b"ok", peer).await.unwrap();
        assert_eq!(&receive(&mut port).await[if v6 { 48 } else { 28 }..], b"ok");
        port.input.send(last).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), socket.recv_from(&mut data))
                .await
                .is_err()
        );
        assert_eq!(core.snapshot().flows.len(), 1);
        cancel.cancel();
        task.await.unwrap().unwrap();
        core.cancellation().cancel();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_ipv4_ipv6_dns_and_bad_checksum() {
    for v6 in [false, true] {
        let socket = UdpSocket::bind(if v6 { "[::1]:0" } else { "127.0.0.1:0" })
            .await
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let mut b = [0; 100];
            let (n, peer) = socket.recv_from(&mut b).await.unwrap();
            socket.send_to(&b[..n], peer).await.unwrap();
        });
        let (mut port, runner) = packet_port(client(), 1500).unwrap();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(runner.run(true, cancel.clone()));
        let mut packet = Vec::new();
        if v6 {
            PacketBuilder::ipv6(
                "fd00::2".parse::<std::net::Ipv6Addr>().unwrap().octets(),
                std::net::Ipv6Addr::LOCALHOST.octets(),
                64,
            )
            .udp(41000, addr.port())
            .write(&mut packet, b"packet-udp")
            .unwrap();
        } else {
            PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                .udp(41000, addr.port())
                .write(&mut packet, b"packet-udp")
                .unwrap();
        }
        let mut corrupt = packet.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        port.input.send(corrupt).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), port.output.recv())
                .await
                .is_err()
        );
        port.input.send(packet).await.unwrap();
        let answer = receive(&mut port).await;
        let offset = if v6 { 48 } else { 28 };
        assert_eq!(&answer[offset..], b"packet-udp");
        echo.await.unwrap();
        let query = [
            0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 3, b'w', b'w', b'w', 7, b'e', b'x', b'a', b'm',
            b'p', b'l', b'e', 0, 0, 1, 0, 1,
        ];
        let mut dns = Vec::new();
        PacketBuilder::ipv4([10, 0, 0, 2], [192, 0, 2, 53], 64)
            .udp(41001, 53)
            .write(&mut dns, &query)
            .unwrap();
        port.input.send(dns).await.unwrap();
        let reply = receive(&mut port).await;
        assert_eq!(&reply[reply.len() - 4..reply.len() - 2], &[198, 18]);
        cancel.cancel();
        task.await.unwrap().unwrap();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn virtual_tcp_sockets_charge_bytes_and_release_on_cancellation() {
    let client = client();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(runner.run(false, cancel.clone()));
    let mut peers = Vec::new();
    for source in 42000..42065 {
        let mut syn = Vec::new();
        PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
            .tcp(source, addr.port(), 100, 65535)
            .syn()
            .write(&mut syn, &[])
            .unwrap();
        port.input.send(syn).await.unwrap();
        let remote = loop {
            let p = receive(&mut port).await;
            if u16::from_be_bytes([p[22], p[23]]) == source && p[33] & 0x12 == 0x12 {
                break u32::from_be_bytes(p[24..28].try_into().unwrap()).wrapping_add(1);
            }
        };
        let mut ack = Vec::new();
        PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
            .tcp(source, addr.port(), 101, 65535)
            .ack(remote)
            .write(&mut ack, &[])
            .unwrap();
        port.input.send(ack).await.unwrap();
        peers.push(
            tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap()
                .0,
        );
    }
    let resources = client.snapshot().resources;
    assert_eq!(resources.flows_used, 65);
    assert!(resources.flow_buffer_used >= 65 * (96 * 1024 + 4 * 1500));
    assert!(resources.flow_buffer_used <= resources.flow_buffer_limit);
    cancel.cancel();
    task.await.unwrap().unwrap();
    drop(port);
    tokio::time::timeout(Duration::from_secs(3), async {
        while client.snapshot().resources.flow_buffer_used != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_one_virtual_tcp_flow_releases_its_rings_while_runner_stays_alive() {
    use passgo_control::Command;
    let client = client();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
    let baseline = client.snapshot().resources.flow_buffer_used;
    let cancel = CancellationToken::new();
    let task = tokio::spawn(runner.run(false, cancel.clone()));
    let mut syn = Vec::new();
    PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, address.port(), 100, 65535)
        .syn()
        .write(&mut syn, &[])
        .unwrap();
    port.input.send(syn).await.unwrap();
    let remote = loop {
        let packet = receive(&mut port).await;
        if packet[33] & 0x12 == 0x12 {
            break u32::from_be_bytes(packet[24..28].try_into().unwrap()).wrapping_add(1);
        }
    };
    let mut ack = Vec::new();
    PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, address.port(), 101, 65535)
        .ack(remote)
        .write(&mut ack, &[])
        .unwrap();
    port.input.send(ack).await.unwrap();
    let _peer = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    // accept can finish before the dial task publishes its flow record.
    let snapshot = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = client.snapshot();
            if snapshot.flows.len() == 1 {
                break snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the accepted TCP flow must become visible before cancellation");
    assert!(snapshot.resources.flow_buffer_used > baseline);
    assert!(
        client
            .command(Command::CloseFlow {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
                flow_id: snapshot.flows[0].id,
            })
            .await
            .error
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = client.snapshot();
            if snapshot.resources.flows_used == 0 {
                client
                    .command(Command::ReleaseMemory {
                        expected_instance: snapshot.instance,
                        expected_generation: snapshot.generation,
                    })
                    .await;
                if client.snapshot().resources.flow_buffer_used == baseline {
                    break;
                }
            }
            tokio::select! {
                packet = port.output.recv() => { assert!(packet.is_some()); },
                _ = tokio::task::yield_now() => {},
            }
        }
    })
    .await
    .expect("one cancelled flow must release buffers without stopping the stack");
    assert!(!task.is_finished());
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_virtual_tcp_completion_preserves_unacknowledged_tail() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let client = configured_client(4 << 20, 8192);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().port();
        let payload = vec![27; 8192];
        let expected = payload.clone();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(
                socket.read_u8().await.unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            socket.write_all(&payload).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(runner.run(false, cancel.clone()));
        let mut syn = Vec::new();
        PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
            .tcp(42000, target, 100, 0)
            .syn()
            .write(&mut syn, &[])
            .unwrap();
        port.input.send(syn).await.unwrap();
        let mut remote = loop {
            let packet = receive(&mut port).await;
            if packet[33] & 0x12 == 0x12 {
                break u32::from_be_bytes(packet[24..28].try_into().unwrap()).wrapping_add(1);
            }
        };
        let ack = |sequence, acknowledgement, window, fin: bool| {
            let builder = PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                .tcp(42000, target, sequence, window)
                .ack(acknowledgement);
            let mut bytes = Vec::new();
            if fin {
                builder.fin().write(&mut bytes, &[]).unwrap();
            } else {
                builder.write(&mut bytes, &[]).unwrap();
            }
            bytes
        };
        port.input.send(ack(101, remote, 0, true)).await.unwrap();
        peer.await.unwrap();
        while client.snapshot().resources.flows_used != 0 {
            tokio::task::yield_now().await;
        }
        // Application forwarding has completed, but the virtual TCP peer has
        // not accepted a byte. Reopen its window after the stream was dropped.
        port.input
            .send(ack(102, remote, 65535, false))
            .await
            .unwrap();
        let mut received = Vec::new();
        loop {
            let packet = receive(&mut port).await;
            assert_eq!(
                packet[33] & 4,
                0,
                "successful completion cannot reset the tail"
            );
            let start = 20 + (packet[32] >> 4) as usize * 4;
            let sequence = u32::from_be_bytes(packet[24..28].try_into().unwrap());
            let fin = packet[33] & 1 != 0;
            if sequence == remote {
                received.extend_from_slice(&packet[start..]);
                remote = remote.wrapping_add((packet.len() - start) as u32 + u32::from(fin));
            }
            port.input
                .send(ack(102, remote, 65535, false))
                .await
                .unwrap();
            if fin {
                break;
            }
        }
        assert_eq!(received, expected);
        cancel.cancel();
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dns_tcp_half_close_preserves_answers_and_rejects_truncated_messages() {
    let query = [
        0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 3, b'w', b'w', b'w', 7, b'e', b'x', b'a', b'm', b'p',
        b'l', b'e', 0, 0, 1, 0, 1,
    ];
    let mut complete = (query.len() as u16).to_be_bytes().to_vec();
    complete.extend_from_slice(&query);
    for (name, request, successful) in [
        ("complete query", complete, true),
        ("truncated length", vec![0], false),
        ("truncated query", vec![0, 4, 0], false),
    ] {
        tokio::time::timeout(Duration::from_secs(10), async {
            let client = configured_client(4 << 20, 8192);
            let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
            let baseline = client.snapshot().resources.flow_buffer_used;
            // A DNS task owns a separate admission lease while it waits for
            // input. Observe it without starving the packet queues.
            let probe = client.reserve_tun_tcp(1500).unwrap();
            let with_socket = client.snapshot().resources.flow_buffer_used;
            let permit = client.try_admit_ingress().unwrap();
            let with_task = client.snapshot().resources.flow_buffer_used;
            drop((permit, probe));
            let cancel = CancellationToken::new();
            let task = tokio::spawn(runner.run(true, cancel.clone()));
            let mut syn = Vec::new();
            PacketBuilder::ipv4([10, 0, 0, 2], [192, 0, 2, 53], 64)
                .tcp(42001, 53, 100, 0)
                .syn()
                .write(&mut syn, &[])
                .unwrap();
            port.input.send(syn).await.unwrap();
            let mut remote = loop {
                let packet = receive(&mut port).await;
                if packet[33] & 0x12 == 0x12 {
                    break u32::from_be_bytes(packet[24..28].try_into().unwrap()).wrapping_add(1);
                }
            };
            while client.snapshot().resources.flow_buffer_used < with_task {
                tokio::task::yield_now().await;
            }
            let segment = |sequence, acknowledgement, window, fin: bool, payload: &[u8]| {
                let builder = PacketBuilder::ipv4([10, 0, 0, 2], [192, 0, 2, 53], 64)
                    .tcp(42001, 53, sequence, window)
                    .ack(acknowledgement);
                let mut bytes = Vec::new();
                if fin {
                    builder.fin().write(&mut bytes, payload).unwrap();
                } else {
                    builder.write(&mut bytes, payload).unwrap();
                }
                bytes
            };
            port.input
                .send(segment(101, remote, 0, true, &request))
                .await
                .unwrap();
            while client.snapshot().resources.flow_buffer_used >= with_task {
                tokio::task::yield_now().await;
            }
            assert_eq!(client.snapshot().resources.flows_used, 0);
            if successful {
                assert!(client.snapshot().resources.flow_buffer_used >= with_socket);
                let local = 102 + request.len() as u32;
                port.input
                    .send(segment(local, remote, 65535, false, &[]))
                    .await
                    .unwrap();
                let mut received = Vec::new();
                loop {
                    let packet = receive(&mut port).await;
                    assert_eq!(packet[33] & 4, 0, "{name} must drain without reset");
                    let start = 20 + (packet[32] >> 4) as usize * 4;
                    let sequence = u32::from_be_bytes(packet[24..28].try_into().unwrap());
                    let fin = packet[33] & 1 != 0;
                    if sequence == remote {
                        received.extend_from_slice(&packet[start..]);
                        remote =
                            remote.wrapping_add((packet.len() - start) as u32 + u32::from(fin));
                    }
                    port.input
                        .send(segment(local, remote, 65535, false, &[]))
                        .await
                        .unwrap();
                    if fin {
                        break;
                    }
                }
                assert!(received.len() > query.len() + 2);
                assert_eq!(
                    u16::from_be_bytes(received[..2].try_into().unwrap()) as usize,
                    received.len() - 2
                );
                assert_eq!(&received[2..4], &query[..2]);
                assert_ne!(received[4] & 0x80, 0);
                assert_eq!(
                    &received[received.len() - 4..received.len() - 2],
                    &[198, 18]
                );
            } else {
                loop {
                    let packet = receive(&mut port).await;
                    if packet[33] & 4 != 0 {
                        break;
                    }
                    let start = 20 + (packet[32] >> 4) as usize * 4;
                    assert_eq!(packet.len(), start, "{name} cannot produce a DNS answer");
                }
                while client.snapshot().resources.flow_buffer_used != baseline {
                    tokio::task::yield_now().await;
                }
            }
            assert!(!task.is_finished());
            cancel.cancel();
            task.await.unwrap().unwrap();
        })
        .await
        .unwrap_or_else(|_| panic!("{name} did not finish"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_packets_forward_without_duplicate_syn_dials() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let connections = count.clone();
    let server = tokio::spawn(async move {
        let mut peers = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{let(mut s,_)=accepted.unwrap();connections.fetch_add(1,Ordering::Relaxed);peers.spawn(async move{let(mut r,mut w)=s.split();let _=tokio::io::copy(&mut r,&mut w).await;let _=w.shutdown().await;});},
                Some(_)=peers.join_next(),if !peers.is_empty()=>{}
            }
        }
    });
    let (mut port, runner) = packet_port(client(), 1500).unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(runner.run(true, cancel.clone()));
    let mut syn = Vec::new();
    PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, addr.port(), 100, 65535)
        .syn()
        .write(&mut syn, &[])
        .unwrap();
    port.input.send(syn.clone()).await.unwrap();
    port.input.send(syn).await.unwrap();
    let synack = loop {
        let p = receive(&mut port).await;
        if p[33] & 0x12 == 0x12 {
            break p;
        }
    };
    let sequence = u32::from_be_bytes(synack[24..28].try_into().unwrap());
    let mut data = Vec::new();
    PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, addr.port(), 101, 65535)
        .ack(sequence.wrapping_add(1))
        .psh()
        .write(&mut data, b"packet-tcp")
        .unwrap();
    port.input.send(data).await.unwrap();
    let echoed = loop {
        let p = receive(&mut port).await;
        let start = 20 + (p[32] >> 4) as usize * 4;
        if p.len() > start {
            break p[start..].to_vec();
        }
    };
    assert_eq!(echoed, b"packet-tcp");
    assert_eq!(count.load(Ordering::Relaxed), 1);
    cancel.cancel();
    task.await.unwrap().unwrap();
    server.abort();
}

#[tokio::test]
async fn oversized_valid_packet_gets_local_feedback_and_count_without_opening_flow() {
    let client = client();
    let (mut port, runner) = packet_port(client.clone(), 1280).unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(runner.run(false, cancel.clone()));
    let mut packet = Vec::new();
    PacketBuilder::ipv6([1; 16], [2; 16], 64)
        .udp(1000, 2000)
        .write(&mut packet, &[7; 1400])
        .unwrap();
    port.input.send(packet.clone()).await.unwrap();
    let reply = receive(&mut port).await;
    assert_eq!(reply[6], 58);
    assert_eq!(reply[40], 2);
    assert_eq!(&reply[44..48], &1280u32.to_be_bytes());
    let snapshot = client.snapshot();
    assert_eq!(snapshot.resources.flows_used, 0);
    assert_eq!(
        snapshot.resources.udp_ingress.packet_rejections["MTU_EXCEEDED"],
        1
    );
    let reserved = snapshot.resources.flow_buffer_used;
    port.input.send(packet).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while port.output.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    task.await.unwrap().unwrap();
    // The runner is gone, but an unread output packet still owns its storage.
    let remaining = client.snapshot().resources.flow_buffer_used;
    assert!(remaining >= reply.len() && remaining < reserved);
    drop(port.output);
    assert_eq!(client.snapshot().resources.flow_buffer_used, 0);
}
