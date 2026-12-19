#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn embedded_certificate_checks_real_h2_h3_identity_without_external_ca_file() {
    let fixture = support::Fixture::new(false).await;
    let certificate = std::fs::read_to_string(&fixture.ca).unwrap();
    for carrier in [Carrier::H2, Carrier::H3] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = fixture.config(Protocol::Anchor, carrier);
        config.nodes[0].ca_file = None;
        config.nodes[0].ca_pem = Some(certificate.clone());
        // Import/export is self-contained: no certificate filesystem dependency.
        let yaml = passgo_core::config::document::encode(&config).unwrap();
        let config: ClientConfig = passgo_core::config::document::decode(yaml.as_bytes()).unwrap();
        config.validate().unwrap();
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config.clone(), Arc::new(move |_| Some(token.clone())))
                .unwrap();
        let tunnel = client
            .open_tcp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await
            .unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        peer.write_all(b"verified").await.unwrap();
        let (app, io) = tokio::io::duplex(64);
        let forwarding = tokio::spawn(async move { tunnel.forward_io(Box::new(io)).await });
        let mut app = app;
        let mut bytes = [0; 8];
        tokio::time::timeout(Duration::from_secs(3), app.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"verified");
        drop(peer);
        drop(app);
        forwarding.abort();
        let _ = forwarding.await;
        let mut wrong = config;
        wrong.nodes[0].server_name = "wrong.invalid".into();
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(wrong, Arc::new(move |_| Some(token.clone()))).unwrap();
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
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    }
    let mut config = fixture.config(Protocol::Anchor, Carrier::H2);
    config.nodes[0].ca_pem = Some(certificate);
    assert!(config.validate().is_err()); // two trust sources are ambiguous
    config.nodes[0].ca_file = None;
    config.nodes[0].ca_pem =
        Some("-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----".into());
    assert!(config.validate().is_err());
    config.nodes[0].ca_pem = Some("x".repeat(8193));
    assert!(config.validate().is_err());
    fixture.server.shutdown().await;
}
