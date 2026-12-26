#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::FlowOptions,
    config::EgressConfig,
    policy::{Countries, Country, Policy},
};
use passgo_protocol::{Error, Protocol, Target};
use passgo_transport::{Carrier, ClientConnection};
use std::{net::IpAddr, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
struct Map;

#[tokio::test]
async fn established_egress_sockets_recheck_policy_before_every_write() {
    for ipv6 in [false, true] {
        let bind = if ipv6 { "[::1]:0" } else { "127.0.0.1:0" };
        let policy = Policy::new(EgressConfig {
            allow_private: vec!["127.0.0.0/8".parse().unwrap(), "::1/128".parse().unwrap()],
            ..Default::default()
        })
        .unwrap();
        let tcp = tokio::net::TcpListener::bind(bind).await.unwrap();
        let udp = tokio::net::UdpSocket::bind(bind).await.unwrap();
        let target = |address: std::net::SocketAddr| {
            Target::new(address.ip().to_string(), address.port()).unwrap()
        };
        let mut stream = policy
            .tcp(&target(tcp.local_addr().unwrap()))
            .await
            .unwrap();
        let (mut receiver, _) = tcp.accept().await.unwrap();
        let datagrams = policy
            .udp(&target(udp.local_addr().unwrap()))
            .await
            .unwrap();
        stream.write_all(b"before").await.unwrap();
        let mut buffer = [0; 6];
        receiver.read_exact(&mut buffer).await.unwrap();
        assert_eq!(&buffer, b"before");
        datagrams.send(b"before").await.unwrap();
        udp.recv(&mut buffer).await.unwrap();
        policy.reload(EgressConfig::default()).unwrap();
        assert_eq!(
            stream.write_all(b"denied").await.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            datagrams.send(b"denied").await.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), receiver.read(&mut buffer))
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), udp.recv(&mut buffer))
                .await
                .is_err()
        );
    }
}
impl Countries for Map {
    fn country(&self, ip: IpAddr) -> Country {
        match ip.to_string().as_str() {
            "8.8.8.8" | "192.0.3.1" => Country::Foreign,
            "1.1.1.1" | "2606:4700:4700::1111" | "10.0.0.2" => Country::China,
            _ => Country::Unknown,
        }
    }
    fn version(&self) -> String {
        "deterministic-test".into()
    }
}
#[test]
fn country_unknown_mapped_and_private_fail_closed() {
    let p = Policy::with_countries(EgressConfig::default(), Some(Arc::new(Map)));
    assert!(p.check("8.8.8.8".parse().unwrap()).is_ok());
    for ip in [
        "1.1.1.1",
        "::ffff:1.1.1.1",
        "2606:4700:4700::1111",
        "9.9.9.9",
        "127.0.0.1",
        "::1",
    ] {
        assert!(p.check(ip.parse().unwrap()).is_err(), "{ip}");
    }
    let p = Policy::with_countries(
        EgressConfig {
            allow_private: vec!["127.0.0.0/8".parse().unwrap()],
            deny: vec!["127.0.0.2/32".parse().unwrap()],
            ..Default::default()
        },
        None,
    );
    assert!(p.check("::ffff:127.0.0.1".parse().unwrap()).is_ok());
    assert!(p.check("127.0.0.2".parse().unwrap()).is_err());
}
#[test]
fn broad_private_exceptions_do_not_replace_numeric_public_authorization() {
    let policy = Policy::with_countries(
        EgressConfig {
            allow_private: vec!["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()],
            ..Default::default()
        },
        Some(Arc::new(Map)),
    );
    for ip in [
        "192.0.3.2",
        "::ffff:192.0.3.2",
        "192.0.0.9",
        "10.0.0.2",
        "1.1.1.1",
        "2606:4700:4700::1111",
        "224.0.0.1",
        "ff02::1",
        "64:ff9b::1",
        "192.0.2.1",
        "3fff::1",
    ] {
        assert!(
            matches!(
                policy.check(ip.parse().unwrap()),
                Err(passgo_core::Error::Protocol(Error::Denied))
            ),
            "{ip}"
        );
    }
    for ip in ["192.0.3.1", "::ffff:127.0.0.1", "10.0.0.1", "fd00::1"] {
        assert!(policy.check(ip.parse().unwrap()).is_ok(), "{ip}");
    }
}
#[tokio::test]
async fn denied_open_produces_no_target_connection_and_is_terminal() {
    let f = support::Fixture::new(false).await;
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = target.local_addr().unwrap();
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    f.server
        .server
        .policy
        .reload(EgressConfig::default())
        .unwrap();
    for carrier in [Carrier::H2, Carrier::H3] {
        for p in Protocol::ALL {
            let c = f.client(p, carrier);
            let result = c
                .open_tcp(
                    Target::new(addr.ip().to_string(), addr.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await;
            assert!(matches!(
                result,
                Err(passgo_core::Error::Protocol(Error::Denied))
            ));
            let udp_target = Target::new("127.0.0.1", udp.local_addr().unwrap().port()).unwrap();
            assert!(matches!(
                c.open_udp(udp_target, FlowOptions::udp(false)).await,
                Err(passgo_core::Error::Protocol(Error::Denied))
            ));
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), target.accept())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), udp.recv(&mut [0; 32]))
            .await
            .is_err()
    );
    f.server.shutdown().await;
}
#[tokio::test]
async fn tls_identity_and_device_auth_are_required_on_both_carriers() {
    let f = support::Fixture::new(false).await;
    let ca = std::fs::read(&f.ca).unwrap();
    for carrier in [Carrier::H2, Carrier::H3] {
        assert!(matches!(
            ClientConnection::connect(f.server.addresses[0], "wrong.example", Some(&ca), carrier)
                .await,
            Err(passgo_transport::Error::Tls)
        ));
        let c = ClientConnection::connect(f.server.addresses[0], "localhost", Some(&ca), carrier)
            .await
            .unwrap();
        assert!(matches!(
            c.capabilities("localhost", &"00".repeat(32)).await,
            Err(passgo_transport::Error::Auth)
        ));
    }
    f.server.shutdown().await;
}

