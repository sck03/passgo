#![allow(clippy::unwrap_used)]
use passgo_core::{client::Client, config::ClientConfig, socks};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn local_listeners_share_one_budget_and_release_closed_peers() {
    let mut config: ClientConfig = toml::from_str(
        r#"listen=["127.0.0.1:0"]
[[nodes]]
name="fixture"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
"#,
    )
    .unwrap();
    config.resources.buffer_bytes = 4 << 20;
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = first.local_addr().unwrap();
    let b = second.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let tasks = [
        tokio::spawn(socks::serve(first, client.clone(), cancel.clone())),
        tokio::spawn(socks::serve(second, client.clone(), cancel.clone())),
    ];
    let mut held = Vec::new();
    let mut leases = Vec::new();
    while let Some(lease) = client.try_admit_ingress() {
        leases.push(lease);
    }
    let capacity = leases.len();
    assert!(capacity > 64);
    drop(leases);
    for _ in 0..capacity {
        held.push(TcpStream::connect(a).await.unwrap());
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while client.try_admit_ingress().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut refused = TcpStream::connect(b).await.unwrap();
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), refused.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    drop(held);
    tokio::time::timeout(Duration::from_secs(1), async {
        while client.try_admit_ingress().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}
