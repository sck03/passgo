#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn measurement_never_overrides_a_conditional_direct_or_rejection() {
    let fixture = support::Fixture::new(false).await;
    let peer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
    for action in ["direct", "reject"] {
        let mut config = fixture.config(Protocol::Anchor, Carrier::H2);
        config.rules = vec![
            toml::from_str(&format!(
                "name='conditional'\naction='{action}'\n[match]\nall=[{{network=['tcp','udp']}}]"
            ))
            .unwrap(),
            toml::from_str("name='fallback'\naction='proxy'").unwrap(),
        ];
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let tcp = client
            .open_tcp(target.clone(), FlowOptions::tcp().require_proxy())
            .await
            .err()
            .unwrap();
        let udp = client
            .open_udp(target.clone(), FlowOptions::udp(false).require_proxy())
            .await
            .err()
            .unwrap();
        for error in [tcp, udp] {
            match action {
                "direct" => assert!(matches!(
                    error,
                    passgo_core::Error::Config("benchmark target must match a proxy rule")
                )),
                _ => assert!(matches!(
                    error,
                    passgo_core::Error::Protocol(passgo_protocol::Error::Denied)
                )),
            }
        }
        assert_eq!(client.snapshot().resources.flows_used, 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), peer.accept())
                .await
                .is_err()
        );
    }
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn direct_udp_reuses_a_small_window_and_releases_its_reservation() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let fixture = support::Fixture::new(false).await;
        let mut config = fixture.config(Protocol::Quota, Carrier::H2);
        config.resources.window_bytes = 4096;
        config.resources.buffer_bytes = 4 * 1024 * 1024;
        config.rules = vec![toml::from_str("name='direct'\naction='direct'").unwrap()];
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap();
        let mut tunnel = client
            .open_udp(target, FlowOptions::udp(false))
            .await
            .unwrap();
        assert_eq!(tunnel.packet_limit(), 4096);
        assert!(matches!(
            tunnel.send(Bytes::from(vec![0; 4097])).await,
            Err(passgo_core::Error::Protocol(
                passgo_protocol::Error::TooLarge
            ))
        ));
        let mut buffer = [0; 4097];
        for index in 0..32 {
            let packet = Bytes::from(vec![index; 4096]);
            tunnel.send(packet.clone()).await.unwrap();
            let (n, from) = peer.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..n], packet.as_ref());
            if index == 0 {
                peer.send_to(&buffer, from).await.unwrap();
            }
            peer.send_to(&buffer[..n], from).await.unwrap();
            assert_eq!(tunnel.recv().await.unwrap(), packet);
        }
        tunnel.close().await;
        let after = client.snapshot();
        assert_eq!(after.resources.flows_used, 0);
        assert_eq!(
            after.resources.flow_buffer_used,
            after.resources.connection_buffer_used
        );
        assert_eq!(after.resources.udp_ingress.packets, 1);
        assert_eq!(after.resources.udp_ingress.bytes, 4097);
        assert_eq!(after.application_upload_bytes, 32 * 4096);
        assert_eq!(after.application_download_bytes, 32 * 4096);
        fixture.server.shutdown().await;
    })
    .await
    .expect("direct UDP deadline");
}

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

#[tokio::test]
async fn direct_tcp_and_udp_charge_the_same_budget_and_report_confirmed_flows() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::time::timeout(Duration::from_secs(10), async {
        let fixture = support::Fixture::new(false).await;
        let mut config = fixture.config(Protocol::Quota, Carrier::H2);
        config.rules = vec![toml::from_str("name='direct'\naction='direct'").unwrap()];
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = |addr: std::net::SocketAddr| Target::new("127.0.0.1", addr.port()).unwrap();
        let stream = client
            .open_tcp(target(tcp.local_addr().unwrap()), FlowOptions::tcp())
            .await
            .unwrap();
        let mut packets = client
            .open_udp(target(udp.local_addr().unwrap()), FlowOptions::udp(false))
            .await
            .unwrap();
        let before = client.snapshot();
        assert_ne!(stream.flow_id(), packets.flow_id());
        for id in [stream.flow_id(), packets.flow_id()] {
            assert_eq!(client.flow_view(id).unwrap().id, id);
        }
        assert!(client.flow_view(u64::MAX).is_none());
        assert_eq!(before.resources.flows_used, 2);
        assert!(
            before
                .flows
                .iter()
                .all(|f| f.selection_reason == "DIRECT_RULE" && f.target_family == "IPv4")
        );
        let (mut app, local) = tokio::io::duplex(64);
        let forward = tokio::spawn(stream.forward_io(Box::new(local)));
        let (mut remote, _) = tcp.accept().await.unwrap();
        app.write_all(b"tcp").await.unwrap();
        app.shutdown().await.unwrap();
        let mut data = Vec::new();
        remote.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"tcp");
        remote.write_all(b"ack").await.unwrap();
        remote.shutdown().await.unwrap();
        data.clear();
        app.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"ack");
        forward.await.unwrap().unwrap();
        packets.send(Bytes::from_static(b"udp!")).await.unwrap();
        let mut buf = [0; 16];
        let (n, from) = udp.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"udp!");
        udp.send_to(b"ok", from).await.unwrap();
        assert_eq!(packets.recv().await.unwrap(), b"ok"[..]);
        packets.close().await;
        let after = client.snapshot();
        assert_eq!(after.upload_bytes - before.upload_bytes, 7);
        assert_eq!(
            after.application_upload_bytes - before.application_upload_bytes,
            7
        );
        assert_eq!(
            after.application_download_bytes - before.application_download_bytes,
            5
        );
        assert_eq!(after.resources.flows_used, 0);
        fixture.server.shutdown().await;
    })
    .await
    .expect("loopback deadline");
}
