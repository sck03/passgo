#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    route::Rule,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};

#[tokio::test]
async fn logical_network_rules_control_real_tcp_and_udp_for_every_protocol() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let fixture = support::Fixture::new(false).await;
        for protocol in Protocol::ALL {
            for carrier in [Carrier::H2, Carrier::H3] {
                let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = tcp.local_addr().unwrap();
                let udp = UdpSocket::bind(addr).await.unwrap();
                let target = Target::new("127.0.0.1", addr.port()).unwrap();
                for rejected in ["tcp", "udp"] {
                    let mut config = fixture.config(protocol, carrier);
                    config.rules = vec![toml::from_str::<Rule>(&format!(r#"
name = "network-deny"
action = "reject"
[match]
all = [{{ network = ["{rejected}"] }}, {{ ip_cidr = ["127.0.0.0/8"] }}, {{ port_range = ["{}-{}"] }}]
"#, addr.port(), addr.port())).unwrap()];
                    let token = fixture.token.clone();
                    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
                    if rejected == "udp" {
                        assert!(client.open_udp(target.clone(), FlowOptions::udp(false)).await.is_err());
                        assert!(tokio::time::timeout(Duration::from_millis(30), udp.recv(&mut [0; 64])).await.is_err());
                        let peer = tokio::spawn(async move {
                            let (mut socket, _) = tcp.accept().await.unwrap();
                            let (mut read, mut write) = socket.split();
                            tokio::io::copy(&mut read, &mut write).await.unwrap();
                            write.shutdown().await.unwrap();
                            tcp
                        });
                        let tunnel = client.open_tcp(target.clone(), FlowOptions::tcp()).await.unwrap();
                        let (mut app, stream) = tokio::io::duplex(128);
                        let flow = tokio::spawn(tunnel.forward_io(Box::new(stream)));
                        app.write_all(b"conditional-route").await.unwrap();
                        app.shutdown().await.unwrap();
                        let mut bytes = Vec::new();
                        app.read_to_end(&mut bytes).await.unwrap();
                        assert_eq!(bytes, b"conditional-route");
                        flow.await.unwrap().unwrap();
                        // This is the final iteration; the listener was moved into the echo task.
                        peer.await.unwrap();
                        break;
                    } else {
                        assert!(client.open_tcp(target.clone(), FlowOptions::tcp()).await.is_err());
                        assert!(tokio::time::timeout(Duration::from_millis(30), tcp.accept()).await.is_err());
                        let mut tunnel = client.open_udp(target.clone(), FlowOptions::udp(false)).await.unwrap();
                        tunnel.send(bytes::Bytes::from_static(b"conditional-dgram")).await.unwrap();
                        let mut bytes = [0; 64];
                        let (n, peer) = udp.recv_from(&mut bytes).await.unwrap();
                        udp.send_to(&bytes[..n], peer).await.unwrap();
                        assert_eq!(tunnel.recv().await.unwrap().as_ref(), b"conditional-dgram");
                        tunnel.close().await;
                    }
                }
            }
        }
        fixture.server.shutdown().await;
    }).await.unwrap();
}
