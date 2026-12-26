#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{
    Kind, Mode, Protocol, Target, WINDOW, quota::Class, session::Offer, wire::Frame,
};
use passgo_transport::{Carrier, ClientConnection};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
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
async fn duplicate_binding_is_rejected_without_reopening_or_closing_the_target() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let connection = ClientConnection::connect(
        fixture.server.addresses[0],
        "localhost",
        Some(&std::fs::read(&fixture.ca).unwrap()),
        Carrier::H2,
    )
    .await
    .unwrap();
    let mut primary = connection
        .open("localhost", "/passgo", &fixture.token, Protocol::Weave)
        .await
        .unwrap();
    let offer = Offer {
        kind: Kind::Tcp,
        modes: vec![Mode::Stream],
        repair: false,
        require_repair: false,
        queue_ms: 0,
        class: Class::Normal,
        min_packet: 0,
        window_bytes: WINDOW,
    };
    primary
        .send(&passgo_protocol::session::open_frame(
            Protocol::Weave,
            &Target::new(address.ip().to_string(), address.port()).unwrap(),
            &offer,
            0,
        ))
        .await
        .unwrap();
    let ok = primary.recv_control().await.unwrap();
    let session: [u8; 32] = ok.frame.data(1).unwrap().as_ref().try_into().unwrap();
    let (mut socket, _) = target.accept().await.unwrap();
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
