#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_control::Command;
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
    config::Strategy,
};
use passgo_protocol::{Error as Reject, Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test]
async fn mandatory_udp_repair_narrows_the_offer_before_carrier_setup() {
    use passgo_protocol::Mode;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = support::Fixture::new(false).await;
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    for protocol in [Protocol::Mosaic, Protocol::Folio] {
        let mut config = fixture.config(protocol, Carrier::H3);
        config.rules.push(
            toml::from_str("name = 'repair'\naction = 'proxy'\n[requirements]\nrepair = true\n")
                .unwrap(),
        );
        let token = fixture.token.clone();
        let lookups = Arc::new(AtomicUsize::new(0));
        let count = lookups.clone();
        let client = Client::with_credentials(
            config,
            Arc::new(move |_| {
                count.fetch_add(1, Ordering::Relaxed);
                Some(token.clone())
            }),
        )
        .unwrap();
        let before = lookups.load(Ordering::Relaxed);
        let mut stream_only = FlowOptions::udp(false);
        stream_only.modes = vec![Mode::StreamDgram];
        assert!(matches!(
            client.open_udp(target.clone(), stream_only).await,
            Err(Error::Protocol(Reject::ModeUnavailable))
        ));
        assert_eq!(lookups.load(Ordering::Relaxed), before);
        assert_eq!(client.snapshot().resources.flows_used, 0);

        let mut flexible = FlowOptions::udp(false);
        flexible.modes.reverse();
        let mut flow = client.open_udp(target.clone(), flexible).await.unwrap();
        let view = client.flow_view(flow.flow_id()).unwrap();
        assert_eq!(view.mode, "native-dgram");
        assert!(view.datagrams.is_some());
        flow.send(Bytes::from_static(b"one")).await.unwrap();
        let mut buf = [0; 32];
        let (n, from) = tokio::time::timeout(Duration::from_secs(3), peer.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"one");
        peer.send_to(&buf[..n], from).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), flow.recv())
                .await
                .unwrap()
                .unwrap(),
            b"one"[..]
        );
        flow.close().await;
    }
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn quic_sized_udp_requires_a_delivery_that_meets_the_actual_path_capacity() {
    let fixture = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let client = fixture.client(protocol, Carrier::H3);
        let mut tunnel = client
            .open_udp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::udp(false).packet_size(1200),
            )
            .await
            .unwrap();
        let view = client.snapshot().flows[0].clone();
        assert!(matches!(
            view.mode.as_str(),
            "stream-dgram" | "native-dgram"
        ));
        assert!(tunnel.packet_limit() >= 1200);
        let payload = Bytes::from(vec![0x5a; 1200]);
        tunnel.send(payload.clone()).await.unwrap();
        let mut packet = [0; 16001];
        let (n, peer) = tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&packet[..n], &payload);
        socket.send_to(&packet[..n], peer).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), tunnel.recv())
                .await
                .unwrap()
                .unwrap(),
            payload
        );
        tunnel.close().await;
        let native = client
            .open_udp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::udp(true).packet_size(1200),
            )
            .await;
        if let Ok(mut native) = native {
            assert_eq!(client.snapshot().flows[0].mode, "native-dgram");
            assert!(native.packet_limit() >= 1200);
            native.send(payload.clone()).await.unwrap();
            let (n, peer) =
                tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut packet))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(&packet[..n], &payload);
            socket.send_to(&packet[..n], peer).await.unwrap();
            assert_eq!(native.recv().await.unwrap(), payload);
            native.close().await;
        } else {
            assert!(matches!(
                native,
                Err(Error::Protocol(
                    Reject::ModeUnavailable | Reject::Capability | Reject::TooLarge
                ))
            ));
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), socket.recv_from(&mut packet))
                .await
                .is_err()
        );
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_full_duplex_preserves_backpressure_and_half_closes() {
    use std::cell::Cell;
    #[derive(Debug, Default)]
    struct Progress {
        sent: Cell<usize>,
        received: Cell<usize>,
        shutdown: Cell<bool>,
        eof: Cell<bool>,
    }
    let fixture = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let client = fixture.client(protocol, carrier);
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let (peer, _) = listener.accept().await.unwrap();
            let (app, io) = tokio::io::duplex(97);
            let mut transfer = tokio::spawn(tunnel.forward_io(Box::new(io)));
            async fn endpoint<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
                socket: T,
                send: u8,
                receive: u8,
                progress: &Progress,
            ) {
                let (mut read, mut write) = tokio::io::split(socket);
                let outgoing = async {
                    let bytes = vec![send; 262_193];
                    while progress.sent.get() < bytes.len() {
                        let n = write.write(&bytes[progress.sent.get()..]).await.unwrap();
                        assert_ne!(n, 0);
                        progress.sent.update(|sent| sent + n);
                    }
                    write.shutdown().await.unwrap();
                    progress.shutdown.set(true);
                };
                let incoming = async {
                    let mut bytes = Vec::new();
                    while read.read_buf(&mut bytes).await.unwrap() != 0 {
                        progress.received.set(bytes.len());
                        assert!(bytes.len() <= 262_193);
                    }
                    progress.eof.set(true);
                    assert_eq!(bytes, vec![receive; 262_193]);
                };
                tokio::join!(outgoing, incoming);
            }
            let (local, remote) = (Progress::default(), Progress::default());
            let started = std::time::Instant::now();
            let result = tokio::time::timeout(Duration::from_secs(15), async {
                tokio::join!(endpoint(app, 1, 2, &local), endpoint(peer, 2, 1, &remote));
                (&mut transfer).await.unwrap().unwrap();
            })
            .await;
            let budget = client.snapshot().budget;
            eprintln!(
                "{protocol:?}/{carrier:?} elapsed={:?} data={} control={}",
                started.elapsed(),
                budget.encoded_data_bytes,
                budget.control_bytes
            );
            if result.is_err() {
                let finished = transfer.is_finished();
                transfer.abort();
                panic!(
                    "full duplex stalled: {protocol:?}/{carrier:?} app={local:?} peer={remote:?} forward_done={finished}"
                );
            }
        }
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_requirements_filter_protocols_before_any_open() {
    let fixture = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let target = Target::new(address.ip().to_string(), address.port()).unwrap();
    let mut options = FlowOptions::tcp();
    options.require_repair = true;
    let locked = fixture.client(Protocol::Anchor, Carrier::H3);
    assert!(matches!(
        locked.open_tcp(target.clone(), options.clone()).await,
        Err(Error::Protocol(Reject::ModeUnavailable))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );

    let mut config = fixture.config(Protocol::Anchor, Carrier::H3);
    config.protocols = Protocol::ALL.to_vec();
    config.protocol_strategy = Strategy::Fallback;
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let tunnel = client.open_tcp(target, options).await.unwrap();
    assert_eq!(client.snapshot().flows[0].protocol, "Folio");
    let (mut peer, _) = listener.accept().await.unwrap();
    let (mut local, io) = tokio::io::duplex(128);
    let forwarding = tokio::spawn(tunnel.forward_io(Box::new(io)));
    let echo = tokio::spawn(async move {
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        peer.write_all(&bytes).await.unwrap();
        peer.shutdown().await.unwrap();
    });
    local
        .write_all(b"small reliable repair flow")
        .await
        .unwrap();
    local.shutdown().await.unwrap();
    let mut result = Vec::new();
    local.read_to_end(&mut result).await.unwrap();
    assert_eq!(result, b"small reliable repair flow");
    forwarding.await.unwrap().unwrap();
    echo.await.unwrap();

    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let mut options = FlowOptions::udp(true);
    options.queue_ms = 100;
    let flow = client
        .open_udp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            options,
        )
        .await
        .unwrap();
    assert_eq!(client.snapshot().flows[0].protocol, "Quota");
    flow.close().await;
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn stop_then_start_cancels_in_progress_connection_and_releases_slot() {
    let fixture = support::Fixture::new(false).await;
    let blackhole = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = fixture.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].port = blackhole.local_addr().unwrap().port();
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let pending = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .open_tcp(Target::new("127.0.0.1", 9).unwrap(), FlowOptions::tcp())
                .await
        })
    };
    let (_socket, _) = tokio::time::timeout(Duration::from_secs(2), blackhole.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(
        client
            .command(Command::Stop {
                expected_instance: client.snapshot().instance,
                expected_generation: 1
            })
            .await
            .error
            .is_none()
    );
    assert!(
        client
            .command(Command::Start {
                expected_instance: client.snapshot().instance,
                expected_generation: 2
            })
            .await
            .error
            .is_none()
    );
    let result = tokio::time::timeout(Duration::from_millis(300), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(client.snapshot().running);
    assert!(client.snapshot().flows.is_empty());
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_connection_churn_keeps_new_streams_alive_without_business_retries() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let stages = Arc::new([const { AtomicUsize::new(0) }; 4]);
    let fixture = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let target = Target::new(address.ip().to_string(), address.port()).unwrap();
    let peers = tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..96 {
            let (mut socket, _) = listener.accept().await.unwrap();
            tasks.spawn(async move {
                let (mut r, mut w) = socket.split();
                tokio::io::copy(&mut r, &mut w).await.unwrap();
                w.shutdown().await.unwrap();
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
    });
    let mut workers = tokio::task::JoinSet::new();
    for worker in 0..4 {
        let progress = stages.clone();
        let config = fixture.config(Protocol::Quota, Carrier::H3);
        let token = fixture.token.clone();
        let target = target.clone();
        workers.spawn(async move {
            for round in 0..24 {
                progress[worker].store(round * 4, Relaxed);
                let mut config = config.clone();
                config.protocols = vec![Protocol::ALL[round % Protocol::ALL.len()]];
                let token = token.clone();
                let client =
                    Client::with_credentials(config, Arc::new(move |_| Some(token.clone())))
                        .unwrap();
                let tunnel = client
                    .open_tcp(target.clone(), FlowOptions::tcp())
                    .await
                    .unwrap_or_else(|e| panic!("open worker={worker} round={round}: {e:?}"));
                progress[worker].store(round * 4 + 1, Relaxed);
                let (mut app, io) = tokio::io::duplex(128);
                let flow = tokio::spawn(tunnel.forward_io(Box::new(io)));
                let data = [worker as u8, round as u8];
                app.write_all(&data).await.unwrap();
                app.shutdown().await.unwrap();
                progress[worker].store(round * 4 + 2, Relaxed);
                let mut result = Vec::new();
                app.read_to_end(&mut result).await.unwrap();
                assert_eq!(result, data);
                progress[worker].store(round * 4 + 3, Relaxed);
                flow.await.unwrap().unwrap();
            }
            progress[worker].store(96, Relaxed);
        });
    }
    tokio::time::timeout(Duration::from_secs(45), async {
        while let Some(result) = workers.join_next().await {
            result.unwrap();
        }
        peers.await.unwrap();
    })
    .await
    .unwrap_or_else(|_| {
        let progress = stages
            .iter()
            .map(|v| {
                let n = v.load(Relaxed);
                let stage = if n == 96 {
                    "done"
                } else {
                    ["open", "write", "read EOF", "forward shutdown"][n % 4]
                };
                (n / 4, stage)
            })
            .collect::<Vec<_>>();
        panic!("H3 churn deadline: worker (round, stage) {progress:?}; all done means peer drain");
    });
    fixture.server.shutdown().await;
}
