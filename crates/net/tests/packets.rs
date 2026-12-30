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
    io::AsyncWriteExt,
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
    let slots = port.input.max_capacity();
    assert_eq!(port.output.max_capacity(), slots);
    assert!(packet_port(large, 1500).unwrap().0.input.max_capacity() > slots);
    let reserved = small.snapshot().resources.flow_buffer_used;
    // Three internal queues can retain full reassembled packets, even with a
    // smaller interface MTU. The reply queue and fragment metadata also count.
    let queue_bytes = 4 * (1500 + std::mem::size_of::<Vec<u8>>())
        + 3 * (9000 + std::mem::size_of::<Vec<u8>>())
        + 2 * std::mem::size_of::<std::net::SocketAddr>();
    assert!(reserved > slots * queue_bytes + 16 * 9000);
    let mut adapters = Vec::new();
    loop {
        let before = small.snapshot().resources.flow_buffer_used;
        match packet_port(small.clone(), 1500) {
            Ok(adapter) => {
                adapters.push(adapter);
                assert!(
                    adapters.len() < 32,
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
        let slots = port.input.max_capacity();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(runner.run(false, cancel.clone()));
        let header = if v6 { 48 } else { 28 };
        let mut data = vec![0; 1500];
        // Consume and replenish each queue repeatedly; capacity is a bound on
        // retained storage, never a limit on the number or total bytes relayed.
        for sequence in 0..slots * 3 + 2 {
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
    assert_eq!(client.snapshot().resources.flow_buffer_used, reserved);
    // The runner is gone, but an unread output packet still owns its storage.
    drop(port.output);
    assert_eq!(client.snapshot().resources.flow_buffer_used, 0);
}
