use crate::*;
use passgo_protocol::wire::{Frame, Value as V};

#[tokio::test]
async fn authenticated_native_window_survives_delayed_consumer() {
    let cert =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("loopback certificate");
    let pem = cert.cert.pem();
    let key = cert.signing_key.serialize_pem();
    let (_, endpoint, address) = server_listeners(
        "127.0.0.1:0".parse().expect("loopback address"),
        tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("loopback TLS"),
    )
    .expect("loopback listeners");
    let token = "ab".repeat(32);
    let expected = token.clone();
    let (incoming, mut requests) = mpsc::channel(1);
    let stop = CancellationToken::new();
    let serving = tokio::spawn(serve_h3(
        endpoint,
        Gateway {
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
            download: None,
            authenticate: Arc::new(move |value| {
                (value == expected).then(|| Identity {
                    id: "test".into(),
                    cancel: CancellationToken::new(),
                })
            }),
            capabilities: Arc::new(|_| Bytes::new()),
            incoming,
            path: "/passgo".into(),
        },
        stop.clone(),
    ));
    let connection =
        ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H3)
            .await
            .expect("loopback H3");
    let sender = connection
        .open("localhost", "/passgo", &token, Protocol::Folio)
        .await
        .expect("authenticated request");
    let mut receiver = requests.recv().await.expect("incoming request").stream;
    receiver.activate_datagrams();
    let oversized = Frame::new(
        Protocol::Folio,
        "PACKET",
        vec![V::U(0), V::B(vec![0; 16_000].into())],
    );
    assert!(matches!(
        sender.send_native(&oversized).await,
        Err(Error::Wire(passgo_protocol::Error::TooLarge))
    ));
    assert_eq!(
        sender
            .datagram_counters
            .too_large
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // Eight pages of four originals and one parity fit the sender's bounded
    // window. Pause the application consumer, as during a paced socket write.
    for sequence in 0..40 {
        sender
            .send_native(&Frame::new(
                Protocol::Folio,
                "PACKET",
                vec![
                    V::U(sequence),
                    V::B(Bytes::from(vec![sequence as u8; 1000])),
                ],
            ))
            .await
            .expect("native send");
        tokio::time::timeout(Duration::from_secs(2), async {
            while receiver.native_rx.as_ref().expect("native inbox").len() != sequence as usize + 1
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("bounded native window must fit without application drops");
    }
    for sequence in 0..40 {
        let event = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await
            .expect("receive timeout")
            .expect("native receive");
        assert!(event.native);
        assert_eq!(event.frame.uint(0).expect("sequence"), sequence);
        assert_eq!(
            event.frame.data(1).expect("payload").as_ref(),
            &[sequence as u8; 1000]
        );
    }
    assert_eq!(
        sender
            .datagram_counters
            .sent
            .load(std::sync::atomic::Ordering::Relaxed),
        40
    );
    assert_eq!(
        receiver
            .datagram_counters
            .received
            .load(std::sync::atomic::Ordering::Relaxed),
        40
    );
    assert_eq!(
        receiver
            .datagram_counters
            .queue_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    stop.cancel();
    serving
        .await
        .expect("server task")
        .expect("server shutdown");
}
