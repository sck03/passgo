use super::*;
use std::cell::Cell;
use tokio::time::timeout;

fn fixture() -> (quinn::Endpoint, ClientTls) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let server = crate::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    (
        endpoint("127.0.0.1:0".parse().unwrap(), server).unwrap(),
        ClientTls::new(Some(pem.as_bytes()), Carrier::H3).unwrap(),
    )
}

#[tokio::test]
async fn one_rtt_get_can_finish_before_settings_but_connect_cannot() {
    let (endpoint, tls) = fixture();
    let token = "a".repeat(64);
    let secure = Cell::new(false);
    let ready = Cell::new(false);
    let mut setup = Box::pin(ClientConnection::connect_h3_with_capabilities(
        endpoint.local_addr().unwrap(),
        "localhost",
        tls,
        "localhost",
        &token,
        || secure.set(true),
        || ready.set(true),
    ));
    // Withhold even the server's control stream until the complete request
    // and its FIN arrive. No header values or credentials in diagnostics.
    let early = async {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        assert!(!recv.read_to_end(8192).await.unwrap().is_empty());
        // HEADERS: static QPACK :status=200; DATA: "ok".
        send.write_all(&[1, 3, 0, 0, 0xd9, 0, 2, b'o', b'k'])
            .await
            .unwrap();
        send.finish().unwrap();
        send.stopped().await.unwrap();
        conn
    };
    let conn = tokio::select! {
        early = timeout(Duration::from_secs(3), early) => early.unwrap(),
        _ = &mut setup => panic!("connection escaped without SETTINGS or GET did not overlap"),
    };
    assert!(secure.get() && !ready.get());
    assert!(futures_util::poll!(&mut setup).is_pending());
    let mut driver = h3::server::builder()
        .enable_extended_connect(true)
        .build::<_, Bytes>(h3_quinn::Connection::new(conn))
        .await
        .unwrap();
    let (client, body) = setup.await.unwrap();
    assert_eq!(body, b"ok"[..]);
    assert!(ready.get());
    assert_eq!(client.native_limit().await, 0);
    let accept = async {
        let (request, mut stream) = driver
            .accept()
            .await
            .unwrap()
            .unwrap()
            .resolve_request()
            .await
            .unwrap();
        assert_eq!(
            request.method(),
            http::Method::CONNECT,
            "must not repeat GET"
        );
        stream.send_response(http::Response::new(())).await.unwrap();
        stream
    };
    let (stream, _peer) = tokio::join!(
        client.open("localhost", "/passgo", &token, Protocol::Anchor),
        accept
    );
    stream.unwrap();
}

#[tokio::test]
async fn cancelled_setup_closes_quic_before_or_after_settings() {
    for enabled in [false, true] {
        let (endpoint, tls) = fixture();
        let token = "a".repeat(64);
        let (notify, notified) = tokio::sync::oneshot::channel();
        let mut setup = Box::pin(ClientConnection::connect_h3_with_capabilities(
            endpoint.local_addr().unwrap(),
            "localhost",
            tls,
            "localhost",
            &token,
            || {},
            || notify.send(()).unwrap(),
        ));
        let wait = async {
            let conn = endpoint.accept().await.unwrap().await.unwrap();
            let mut driver = h3::server::builder()
                .enable_extended_connect(enabled)
                .build::<_, Bytes>(h3_quinn::Connection::new(conn.clone()))
                .await
                .unwrap();
            let (request, stream) = driver
                .accept()
                .await
                .unwrap()
                .unwrap()
                .resolve_request()
                .await
                .unwrap();
            assert_eq!(request.method(), http::Method::GET);
            assert_eq!(request.uri().path(), "/capabilities");
            if enabled {
                notified.await.unwrap();
            }
            (conn, driver, stream)
        };
        let (conn, _driver, _stream) = tokio::select! {
            result = timeout(Duration::from_secs(4), wait) => result.unwrap(),
            _ = &mut setup => panic!("setup completed without response"),
        };
        drop(setup);
        timeout(Duration::from_secs(3), conn.closed())
            .await
            .expect("orphan QUIC driver");
    }
}

#[tokio::test]
async fn setup_rejects_identity_capability_and_oversized_bodies() {
    for (enabled, status, size) in [
        (false, 401, 0),
        (false, 403, 0),
        (true, 200, 4097),
        (false, 200, 2),
    ] {
        let (endpoint, tls) = fixture();
        let token = "a".repeat(64);
        let setup = ClientConnection::connect_h3_with_capabilities(
            endpoint.local_addr().unwrap(),
            "localhost",
            tls,
            "localhost",
            &token,
            || {},
            || {},
        );
        let peer = async {
            let conn = endpoint.accept().await.unwrap().await.unwrap();
            let mut driver = h3::server::builder()
                .enable_extended_connect(enabled)
                .build::<_, Bytes>(h3_quinn::Connection::new(conn.clone()))
                .await
                .unwrap();
            let (req, mut stream) = driver
                .accept()
                .await
                .unwrap()
                .unwrap()
                .resolve_request()
                .await
                .unwrap();
            assert_eq!(req.uri().path(), "/capabilities");
            assert!(stream.recv_data().await.unwrap().is_none());
            stream
                .send_response(http::Response::builder().status(status).body(()).unwrap())
                .await
                .unwrap();
            if size != 0 {
                stream.send_data(vec![0; size].into()).await.unwrap();
            }
            stream.finish().await.unwrap();
            conn.closed().await
        };
        let (result, _) = timeout(Duration::from_secs(7), async { tokio::join!(setup, peer) })
            .await
            .unwrap();
        match status {
            401 | 403 => assert!(matches!(result, Err(Error::Auth))),
            _ if enabled => assert!(matches!(result, Err(Error::Http))),
            _ => assert!(matches!(result, Err(Error::Capability))),
        }
    }
    let (endpoint, tls) = fixture();
    let token = "a".repeat(64);
    let setup = ClientConnection::connect_h3_with_capabilities(
        endpoint.local_addr().unwrap(),
        "invalid.test",
        tls,
        "localhost",
        &token,
        || panic!("untrusted peer"),
        || panic!("untrusted HTTP setup"),
    );
    let peer = async { endpoint.accept().await.unwrap().await };
    let (result, accepted) = timeout(Duration::from_secs(5), async { tokio::join!(setup, peer) })
        .await
        .unwrap();
    assert!(accepted.is_err());
    assert!(matches!(result, Err(Error::Tls)));
}
