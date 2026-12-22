#![allow(clippy::unwrap_used)]
use super::*;
use passgo_protocol::wire::Value as V;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_stalled_record_resets_only_its_request_and_cannot_be_reused_or_deliver_a_partial_frame()
{
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = crate::tls::server(
        cert.cert.pem().as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h2",
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = crate::Gateway {
        download: None,
        path: "/passgo".into(),
        authenticate: Arc::new(|_| {
            Some(crate::Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::new()),
        incoming,
    };
    let serving = tokio::spawn(crate::serve_h2(listener, tls, gateway, stop.clone()));
    let connection = crate::ClientConnection::connect(
        address,
        "localhost",
        Some(cert.cert.pem().as_bytes()),
        crate::Carrier::H2,
    )
    .await
    .unwrap();
    let mut stream = connection
        .open(
            "localhost",
            "/passgo",
            &"a".repeat(64),
            passgo_protocol::Protocol::Anchor,
        )
        .await
        .unwrap();
    let mut peer = requests.recv().await.unwrap().stream;
    let status = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "STATUS",
        vec![V::U(1), V::B(vec![0; 32].into())],
    );
    stream.send(&status).await.unwrap();
    let data = Frame::new(
        passgo_protocol::Protocol::Anchor,
        "BYTES",
        vec![V::U(1), V::U(0), V::B(vec![1; 65500].into())],
    );
    stream.send(&data).await.unwrap();
    // Keep the stalled future alive while exhausting the bounded receive window.
    let mut complete = 1usize;
    let mut stalled = None;
    for _ in 0..32 {
        let mut sending = Box::pin(stream.send(&data));
        tokio::select! {
            result = &mut sending => { result.unwrap();complete+=1; },
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => { stalled=Some(sending);break; },
        }
    }
    let sending = stalled.take().expect("bounded peer window must stall");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(30)).await;
    assert!(matches!(sending.await, Err(Error::Timeout)));
    drop(stalled);
    assert!(matches!(stream.send(&status).await, Err(Error::Closed)));
    assert!(matches!(stream.recv().await, Err(Error::Closed)));
    tokio::time::resume();
    assert_eq!(peer.recv().await.unwrap().frame.op, "STATUS");
    let mut delivered = 0;
    loop {
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), peer.recv())
            .await
            .unwrap();
        if result.is_err() {
            break;
        }
        delivered += 1;
        assert!(
            delivered <= complete,
            "the unfinished record is never delivered as a frame"
        );
    }
    assert!(
        !connection.is_closed().await,
        "other requests retain the shared connection"
    );
    stop.cancel();
    drop(peer);
    drop(stream);
    drop(connection);
    serving.await.unwrap().unwrap();
}
