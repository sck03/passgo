#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn full_profile_credentials_authenticate_without_a_separate_vault() {
    let fixture = support::Fixture::new(false).await;
    for protocol in Protocol::ALL {
        for carrier in [Carrier::H2, Carrier::H3] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let mut config = fixture.config(protocol, carrier);
            config.nodes[0].token = Some(fixture.token.clone());
            let text = passgo_core::config::document::encode(&config).unwrap();
            let config = passgo_core::config::document::decode(text.as_bytes()).unwrap();
            let provider: passgo_core::client::TokenProvider = match carrier {
                Carrier::H2 => Arc::new(|_| Some("ff".repeat(32))),
                Carrier::H3 => Arc::new(|_| None),
            };
            let client = Client::with_credentials(config.clone(), provider).unwrap();
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let (mut peer, _) = listener.accept().await.unwrap();
            peer.write_all(b"ready").await.unwrap();
            let (mut app, io) = tokio::io::duplex(64);
            let forwarding = tokio::spawn(async move { tunnel.forward_io(Box::new(io)).await });
            let mut bytes = [0; 5];
            tokio::time::timeout(Duration::from_secs(3), app.read_exact(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&bytes, b"ready");
            drop((app, peer));
            forwarding.abort();
            let _ = forwarding.await;
            let mut wrong = config;
            wrong.nodes[0].token = Some("00".repeat(32));
            let client = Client::with_credentials(wrong, Arc::new(|_| None)).unwrap();
            assert!(
                client
                    .open_tcp(
                        Target::new(address.ip().to_string(), address.port()).unwrap(),
                        FlowOptions::tcp()
                    )
                    .await
                    .is_err()
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err()
            );
        }
    }
    fixture.server.shutdown().await;
}

#[test]
fn malformed_inline_tokens_fail_without_disclosing_the_value() {
    for token in ["x".repeat(64), "12".repeat(33), "12".repeat(31)] {
        let text = format!(
            "listen=['127.0.0.1:0']\n[[nodes]]\nname='one'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='{token}'"
        );
        let config = passgo_core::config::document::decode(text.as_bytes()).unwrap();
        let error = config.validate().err().unwrap().to_string();
        assert!(!error.contains(&token));
    }
}
