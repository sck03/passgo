#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    config::PortStrategy,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_primary_port_fails_over_before_the_only_target_open() {
    let fixture = support::Fixture::new(false).await;
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_port = silent.local_addr().unwrap().port();
    let stalled = tokio::spawn(async move {
        let (socket, _) = silent.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(socket);
    });
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let echo = tokio::spawn(async move {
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
    let mut config = fixture.config(Protocol::Quota, Carrier::H2);
    let valid = config.nodes[0].port;
    config.nodes[0].port = silent_port;
    config.nodes[0].ports = vec![valid];
    config.nodes[0].port_strategy = PortStrategy::Ordered;
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let tunnel = timeout(
        Duration::from_secs(3),
        client.open_tcp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            FlowOptions::tcp(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        client.flow_view(tunnel.flow_id()).unwrap().node_port,
        Some(valid)
    );
    let (mut app, core) = tokio::io::duplex(4096);
    let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
    app.write_all(b"one-open").await.unwrap();
    app.shutdown().await.unwrap();
    let mut output = Vec::new();
    app.read_to_end(&mut output).await.unwrap();
    assert_eq!(&output, b"one-open");
    forward.await.unwrap().unwrap();
    echo.await.unwrap();
    stalled.abort();
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_listener_ports_use_the_same_server_and_device() {
    let fixture = support::Fixture::configured(false, |config| {
        config.listen = vec![
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        ]
    })
    .await;
    assert_eq!(fixture.server.addresses.len(), 2);
    let ports: Vec<_> = fixture
        .server
        .addresses
        .iter()
        .map(|address| address.port())
        .collect();
    assert_ne!(ports[0], ports[1]);
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        for _ in 0..8 {
            let (mut socket, _) = target.accept().await.unwrap();
            let (mut read, mut write) = socket.split();
            tokio::io::copy(&mut read, &mut write).await.unwrap();
            write.shutdown().await.unwrap();
        }
    });
    let mut config = fixture.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].ports = vec![ports[1]];
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    for _ in 0..8 {
        let tunnel = client
            .open_tcp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await
            .unwrap();
        assert!(
            ports.contains(
                &client
                    .flow_view(tunnel.flow_id())
                    .unwrap()
                    .node_port
                    .unwrap()
            )
        );
        let (mut app, core) = tokio::io::duplex(4096);
        let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
        app.write_all(b"same-device").await.unwrap();
        app.shutdown().await.unwrap();
        let mut out = Vec::new();
        app.read_to_end(&mut out).await.unwrap();
        assert_eq!(&out, b"same-device");
        forward.await.unwrap().unwrap();
    }
    echo.await.unwrap();
    assert_eq!(client.snapshot().resources.flows_used, 0);
    fixture.server.shutdown().await;
}
