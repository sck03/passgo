#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::Command;
use passgo_core::{
    Error,
    client::{Client, FlowOptions},
    config::Family,
    server::Server,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::Notify,
    time::timeout,
};
async fn changed(client: &Arc<Client>) {
    let s = client.snapshot();
    assert!(
        client
            .command(Command::NetworkChanged {
                expected_instance: s.instance,
                expected_generation: s.generation
            })
            .await
            .error
            .is_none()
    );
}
#[tokio::test]
async fn explicit_bootstrap_refreshes_on_network_change_and_cancels_without_system_fallback() {
    let f = support::Fixture::new(false).await;
    let dns = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer = dns.local_addr().unwrap();
    let ip = Arc::new(AtomicU8::new(1));
    let queried = Arc::new(Notify::new());
    let state = ip.clone();
    let seen = queried.clone();
    let resolver = tokio::spawn(async move {
        let mut b = [0u8; 4096];
        loop {
            let (n, source) = dns.recv_from(&mut b).await.unwrap();
            seen.notify_one();
            let last = state.load(Ordering::SeqCst);
            if last == 0 {
                continue;
            }
            let mut reply = b[..n].to_vec();
            reply[2] = 0x81;
            reply[3] = 0x80;
            if b[n - 4..n - 2] == [0, 1] {
                reply[7] = 1;
                reply.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 127, 0, 0, last]);
            }
            dns.send_to(&reply, source).await.unwrap();
        }
    });
    let mut config = f.config(Protocol::Anchor, Carrier::H2);
    config.family = Family::Ipv4Only;
    config.nodes[0].host = "bootstrap.invalid".into();
    config.nodes[0].bootstrap_resolver = Some(peer);
    config.validate_runtime(true).unwrap();
    config.validate().unwrap();
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let destination = Target::new(address.ip().to_string(), address.port()).unwrap();
    let flow = client
        .open_tcp(destination.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let _accepted = target.accept().await.unwrap();
    drop(flow);
    let mut next = f.server_config.clone();
    next.listen = vec![
        format!("127.0.0.2:{}", f.server.addresses[0].port())
            .parse()
            .unwrap(),
    ];
    f.server.shutdown().await;
    let next = Server::start(next).await.unwrap();
    ip.store(2, Ordering::SeqCst);
    changed(&client).await;
    let flow = client
        .open_tcp(destination.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let _accepted2 = target.accept().await.unwrap();
    drop(flow);
    ip.store(0, Ordering::SeqCst);
    changed(&client).await;
    while timeout(Duration::from_millis(5), queried.notified())
        .await
        .is_ok()
    {}
    let c = client.clone();
    let open = tokio::spawn(async move { c.open_tcp(destination, FlowOptions::tcp()).await });
    timeout(Duration::from_secs(1), queried.notified())
        .await
        .unwrap();
    changed(&client).await;
    assert!(matches!(
        timeout(Duration::from_secs(1), open)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
    assert!(
        timeout(Duration::from_millis(50), target.accept())
            .await
            .is_err()
    );
    resolver.abort();
    next.shutdown().await;
}
