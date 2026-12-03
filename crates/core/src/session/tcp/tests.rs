#![allow(clippy::unwrap_used)]
use super::*;
use crate::{budget::Budget, session};
use passgo_transport::{Carrier, ClientConnection, Gateway, Identity, Stream};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::mpsc};
use tokio_util::sync::CancellationToken;

struct Harness {
    link: Link,
    remote: Stream,
    serving: tokio::task::JoinHandle<passgo_transport::Result<()>>,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.serving.abort();
    }
}
async fn harness(protocol: Protocol) -> Harness {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca = cert.cert.pem();
    let tls = passgo_transport::tls::server(
        ca.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h2",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = Gateway {
        authenticate: Arc::new(|_| {
            Some(Identity {
                id: "test".into(),
                cancel: CancellationToken::new(),
            })
        }),
        capabilities: Arc::new(|_| Bytes::new()),
        incoming,
        path: "/passgo".into(),
    };
    let serving = tokio::spawn(passgo_transport::serve_h2(
        listener,
        tls,
        gateway,
        CancellationToken::new(),
    ));
    let connection =
        ClientConnection::connect(address, "localhost", Some(ca.as_bytes()), Carrier::H2)
            .await
            .unwrap();
    let stream = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let remote = requests.recv().await.unwrap().stream;
    let opening = session::open_frame(
        protocol,
        &Target::new("localhost", 1).unwrap(),
        &session::Options::tcp(),
        0,
    );
    let (_, mut n) = session::negotiate(&opening, &stream).unwrap();
    n.window = 4096;
    n.rx_grant = 4096;
    n.tx_grant = 4096;
    Harness {
        link: Link {
            stream,
            n,
            budget: Budget::new(100_000_000),
        },
        remote,
        serving,
    }
}
fn bytes(link: &Link, offset: u64, data: Bytes) -> Input {
    Input::Wire(Event {
        frame: link.bound("BYTES", vec![V::U(offset), V::B(data)]),
        native: false,
    })
}

#[tokio::test]
async fn tiny_frames_bound_storage_and_acknowledge_only_short_writes() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol).await;
        let (mut app, io) = tokio::io::duplex(8);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        for i in 0..4096 {
            state
                .process(
                    bytes(&h.link, i, Bytes::copy_from_slice(&[(i % 251) as u8])),
                    &h.link,
                )
                .await
                .unwrap();
        }
        assert!(state.pending.capacity() <= h.link.n.window);
        assert_eq!(state.rx.written, 0);
        assert!(matches!(
            state
                .process(bytes(&h.link, 4096, Bytes::from_static(b"x")), &h.link)
                .await,
            Err(crate::Error::Protocol(Error::Limit))
        ));
        let input = state.next(&mut h.link).await.unwrap();
        assert!(matches!(input, Input::Written(8)));
        state.process(input, &h.link).await.unwrap();
        state.process(Input::Commit, &h.link).await.unwrap();
        let commit = h.remote.recv().await.unwrap().frame;
        let cursor = match protocol {
            Protocol::Anchor => commit.uint(1).unwrap(),
            Protocol::Quota => commit.uint(0).unwrap() - h.link.n.window as u64,
            Protocol::Folio => commit.uint(0).unwrap(),
        };
        assert_eq!(cursor, 8);
        assert_eq!(state.pending.len(), 4088);
        let mut received = [0; 8];
        app.read_exact(&mut received).await.unwrap();
        assert_eq!(received, [0, 1, 2, 3, 4, 5, 6, 7]);
        if protocol == Protocol::Anchor {
            h.link.n.epoch += 1;
            state.resume(0, None, &h.link).await.unwrap();
            assert!(state.pending.is_empty());
            assert_eq!(state.rx.written, 8);
            state
                .process(
                    bytes(&h.link, 0, Bytes::from_static(&[0, 1, 2, 3, 4, 5, 6, 7, 8])),
                    &h.link,
                )
                .await
                .unwrap();
            let input = state.next(&mut h.link).await.unwrap();
            state.process(input, &h.link).await.unwrap();
            assert_eq!(state.rx.written, 9);
            assert_eq!(app.read_u8().await.unwrap(), 8);
        }
    }
}

#[tokio::test]
async fn stalled_write_deadline_precedes_other_ready_work() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol).await;
        let (mut app, io) = tokio::io::duplex(1);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        state
            .process(bytes(&h.link, 0, Bytes::from_static(b"blocked")), &h.link)
            .await
            .unwrap();
        let input = state.next(&mut h.link).await.unwrap();
        state.process(input, &h.link).await.unwrap();
        app.write_all(b"x").await.unwrap();
        state.write_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        assert!(matches!(
            state.next(&mut h.link).await,
            Err(crate::Error::Protocol(Error::Timeout))
        ));
        assert_eq!(state.rx.written, 1);
    }
}
