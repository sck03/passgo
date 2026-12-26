//! Inject faults between two authenticated H3 requests. A ciphertext's length
//! is not a frame boundary: it may also contain SEAL, an ACK or an MTU probe.
use super::{Carrier, Client, FlowOptions, Protocol, Target, UdpSocket, support};
use bytes::Bytes;
use passgo_protocol::wire::Frame;
use passgo_transport::{ClientConnection, Gateway, Identity, Stream, h3_endpoint, serve_h3, tls};
use std::{sync::Arc, time::Duration};
use tokio::time;
use tokio_util::sync::CancellationToken;

pub(super) async fn downstream_erasure(modes: &[bool], delay_pair: bool) {
    let fixture = support::Fixture::new(false).await;
    for &repair in modes {
        let ca = std::fs::read(&fixture.ca).unwrap();
        let key = std::fs::read(&fixture.server_config.private_key).unwrap();
        let upstream = ClientConnection::connect(
            fixture.server.addresses[0],
            "localhost",
            Some(&ca),
            Carrier::H3,
        )
        .await
        .unwrap();
        let caps = upstream
            .capabilities("localhost", &fixture.token)
            .await
            .unwrap();
        let mut origin = upstream
            .open("localhost", "/passgo", &fixture.token, Protocol::Folio)
            .await
            .unwrap();
        origin.activate_datagrams();
        let endpoint = h3_endpoint(
            "127.0.0.1:0".parse().unwrap(),
            tls::server(&ca, &key, b"h3").unwrap(),
        )
        .unwrap();
        let mut config = fixture.config(Protocol::Folio, Carrier::H3);
        config.nodes[0].port = endpoint.local_addr().unwrap().port();
        let (incoming, mut requests) = tokio::sync::mpsc::channel(1);
        let expected = fixture.token.clone();
        let stop = CancellationToken::new();
        let gateway = Gateway {
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
            authenticate: Arc::new(move |token| {
                (token == expected).then(|| Identity {
                    id: "relay".into(),
                    cancel: CancellationToken::new(),
                })
            }),
            capabilities: Arc::new(move |_| caps.clone()),
            download: None,
            incoming,
            path: "/passgo".into(),
        };
        let serving = tokio::spawn(serve_h3(endpoint, gateway, stop.clone()));
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer = target.local_addr().unwrap();
        let mut options = FlowOptions::udp(true);
        options.require_repair = repair;
        options.repair = repair;
        let open = client.open_udp(
            Target::new(peer.ip().to_string(), peer.port()).unwrap(),
            options,
        );
        let bridge = async {
            let mut downstream = requests.recv().await.unwrap().stream;
            downstream.activate_datagrams();
            origin
                .send(&downstream.recv_control().await.unwrap().frame)
                .await
                .unwrap();
            let ok = origin.recv_control().await.unwrap().frame;
            assert_eq!(ok.text(1).unwrap(), "native-dgram");
            assert_eq!(
                ok.text(2).unwrap(),
                if repair { "page-repair" } else { "plain" }
            );
            downstream.send(&ok).await.unwrap();
            downstream
        };
        let (flow, mut relay) =
            time::timeout(Duration::from_secs(8), async { tokio::join!(open, bridge) })
                .await
                .unwrap();
        let mut flow = flow.unwrap();
        // Keep the runtime from auto-advancing while sockets are pending, and
        // independently enforce the same four-second real-time failure bound.
        let (cancel, wait) = std::sync::mpsc::channel::<()>();
        let watchdog =
            tokio::task::spawn_blocking(move || wait.recv_timeout(Duration::from_secs(4)));
        let stage = std::cell::Cell::new("seed");
        let exchange = async {
            flow.send(Bytes::from_static(b"seed")).await.unwrap();
            loop {
                let event = relay.recv().await.unwrap();
                if event.native {
                    origin.send_native(&event.frame).await.unwrap();
                    break;
                }
                assert_eq!(event.frame.op, "SEAL");
                origin.send(&event.frame).await.unwrap();
            }
            let (_, remote) = target.recv_from(&mut [0; 8]).await.unwrap();
            stage.set("originals and seal");
            time::pause();
            for seq in 0..4u8 {
                target.send_to(&[seq; 900], remote).await.unwrap();
            }
            let originals = collect_page(&mut origin, &relay, repair).await;
            stage.set("surviving originals");
            let mut seen = [false; 4];
            let mut receive = async |flow: &mut passgo_core::client::UdpTunnel, expected: u8| {
                let data = flow.recv().await.unwrap();
                assert_eq!(data.as_ref(), &[expected; 900]);
                assert!(!std::mem::replace(&mut seen[expected as usize], true));
            };
            // Send each survivor once. An application read acknowledges that
            // the receiver processed the page, not just its transport inbox.
            for i in if delay_pair { 2..3 } else { 1..4 } {
                relay.send_native(&originals[i]).await.unwrap();
                receive(&mut flow, i as u8).await;
            }
            if repair {
                stage.set("parity");
                time::advance(Duration::from_millis(4)).await;
                let parity = origin.recv().await.unwrap();
                assert!(parity.native && parity.frame.op == "PARITY");
                assert_eq!(parity.frame.uint(0).unwrap(), 0);
                relay.send_native(&parity.frame).await.unwrap();
                if delay_pair {
                    stage.set("last survivor");
                    relay.send_native(&originals[3]).await.unwrap();
                    receive(&mut flow, 3).await;
                    time::advance(Duration::from_millis(180)).await;
                    time::resume();
                    stage.set("late original 1");
                    relay.send_native(&originals[1]).await.unwrap();
                    receive(&mut flow, 1).await;
                    // Expired parity must not fill the last hole and thereby
                    // mask a receiver which discards the real late original.
                    assert!(
                        time::timeout(Duration::from_millis(30), flow.recv())
                            .await
                            .is_err()
                    );
                    stage.set("late original 0");
                    relay.send_native(&originals[0]).await.unwrap();
                } else {
                    stage.set("recovery");
                }
                receive(&mut flow, 0).await;
            }
            if !delay_pair {
                time::resume();
            }
            assert_eq!(seen, [repair, true, true, true]);
            stage.set("duplicate check");
            assert!(
                time::timeout(Duration::from_millis(150), flow.recv())
                    .await
                    .is_err()
            );
        };
        tokio::select! {
            _ = watchdog => panic!("timeout stage={} repair={repair} delay_pair={delay_pair}", stage.get()),
            () = exchange => { cancel.send(()).unwrap(); }
        }
        drop(flow);
        stop.cancel();
        serving.await.unwrap().unwrap();
    }
    fixture.server.shutdown().await;
}

async fn collect_page(origin: &mut Stream, relay: &Stream, repair: bool) -> [Frame; 4] {
    let mut originals = [None, None, None, None];
    let mut sealed = false;
    for _ in 0..4 + usize::from(repair) {
        let event = origin.recv().await.unwrap();
        let frame = event.frame;
        if !event.native {
            assert!(repair && !sealed && frame.op == "SEAL");
            assert_eq!((frame.uint(0).unwrap(), frame.uint(1).unwrap()), (0, 0));
            assert_eq!(frame.get(2).unwrap().a().unwrap().len(), 4);
            relay.send(&frame).await.unwrap();
            sealed = true;
            continue;
        }
        let seq = if repair {
            assert_eq!(frame.op, "SYMBOL");
            assert_eq!(frame.uint(0).unwrap(), 0);
            assert_eq!(frame.uint(1).unwrap(), frame.uint(2).unwrap());
            frame.uint(2).unwrap()
        } else {
            assert_eq!(frame.op, "PACKET");
            frame.uint(0).unwrap()
        };
        assert!(originals[seq as usize].replace(frame).is_none());
    }
    assert_eq!(repair, sealed);
    originals.map(Option::unwrap)
}
