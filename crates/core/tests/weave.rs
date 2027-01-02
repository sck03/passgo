#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Mode, Protocol, Target, WINDOW, session::Offer, wire::Frame};
use passgo_transport::{Carrier, ClientConnection};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    time::timeout,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_carriers_share_one_target_and_preserve_duplex_half_close() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let mut config = fixture.config(Protocol::Weave, Carrier::H2);
    config.carriers = vec![Carrier::H2, Carrier::H3];
    config.resources.buffer_bytes = 32 * 1024 * 1024;
    config.resources.window_bytes = 2 * 1024 * 1024;
    config.upload_bytes_per_second = 0;
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let socket = tokio::spawn(async move {
        let (mut socket, _) = target.accept().await.unwrap();
        let (mut read, mut write) = socket.split();
        tokio::io::copy(&mut read, &mut write).await.unwrap();
        write.shutdown().await.unwrap();
        assert!(
            timeout(Duration::from_millis(100), target.accept())
                .await
                .is_err()
        );
    });
    let tunnel = client
        .open_tcp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            FlowOptions::tcp(),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "{error:?}: {:?}",
                client
                    .snapshot()
                    .events
                    .iter()
                    .map(|event| &event.reason)
                    .collect::<Vec<_>>()
            )
        });
    let view = client.flow_view(tunnel.flow_id()).unwrap();
    assert_eq!(view.carrier, "H2");
    assert_eq!(view.download_carrier, "H3");
    assert_eq!(view.negotiated_window, Some(2 * 1024 * 1024));
    let (app, core) = tokio::io::duplex(WINDOW);
    let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
    let (mut read, mut write) = tokio::io::split(app);
    let data: Vec<u8> = (0..4 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    timeout(Duration::from_secs(15), async {
        tokio::join!(
            async {
                write.write_all(&data).await.unwrap();
                write.shutdown().await.unwrap();
            },
            async {
                let mut received = vec![0; data.len()];
                read.read_exact(&mut received).await.unwrap();
                assert_eq!(received, data);
                assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
            }
        );
        forward.await.unwrap().unwrap();
        socket.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(client.snapshot().resources.flows_used, 0);
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_setup_timeout_retains_the_open_trace_and_does_not_redial_the_target() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    let (front, silent_udp) = support::tcp_udp_pair().await;
    let mut config = fixture.config(Protocol::Weave, Carrier::H2);
    config.nodes[0].port = front.local_addr().unwrap().port();
    config.carriers.push(Carrier::H3);
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let mut logs = client.subscribe_event_log();
    let remote = fixture.server.addresses[0];
    let bridge = tokio::spawn(async move {
        let (mut incoming, _) = front.accept().await.unwrap();
        let mut outgoing = tokio::net::TcpStream::connect(remote).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut incoming, &mut outgoing).await;
    });
    let tunnel = timeout(
        Duration::from_secs(8),
        client.open_tcp(destination, FlowOptions::tcp()),
    )
    .await
    .unwrap()
    .unwrap();
    let view = client.flow_view(tunnel.flow_id()).unwrap();
    assert_eq!(view.carrier, "H2");
    assert_eq!(view.download_carrier, "H2");
    let mut packet = [0; 2048];
    assert!(silent_udp.try_recv_from(&mut packet).unwrap().0 >= 1200);
    let setup = logs.try_recv().unwrap().reason;
    assert!(setup.starts_with("SETUP_TIMEOUT ") && setup.contains(" stage=handshake "));
    assert_eq!(setup.matches(" carrier=").count(), 1);
    assert_eq!(setup.matches(" stage=").count(), 1);
    assert!(setup.contains("setup_trial=true") && setup.contains("setup_budget_ms=2000"));
    assert!(setup.contains("setup_elapsed_ms=") && setup.contains("outcome=unknown"));
    assert!(setup.contains("setup_source=budget"));
    assert!(setup.contains("setup_origin=download-bind"));
    assert!(setup.contains("protocol=Weave carrier=H3"));
    assert!(setup.contains(" trace=") && setup.contains(" setup_trace="));
    assert!(!setup.contains(&fixture.token) && !setup.contains("127.0.0.1"));
    let opened = logs.try_recv().unwrap();
    assert_eq!(opened.log_level(), Some("info"));
    assert_eq!(opened.flow_id, Some(tunnel.flow_id()));
    assert!(opened.reason.contains("outcome=opened") && opened.reason.contains("carrier=H2"));
    let trace = setup
        .split_whitespace()
        .find(|p| p.starts_with("trace="))
        .unwrap();
    assert!(opened.reason.contains(trace));
    let mut socket = target.accept().await.unwrap().0;
    let (mut app, io) = tokio::io::duplex(32);
    let forward = tokio::spawn(tunnel.forward_io(Box::new(io)));
    timeout(Duration::from_secs(4), async {
        socket.write_u8(15).await.unwrap();
        socket.shutdown().await.unwrap();
        assert_eq!(app.read_u8().await.unwrap(), 15);
        app.shutdown().await.unwrap();
        forward.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    let completed = logs.try_recv().unwrap();
    assert_eq!(completed.flow_id, opened.flow_id);
    assert!(completed.reason.starts_with("FLOW_AFTER_SETUP "));
    assert!(completed.reason.contains("outcome=completed"));
    assert!(completed.reason.contains(trace));
    assert!(logs.try_recv().is_err());
    assert!(
        timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
    bridge.abort();
    let _ = bridge.await;
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_request_per_connection_still_binds_without_another_target() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    for carrier in [Carrier::H2, Carrier::H3] {
        let mut config = fixture.config(Protocol::Weave, carrier);
        config.resources.streams = 1;
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let tunnel = client
            .open_tcp(destination.clone(), FlowOptions::tcp())
            .await
            .unwrap();
        assert_eq!(client.snapshot().resources.connections_used, 2);
        let mut socket = target.accept().await.unwrap().0;
        let (mut app, io) = tokio::io::duplex(32);
        let forward = tokio::spawn(tunnel.forward_io(Box::new(io)));
        timeout(Duration::from_secs(4), async {
            app.write_u8(8).await.unwrap();
            assert_eq!(socket.read_u8().await.unwrap(), 8);
            socket.write_u8(9).await.unwrap();
            assert_eq!(app.read_u8().await.unwrap(), 9);
            socket.shutdown().await.unwrap();
            app.shutdown().await.unwrap();
            forward.await.unwrap().unwrap();
        })
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_millis(100), target.accept())
                .await
                .is_err()
        );
        assert_eq!(client.snapshot().resources.flows_used, 0);
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_reliable_udp_needs_a_download_binding() {
    let fixture = support::Fixture::new(false).await;
    let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    for native in [true, false] {
        let mut config = fixture.config(Protocol::Weave, Carrier::H3);
        config.carriers = vec![Carrier::H3, Carrier::H2];
        config.resources.streams = 1;
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let mut options = FlowOptions::udp(native);
        if !native {
            options.modes = vec![Mode::StreamDgram];
        }
        let mut flow = client.open_udp(destination.clone(), options).await.unwrap();
        let view = client.flow_view(flow.flow_id()).unwrap();
        assert_eq!(view.carrier, "H3");
        assert_eq!(view.download_carrier, if native { "H3" } else { "H2" });
        assert_eq!(
            view.profile,
            if native {
                "native-primary"
            } else {
                "split-download"
            }
        );
        assert_eq!(
            client.snapshot().resources.connections_used,
            if native { 1 } else { 2 }
        );
        timeout(Duration::from_secs(4), async {
            let mut data = [0; 32];
            flow.send(bytes::Bytes::from_static(b"query"))
                .await
                .unwrap();
            let (size, peer) = target.recv_from(&mut data).await.unwrap();
            assert_eq!(&data[..size], b"query");
            target.send_to(b"answer", peer).await.unwrap();
            assert_eq!(flow.recv().await.unwrap().as_ref(), b"answer");
            flow.close().await;
        })
        .await
        .unwrap();
        assert_eq!(client.snapshot().resources.flows_used, 0);
    }
    fixture.server.shutdown().await;
}

async fn open_primary(
    fixture: &support::Fixture,
    target: &TcpListener,
    carrier: Carrier,
) -> (
    Arc<ClientConnection>,
    passgo_transport::Stream,
    [u8; 32],
    tokio::net::TcpStream,
) {
    let (connection, primary, session) =
        open_request(fixture, target.local_addr().unwrap(), carrier, Offer::tcp()).await;
    let (socket, _) = target.accept().await.unwrap();
    (connection, primary, session, socket)
}

async fn open_request(
    fixture: &support::Fixture,
    address: std::net::SocketAddr,
    carrier: Carrier,
    mut offer: Offer,
) -> (Arc<ClientConnection>, passgo_transport::Stream, [u8; 32]) {
    let connection = ClientConnection::connect(
        fixture.server.addresses[0],
        "localhost",
        Some(&std::fs::read(&fixture.ca).unwrap()),
        carrier,
    )
    .await
    .unwrap();
    let mut primary = connection
        .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
        .await
        .unwrap();
    let packet = offer.bind_path(primary.native_limit()).unwrap();
    primary.activate_datagrams();
    primary
        .send(&passgo_protocol::session::open_frame(
            Protocol::Weave,
            &Target::new(address.ip().to_string(), address.port()).unwrap(),
            &offer,
            packet,
        ))
        .await
        .unwrap();
    let ok = primary.recv_control().await.unwrap();
    let negotiated = passgo_protocol::session::read_ok(&ok.frame, Protocol::Weave, &offer).unwrap();
    (connection, primary, negotiated.lease.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_and_already_active_udp_reject_bind_without_losing_the_reply() {
    let fixture = support::Fixture::new(false).await;
    let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for carrier in [Carrier::H3, Carrier::H2] {
        let native = carrier == Carrier::H3;
        let (connection, mut primary, session) = open_request(
            &fixture,
            target.local_addr().unwrap(),
            carrier,
            Offer::udp(native),
        )
        .await;
        let packet = Frame::new(
            Protocol::Weave,
            "PACKET",
            vec![0u64.into(), bytes::Bytes::from_static(b"query").into()],
        );
        timeout(Duration::from_secs(4), async {
            let mut buf = [0; 16];
            // Native BIND is invalid even before business. For stream-dgram,
            // ensure the target has received the first packet before BIND.
            let mut peer = None;
            if !native {
                primary.send(&packet).await.unwrap();
                peer = Some(target.recv_from(&mut buf).await.unwrap());
            }
            let mut extra = connection
                .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
                .await
                .unwrap();
            extra
                .send(&passgo_protocol::weave::bind(session, [9; 16]))
                .await
                .unwrap();
            let rejected = extra.recv_control().await.unwrap().frame;
            assert_eq!(rejected.op, "RESET");
            assert_eq!(rejected.text(0).unwrap(), "CAPABILITY");
            let (size, peer) = match peer {
                Some(peer) => peer,
                None => {
                    primary.send_native(&packet).await.unwrap();
                    target.recv_from(&mut buf).await.unwrap()
                }
            };
            assert_eq!(&buf[..size], b"query");
            target.send_to(b"response", peer).await.unwrap();
            let reply = primary.recv().await.unwrap();
            assert_eq!(reply.native, native);
            assert_eq!(reply.frame.data(1).unwrap().as_ref(), b"response");
            primary
                .send(&Frame::new(Protocol::Weave, "CLOSE", vec!["NORMAL".into()]))
                .await
                .unwrap();
            primary.finish().await.unwrap();
            assert!(matches!(
                primary.recv_control().await,
                Err(passgo_transport::Error::Eof)
            ));
        })
        .await
        .unwrap();
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_greeting_and_fin_wait_for_the_bound_download() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for (upload, download) in [(Carrier::H2, Carrier::H3), (Carrier::H3, Carrier::H2)] {
        let (_owner, mut primary, session, mut socket) =
            open_primary(&fixture, &target, upload).await;
        // An eager target (e.g. SMTP) can send and half-close while the
        // second authenticated HTTP request is still being prepared.
        socket.write_all(b"220 ready\r\n").await.unwrap();
        socket.shutdown().await.unwrap();
        assert!(
            timeout(Duration::from_millis(120), primary.recv_control())
                .await
                .is_err(),
            "target bytes or FIN escaped on the upload before BIND"
        );
        let conn = ClientConnection::connect(
            fixture.server.addresses[0],
            "localhost",
            Some(&std::fs::read(&fixture.ca).unwrap()),
            download,
        )
        .await
        .unwrap();
        let mut stream = conn
            .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
            .await
            .unwrap();
        stream
            .send(&passgo_protocol::weave::bind(session, [3; 16]))
            .await
            .unwrap();
        timeout(Duration::from_secs(3), async {
            passgo_protocol::weave::validate_bound(
                &stream.recv_control().await.unwrap().frame,
                [3; 16],
            )
            .unwrap();
            let mut received = Vec::new();
            loop {
                let frame = stream.recv_control().await.unwrap().frame;
                assert_eq!(frame.uint(0).unwrap(), received.len() as u64);
                if frame.op == "FIN" {
                    break;
                }
                assert_eq!(frame.op, "BYTES");
                received.extend_from_slice(&frame.data(1).unwrap());
            }
            assert_eq!(&received, b"220 ready\r\n");
        })
        .await
        .unwrap();
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_binding_cannot_move_a_download_after_primary_business() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (conn, mut primary, session, mut socket) =
        open_primary(&fixture, &target, Carrier::H2).await;
    timeout(Duration::from_secs(4), async {
        primary
            .send(&Frame::new(
                Protocol::Weave,
                "BYTES",
                vec![0u64.into(), bytes::Bytes::from_static(b"x").into()],
            ))
            .await
            .unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), b'x');
        assert_eq!(primary.recv_control().await.unwrap().frame.op, "COMMIT");
        let mut late = conn
            .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
            .await
            .unwrap();
        late.send(&passgo_protocol::weave::bind(session, [4; 16]))
            .await
            .unwrap();
        let rejected = late.recv_control().await.unwrap();
        assert_eq!(rejected.frame.op, "RESET");
        assert_eq!(rejected.frame.text(0).unwrap(), "CAPABILITY");
        socket.write_u8(42).await.unwrap();
        let download = primary.recv_control().await.unwrap().frame;
        assert_eq!(download.op, "BYTES");
        assert_eq!(download.data(1).unwrap().as_ref(), &[42]);
    })
    .await
    .unwrap();
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_binding_is_rejected_without_reopening_or_closing_the_target() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (connection, primary, session, mut socket) =
        open_primary(&fixture, &target, Carrier::H2).await;
    let mut download = connection
        .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
        .await
        .unwrap();
    download
        .send(&passgo_protocol::weave::bind(session, [1; 16]))
        .await
        .unwrap();
    passgo_protocol::weave::validate_bound(&download.recv_control().await.unwrap().frame, [1; 16])
        .unwrap();
    let mut duplicate = connection
        .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
        .await
        .unwrap();
    duplicate
        .send(&passgo_protocol::weave::bind(session, [2; 16]))
        .await
        .unwrap();
    let rejected = duplicate.recv_control().await.unwrap();
    assert_eq!(rejected.frame.op, "RESET");
    assert_eq!(rejected.frame.text(0).unwrap(), "CAPABILITY");
    primary
        .send(&Frame::new(
            Protocol::Weave,
            "BYTES",
            vec![0u64.into(), bytes::Bytes::from_static(b"still-live").into()],
        ))
        .await
        .unwrap();
    let mut data = [0; 10];
    timeout(Duration::from_secs(2), socket.read_exact(&mut data))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&data, b"still-live");
    assert!(
        timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
    drop(primary);
    drop(download);
    drop(duplicate);
    drop(socket);
    drop(connection);
    fixture.server.shutdown().await;
}
