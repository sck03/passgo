#![allow(clippy::unwrap_used)]
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::Target;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn oversized_direct_replies_are_dropped_without_closing_the_association() {
    let config: ClientConfig = toml::from_str(
        r#"listen=["127.0.0.1:0"]
[[nodes]]
name="unused"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
[routing]
mode="direct"
"#,
    )
    .unwrap();
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let target = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let mut tunnel = client
        .open_udp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            FlowOptions::udp(false),
        )
        .await
        .unwrap();
    let original = tunnel.flow_id();
    assert_eq!(tunnel.packet_limit(), 16000);
    tunnel
        .send(bytes::Bytes::from_static(b"first"))
        .await
        .unwrap();
    let mut buffer = [0; 16];
    let (_, peer) = target.recv_from(&mut buffer).await.unwrap();
    let maximum = vec![7; 16000];
    target.send_to(&maximum, peer).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), tunnel.recv())
            .await
            .unwrap()
            .unwrap(),
        maximum
    );
    for (index, size) in [16001, 65000].into_iter().enumerate() {
        target.send_to(&vec![42; size], peer).await.unwrap();
        // Observe each packet-level rejection before sending the next packet;
        // a burst of 65 KiB packets can overflow the OS receive buffer itself.
        tokio::time::timeout(Duration::from_secs(1), async {
            while client
                .snapshot()
                .resources
                .udp_ingress
                .packet_rejections
                .get("UDP_PAYLOAD_EXCEEDED")
                != Some(&((index + 1) as u64))
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    target.send_to(b"last", peer).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), tunnel.recv())
            .await
            .unwrap()
            .unwrap(),
        &b"last"[..]
    );
    assert_eq!(tunnel.flow_id(), original);
    assert_eq!(
        client
            .snapshot()
            .resources
            .udp_ingress
            .packet_rejections
            .get("UDP_PAYLOAD_EXCEEDED"),
        Some(&2)
    );
    tunnel
        .send(bytes::Bytes::from_static(b"still-open"))
        .await
        .unwrap();
    let (n, still_peer) = target.recv_from(&mut buffer).await.unwrap();
    assert_eq!(peer, still_peer);
    assert_eq!(&buffer[..n], b"still-open");
    tunnel.close().await;
    assert!(client.snapshot().flows.is_empty());
}
