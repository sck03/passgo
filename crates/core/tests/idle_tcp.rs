#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_tcp_does_not_close_or_generate_periodic_anchor_recovery() {
    let fixture = support::Fixture::new(false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let idle_connection = passgo_transport::ClientConnection::connect(
        fixture.server.addresses[0],
        "localhost",
        Some(&std::fs::read(&fixture.ca).unwrap()),
        Carrier::H3,
    )
    .await
    .unwrap();
    idle_connection
        .capabilities("localhost", &fixture.token)
        .await
        .unwrap();
    let mut sessions = Vec::new();
    for protocol in [Protocol::Anchor, Protocol::Quota, Protocol::Folio] {
        for carrier in [Carrier::H2, Carrier::H3] {
            let client = fixture.client(protocol, carrier);
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let (io, app) = tokio::io::duplex(1024);
            let task = tokio::spawn(tunnel.forward_io(Box::new(io)));
            let (peer, _) = listener.accept().await.unwrap();
            let charged = client.snapshot().upload_bytes;
            sessions.push((protocol, carrier, client, app, peer, task, charged));
        }
    }
    tokio::time::sleep(std::time::Duration::from_secs(35)).await;
    let mut clean = true;
    assert!(
        idle_connection.is_closed().await,
        "an authenticated connection without active requests must expire"
    );
    for (protocol, carrier, client, app, peer, task, charged) in &mut sessions {
        let snapshot = client.snapshot();
        let recovered = snapshot
            .events
            .iter()
            .any(|event| event.reason == "ANCHOR_REATTACHED");
        let idle_bytes = snapshot.upload_bytes.saturating_sub(*charged);
        println!(
            "{protocol:?}/{carrier:?}: ended={} recovered={recovered} idle_application_records={idle_bytes}",
            task.is_finished()
        );
        if task.is_finished() || recovered || idle_bytes != 0 {
            clean = false;
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                app.write_all(b"after-idle").await.unwrap();
                let mut bytes = [0; 10];
                peer.read_exact(&mut bytes).await.unwrap();
                assert_eq!(&bytes, b"after-idle");
                peer.write_all(&bytes).await.unwrap();
                app.read_exact(&mut bytes).await.unwrap();
                assert_eq!(&bytes, b"after-idle");
            })
            .await
            .unwrap();
        }
        task.abort();
    }
    fixture.server.shutdown().await;
    assert!(
        clean,
        "an idle live TCP flow must not periodically recover or terminate"
    );
}
