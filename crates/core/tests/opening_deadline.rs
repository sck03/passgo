//! Real loopback failures remain bounded and may select another candidate only before OPEN.
#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
    config::Strategy,
};
use passgo_protocol::{Kind, Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test(start_paused = true)]
async fn tcp_and_udp_selection_share_one_total_deadline_and_release_admission() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stalled = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
            assert!(sockets.len() <= 16);
        }
    });
    let config:passgo_core::config::ClientConfig=toml::from_str(&format!("listen=['127.0.0.1:0']\ncarriers=['h2']\n[[nodes]]\nname='one'\nhost='127.0.0.1'\nport={}\nserver_name='localhost'\ntoken_env='TOKEN'\n",address.port())).unwrap();
    for kind in [Kind::Tcp, Kind::Udp] {
        let mut config = config.clone();
        config.routing.profile = passgo_core::route::Profile::ProxyAll;
        let node = config.nodes[0].clone();
        config.nodes = (0..16)
            .map(|index| {
                let mut node = node.clone();
                node.name = index.to_string();
                node
            })
            .collect();
        let client = Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).unwrap();
        let opening = async {
            match kind {
                Kind::Tcp => client
                    .open_tcp(Target::new("127.0.0.1", 9).unwrap(), FlowOptions::tcp())
                    .await
                    .map(|_| ()),
                Kind::Udp => client
                    .open_udp(
                        Target::new("127.0.0.1", 9).unwrap(),
                        FlowOptions::udp(false),
                    )
                    .await
                    .map(|_| ()),
            }
        };
        tokio::pin!(opening);
        assert!(futures_util::poll!(&mut opening).is_pending());
        assert_eq!(client.snapshot().resources.flows_used, 1);
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(matches!(
            opening.await,
            Err(Error::Protocol(passgo_protocol::Error::Timeout))
        ));
        assert_eq!(client.snapshot().resources.flows_used, 0);
        assert!(client.snapshot().flows.is_empty());
    }
    stalled.abort();
}

#[tokio::test]
async fn handshake_io_failure_can_fallback_without_replaying_a_target_open() {
    let fixture = support::Fixture::new(false).await;
    let broken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broken_address = broken.local_addr().unwrap();
    let broken_peer = tokio::spawn(async move {
        let (mut socket, _) = broken.accept().await.unwrap();
        socket.read_exact(&mut [0; 1]).await.unwrap();
    });
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = target.accept().await.unwrap();
        let (mut r, mut w) = socket.split();
        tokio::io::copy(&mut r, &mut w).await.unwrap();
        w.shutdown().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
    });
    let mut config = fixture.config(Protocol::Quota, Carrier::H2);
    config.node_strategy = Strategy::Fallback;
    let mut failed = config.nodes[0].clone();
    failed.name = "broken".into();
    failed.port = broken_address.port();
    config.nodes.insert(0, failed);
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let tunnel = tokio::time::timeout(
        Duration::from_secs(3),
        client.open_tcp(
            Target::new("127.0.0.1", address.port()).unwrap(),
            FlowOptions::tcp(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(client.snapshot().flows[0].node, "loopback");
    let (mut app, io) = tokio::io::duplex(1024);
    let forward = tokio::spawn(tunnel.forward_io(Box::new(io)));
    app.write_all(b"once").await.unwrap();
    app.shutdown().await.unwrap();
    let mut response = Vec::new();
    app.read_to_end(&mut response).await.unwrap();
    assert_eq!(response, b"once");
    forward.await.unwrap().unwrap();
    peer.await.unwrap();
    broken_peer.await.unwrap();
    fixture.server.shutdown().await;
}
