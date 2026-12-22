#![allow(clippy::unwrap_used)]
use super::*;

#[tokio::test]
async fn an_authenticated_control_reader_cannot_hold_the_h3_accept_loop() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let server_tls = crate::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let endpoint = super::endpoint("127.0.0.1:0".parse().unwrap(), server_tls).unwrap();
    let address = endpoint.local_addr().unwrap();
    let stop = CancellationToken::new();
    let (incoming, _requests) = mpsc::channel(1);
    let gateway = Gateway {
        download: None,
        path: "/passgo".into(),
        authenticate: Arc::new(|_| {
            Some(Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::from_static(b"bounded")),
        incoming,
    };
    let serving = tokio::spawn(super::serve(endpoint, gateway, stop.clone()));
    let tls = crate::tls::client(Some(cert.cert.pem().as_bytes()), b"h3").unwrap();
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from((*tls).clone()).unwrap();
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport
        .stream_receive_window(1u32.into())
        .receive_window(65536u32.into())
        .max_idle_timeout(None);
    config.transport_config(Arc::new(transport));
    let mut client_endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client_endpoint.set_default_client_config(config);
    let connection = client_endpoint
        .connect(address, "localhost")
        .unwrap()
        .await
        .unwrap();
    let (mut driver, mut sender) = h3::client::builder()
        .enable_extended_connect(true)
        .enable_datagram(true)
        .build::<_, _, Bytes>(h3_quinn::Connection::new(connection.clone()))
        .await
        .unwrap();
    let driving = tokio::spawn(async move {
        let _ = poll_fn(|cx| driver.poll_close(cx)).await;
    });
    let token = "a".repeat(64);
    let mut stalled = sender
        .send_request(crate::request("localhost", "/capabilities", &token, None).unwrap())
        .await
        .unwrap();
    stalled.finish().await.unwrap();
    // The peer advertises one byte of stream credit, then refuses to read a response.
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::time::resume();
    let response = tokio::time::timeout(Duration::from_secs(2), stalled.recv_response())
        .await
        .unwrap();
    assert!(
        response.is_err(),
        "a stalled authenticated response must reset its request"
    );
    assert!(
        connection.close_reason().is_none(),
        "the shared connection remains usable"
    );
    let mut fresh = sender
        .send_request(crate::request("localhost", "/capabilities", &token, None).unwrap())
        .await
        .unwrap();
    fresh.finish().await.unwrap();
    let body = tokio::time::timeout(Duration::from_secs(2), async {
        assert_eq!(
            fresh.recv_response().await.unwrap().status(),
            http::StatusCode::OK
        );
        let mut out = Vec::new();
        while let Some(mut chunk) = fresh.recv_data().await.unwrap() {
            out.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
            assert!(out.len() <= 4096);
        }
        out
    })
    .await
    .unwrap();
    assert_eq!(body, b"bounded");
    stop.cancel();
    connection.close(0u32.into(), b"done");
    driving.abort();
    let _ = driving.await;
    serving.await.unwrap().unwrap();
}
