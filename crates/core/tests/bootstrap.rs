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
async fn h3_blackhole_reports_only_the_handshake_and_cancellation_is_not_a_timeout() {
    let fixture = support::Fixture::new(false).await;
    for cancel in [true, false] {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut config = fixture.config(Protocol::Anchor, Carrier::H3);
        config.nodes[0].port = peer.local_addr().unwrap().port();
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let c = client.clone();
        let attempt = tokio::spawn(async move {
            c.open_udp(
                Target::new("127.0.0.1", 42).unwrap(),
                FlowOptions::udp(true),
            )
            .await
        });
        let mut packet = [0; 2048];
        let (n, _) = timeout(Duration::from_secs(3), peer.recv_from(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert!(n >= 1200);
        if cancel {
            changed(&client).await;
            assert!(matches!(attempt.await.unwrap(), Err(Error::Cancelled)));
        } else {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(6)).await;
            assert!(matches!(
                attempt.await.unwrap(),
                Err(Error::Protocol(passgo_protocol::Error::Timeout))
            ));
            tokio::time::resume();
        }
        let status = client.snapshot();
        let events: Vec<_> = status
            .events
            .iter()
            .map(|e| e.reason.as_str())
            .filter(|s| s.starts_with("SETUP_"))
            .collect();
        if cancel {
            assert!(events.is_empty());
        } else {
            assert_eq!(events, ["SETUP_TIMEOUT carrier=H3 stage=handshake"]);
        }
        assert!(status.flows.is_empty());
        assert_eq!(status.budget.pending_jobs, 0);
    }
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn silent_verified_tls_times_out_during_http_setup_with_the_callers_context() {
    use tokio::io::AsyncReadExt;
    let fixture = support::Fixture::new(false).await;
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = fixture.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].port = peer.local_addr().unwrap().port();
    let token = fixture.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let mut logs = client.subscribe_event_log();
    let accept = tokio_rustls::TlsAcceptor::from(
        passgo_transport::tls::server(
            &std::fs::read(&fixture.ca).unwrap(),
            &std::fs::read(&fixture.server_config.private_key).unwrap(),
            b"h2",
        )
        .unwrap(),
    );
    let c = client.clone();
    let attempt = tokio::spawn(async move {
        c.open_tcp(
            Target::new("127.0.0.1", 42).unwrap(),
            FlowOptions::tcp().metadata(passgo_core::route::FlowMetadata::ingress(
                "tun",
                "192.0.2.10:12345".parse().unwrap(),
            )),
        )
        .await
    });
    let mut tls = timeout(Duration::from_secs(3), async {
        let mut tls = accept.accept(peer.accept().await.unwrap().0).await.unwrap();
        let mut preface = [0; 24];
        tls.read_exact(&mut preface).await.unwrap();
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        tls
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    assert!(matches!(
        attempt.await.unwrap(),
        Err(Error::Transport(passgo_transport::Error::Timeout))
    ));
    tokio::time::resume();
    let status = client.snapshot();
    let stages: Vec<_> = status
        .events
        .iter()
        .map(|e| e.reason.as_str())
        .filter(|s| s.starts_with("SETUP_"))
        .collect();
    assert_eq!(stages, ["SETUP_TIMEOUT carrier=H2 stage=http-setup"]);
    let setup = logs.try_recv().unwrap();
    let failed = logs.try_recv().unwrap();
    assert!(setup.reason.contains("stage=http-setup"));
    let millis = |field: &str| {
        setup
            .reason
            .split_whitespace()
            .find_map(|s| s.strip_prefix(field))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    // The inner HTTP SETTINGS timeout fires before the outer acquisition budget.
    assert_eq!(millis("setup_budget_ms="), 6000);
    assert!(millis("setup_elapsed_ms=") >= 3000);
    assert!(setup.reason.contains("setup_source=transport"));
    assert!(millis("elapsed_ms=") >= millis("setup_elapsed_ms="));
    assert!(setup.reason.contains("outcome=unknown"));
    assert!(failed.reason.contains("outcome=open-failed"));
    assert!(failed.reason.contains("setup_failures=1"));
    assert!(setup.reason.contains("kind=TCP route=PROXY"));
    assert!(setup.reason.contains("protocol=Quota carrier=H2"));
    assert!(setup.reason.contains("target_port=42"));
    assert!(!setup.reason.contains("source_tag=unknown"));
    let trace = |text: &str| {
        text.split_whitespace()
            .find(|part| part.starts_with("trace="))
            .unwrap()
            .to_owned()
    };
    assert_eq!(trace(&setup.reason), trace(&failed.reason));
    assert!(!setup.reason.contains("127.0.0.1"));
    assert!(!setup.reason.contains("192.0.2.10"));
    // Dropping the unfinished setup must release the TLS socket, not detach a driver.
    let mut buf = [0; 512];
    timeout(Duration::from_secs(2), async {
        while let Ok(1..) = tls.read(&mut buf).await {}
    })
    .await
    .unwrap();
    fixture.server.shutdown().await;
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