#[tokio::test]
async fn open_ack_lost_after_real_dial_is_terminal_even_with_a_healthy_fallback() {
    use passgo_core::{client::Client, config::Strategy};
    use passgo_transport::{Gateway, Identity};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;

    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cert = std::fs::read(&f.ca).unwrap();
    let key = std::fs::read(&f.server_config.private_key).unwrap();
    let tls = passgo_transport::tls::server(&cert, &key, b"h2").unwrap();
    let token = f.token.clone();
    let caps = bytes::Bytes::from(serde_json::to_vec(&f.server.server.capabilities()).unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
        download: None,
        authenticate: Arc::new(move |offered| {
            (offered == token).then(|| Identity {
                id: "fixture".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(move |_| caps.clone()),
        incoming: tx,
        path: "/passgo".into(),
    };
    let stop = CancellationToken::new();
    let serving = tokio::spawn(passgo_transport::serve_h2(
        listener,
        tls,
        gateway,
        stop.clone(),
    ));
    let handler = tokio::spawn(async move {
        while let Some(mut request) = rx.recv().await {
            let event = request.stream.recv().await.unwrap();
            assert_eq!(event.frame.op, request.protocol.open_op());
            // The only permitted destination in this fixture is this test's own listener.
            let _socket = TcpStream::connect(address).await.unwrap();
            request.stream.finish().await.unwrap(); // No protocol OK after the target socket exists.
        }
    });
    for protocol in Protocol::ALL {
        let mut config = f.config(protocol, Carrier::H2);
        let mut healthy = config.nodes[0].clone();
        healthy.name = "fallback".into();
        config.nodes.push(healthy);
        config.nodes[0].port = port;
        config.node_strategy = Strategy::Manual;
        config.proxy_groups = vec![passgo_core::config::NodeGroup {
            name: "resilient".into(),
            strategy: Strategy::Fallback,
            proxies: vec![config.nodes[0].name.clone(), "fallback".into()],
            selected: None,
        }];
        config.rules =
            vec![toml::from_str("name='fallback'\naction='proxy'\nnode='resilient'").unwrap()];
        config.protocol_strategy = Strategy::Fallback;
        config
            .protocols
            .extend(Protocol::ALL.into_iter().filter(|p| *p != protocol));
        let token = f.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let result = client
            .open_tcp(
                Target::new("127.0.0.1", address.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await;
        assert!(result.is_err());
        let _first = tokio::time::timeout(Duration::from_secs(2), target.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), target.accept())
                .await
                .is_err()
        );
    }
    // The same peer drops the ACK of a URLTest OPEN. Its outcome stays terminal for
    // the next waiter, and neither request opens the business destination.
    let business = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = f.config(Protocol::Anchor, Carrier::H2);
    config.node_strategy = Strategy::UrlTest;
    config.protocol_strategy = Strategy::Fallback;
    config.protocols = Protocol::ALL.to_vec();
    config.nodes[0].port = port;
    config.url_test = Some(toml::from_str(&format!("url='http://{address}/check'")).unwrap());
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    for _ in 0..2 {
        let destination = Target::new("127.0.0.1", business.local_addr().unwrap().port()).unwrap();
        assert!(
            client
                .open_tcp(destination, FlowOptions::tcp())
                .await
                .is_err()
        );
    }
    tokio::time::timeout(Duration::from_secs(2), target.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), target.accept())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), business.accept())
            .await
            .is_err()
    );
    stop.cancel();
    serving.await.unwrap().unwrap();
    handler.await.unwrap();
    f.server.shutdown().await;
}
