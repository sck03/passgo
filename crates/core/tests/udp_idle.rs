#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn direct_udp_idle_reclaims_flow_and_sender_without_replay() {
    let f = support::Fixture::new(false).await;
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.rules = vec![toml::from_str("name='direct'\naction='direct'").unwrap()];
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = peer.local_addr().unwrap();
    let mut tunnel = client
        .open_udp(
            Target::new("127.0.0.1", address.port()).unwrap(),
            FlowOptions::udp(false),
        )
        .await
        .unwrap();
    tunnel.send(Bytes::from_static(b"once")).await.unwrap();
    let mut buffer = [0; 16];
    let (n, from) = peer.recv_from(&mut buffer).await.unwrap();
    assert_eq!(&buffer[..n], b"once");
    peer.send_to(b"reply", from).await.unwrap();
    assert_eq!(tunnel.recv().await.unwrap(), b"reply"[..]);
    assert_eq!(client.snapshot().flows.len(), 1);
    let health = client.command(passgo_control::Command::Health).await;
    assert!(health.snapshot.is_none());
    assert!(health.health.unwrap().running);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(119)).await;
    tokio::task::yield_now().await;
    assert_eq!(client.snapshot().flows.len(), 1);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(tunnel.recv().await.is_err());
    assert!(client.snapshot().flows.is_empty());
    assert!(
        tunnel
            .send(Bytes::from_static(b"not replayed"))
            .await
            .is_err()
    );
    tokio::time::resume();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.recv(&mut buffer))
            .await
            .is_err()
    );
    f.server.shutdown().await;
}
