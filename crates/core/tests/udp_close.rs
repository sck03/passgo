#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_control::Command;
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::net::{TcpListener, UdpSocket};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_close_drains_before_configuration_releases_the_connection() {
    let fixture = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let client = fixture.client(Protocol::Anchor, Carrier::H2);
    let mut held = Vec::new();
    for _ in 0..6 {
        held.push(
            client
                .open_tcp(target.clone(), FlowOptions::tcp())
                .await
                .unwrap(),
        );
    }
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", socket.local_addr().unwrap().port()).unwrap();
    let echo = tokio::spawn(async move {
        let mut bytes = [0; 1024];
        loop {
            let (n, peer) = socket.recv_from(&mut bytes).await.unwrap();
            socket.send_to(&bytes[..n], peer).await.unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(12), async {
        for _ in 0..12 {
            for carrier in [Carrier::H2, Carrier::H3] {
                for protocol in Protocol::ALL {
                    let state = client.snapshot();
                    let response = client
                        .command(Command::Apply {
                            expected_instance: state.instance,
                            expected_generation: state.generation,
                            configuration: toml::to_string(&fixture.config(protocol, carrier))
                                .unwrap(),
                        })
                        .await;
                    assert!(response.error.is_none());
                    let mut flow = client
                        .open_udp(target.clone(), FlowOptions::udp(carrier == Carrier::H3))
                        .await
                        .unwrap();
                    flow.send(Bytes::from_static(b"close")).await.unwrap();
                    assert_eq!(flow.recv().await.unwrap(), Bytes::from_static(b"close"));
                    flow.close().await;
                }
            }
        }
    })
    .await
    .unwrap();
    drop(held);
    fixture.server.shutdown().await;
    echo.abort();
}
