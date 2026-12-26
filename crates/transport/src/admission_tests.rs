//! Real peers distinguish bounded setup from authenticated connection ownership.
use crate::*;
use std::sync::atomic::{AtomicUsize, Ordering};
struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
#[tokio::test]
async fn authenticated_connections_exceed_sixty_four_and_resources_release_on_disconnect() {
    for carrier in [Carrier::H2, Carrier::H3] {
        tokio::time::timeout(Duration::from_secs(20), async {
            let cert =
                rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("certificate");
            let pem = cert.cert.pem();
            let tls = tls::server(
                pem.as_bytes(),
                cert.signing_key.serialize_pem().as_bytes(),
                b"h3",
            )
            .expect("TLS");
            let (tcp, udp, address) =
                server_listeners("127.0.0.1:0".parse().expect("address"), tls).expect("listeners");
            let used = Arc::new(AtomicUsize::new(0));
            let count = used.clone();
            let revoke = CancellationToken::new();
            let identity_cancel = revoke.clone();
            let (incoming, _requests) = mpsc::channel(1);
            let gateway = Gateway {
                pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
                reserve_connection: Arc::new(move |_| {
                    let mut current = count.load(Ordering::SeqCst);
                    loop {
                        if current >= 65 {
                            return None;
                        }
                        match count.compare_exchange_weak(
                            current,
                            current + 1,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => break,
                            Err(actual) => current = actual,
                        }
                    }
                    Some(Box::new(Reservation(count.clone())))
                }),
                authenticate: Arc::new(move |token| {
                    (token == "ab".repeat(32)).then(|| Identity {
                        id: "fixture".into(),
                        cancel: identity_cancel.clone(),
                    })
                }),
                capabilities: Arc::new(|_| Bytes::from_static(b"caps")),
                download: None,
                incoming,
                path: "/passgo".into(),
            };
            let stop = CancellationToken::new();
            let serving = match carrier {
                Carrier::H2 => {
                    drop(udp);
                    let tls = tls::server(
                        pem.as_bytes(),
                        cert.signing_key.serialize_pem().as_bytes(),
                        b"h2",
                    )
                    .expect("TLS");
                    tokio::spawn(serve_h2(tcp, tls, gateway, stop.clone()))
                }
                Carrier::H3 => {
                    drop(tcp);
                    tokio::spawn(serve_h3(udp, gateway, stop.clone()))
                }
            };
            let mut peers = Vec::new();
            for _ in 0..65 {
                let peer =
                    ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                        .await
                        .expect("connection");
                assert_eq!(
                    peer.capabilities("localhost", &"ab".repeat(32))
                        .await
                        .expect("capabilities"),
                    Bytes::from_static(b"caps")
                );
                peers.push(peer);
            }
            assert_eq!(used.load(Ordering::SeqCst), 65);
            let extra =
                ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                    .await
                    .expect("extra connection");
            assert!(
                extra
                    .capabilities("localhost", &"cd".repeat(32))
                    .await
                    .is_err()
            );
            assert_eq!(
                used.load(Ordering::SeqCst),
                65,
                "authentication precedes resource admission"
            );
            assert!(
                extra
                    .capabilities("localhost", &"ab".repeat(32))
                    .await
                    .is_err(),
                "resource exhaustion is explicit"
            );
            assert_eq!(
                peers[0]
                    .capabilities("localhost", &"ab".repeat(32))
                    .await
                    .expect("old connection"),
                Bytes::from_static(b"caps")
            );
            drop(extra);
            drop(peers);
            tokio::time::timeout(Duration::from_secs(3), async {
                while used.load(Ordering::SeqCst) != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("connection reservations released");
            let revoked =
                ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                    .await
                    .expect("revocable connection");
            revoked
                .capabilities("localhost", &"ab".repeat(32))
                .await
                .expect("authenticated owner");
            revoke.cancel();
            tokio::time::timeout(Duration::from_secs(3), async {
                while used.load(Ordering::SeqCst) != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("revocation releases idle connection storage");
            drop(revoked);
            stop.cancel();
            serving.await.expect("server task").expect("server");
        })
        .await
        .expect("bounded connection admission regression");
    }
}
