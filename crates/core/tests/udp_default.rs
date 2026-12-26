#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::{Mode, Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::net::UdpSocket;
fn client(f: &support::Fixture, p: Protocol, c: Carrier) -> Arc<Client> {
    let mut config = f.config(p, c);
    config.default_udp_mode = Some(Mode::StreamDgram);
    let token = f.token.clone();
    Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap()
}
#[tokio::test]
async fn reliable_default_keeps_the_original_association_when_a_later_packet_exceeds_native_capacity()
 {
    let fixture = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        for carrier in [Carrier::H2, Carrier::H3] {
            let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = peer.local_addr().unwrap();
            let client = client(&fixture, protocol, carrier);
            let mut flow = client
                .open_udp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::udp(false),
                )
                .await
                .unwrap();
            assert_eq!(client.snapshot().flows[0].mode, "stream-dgram");
            assert_eq!(client.snapshot().flows[0].negotiated_payload, Some(16000));
            let mut previous = None;
            for size in [512, 1400, 513] {
                let data = Bytes::from(vec![(size % 251) as u8; size]);
                flow.send(data.clone()).await.unwrap();
                let mut buffer = [0; 16001];
                let (n, source) =
                    tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                assert_eq!(&buffer[..n], &data[..]);
                if let Some(previous) = previous {
                    assert_eq!(source, previous);
                }
                previous = Some(source);
                peer.send_to(&buffer[..n], source).await.unwrap();
                assert_eq!(flow.recv().await.unwrap(), data);
            }
            flow.close().await;
        }
    }
    fixture.server.shutdown().await;
}
#[tokio::test]
async fn explicit_native_only_is_not_relaxed_by_a_reliable_default() {
    let fixture = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = peer.local_addr().unwrap();
        let target = Target::new(address.ip().to_string(), address.port()).unwrap();
        assert!(
            client(&fixture, protocol, Carrier::H2)
                .open_udp(target.clone(), FlowOptions::udp(true))
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), peer.recv(&mut [0; 512]))
                .await
                .is_err()
        );
        let client = client(&fixture, protocol, Carrier::H3);
        let flow = client
            .open_udp(target, FlowOptions::udp(true))
            .await
            .unwrap();
        assert_eq!(client.snapshot().flows[0].mode, "native-dgram");
        assert_eq!(
            client.snapshot().flows[0].negotiated_payload,
            Some(flow.packet_limit())
        );
        flow.close().await;
    }
    fixture.server.shutdown().await;
}
#[test]
fn a_tcp_stream_cannot_be_configured_as_the_udp_default() {
    let config: Result<ClientConfig, _> = toml::from_str(
        "listen=['127.0.0.1:0']\ndefault_udp_mode='stream'\n[[nodes]]\nname='n'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='1111111111111111111111111111111111111111111111111111111111111111'",
    );
    assert!(config.unwrap().validate().is_err());
}
