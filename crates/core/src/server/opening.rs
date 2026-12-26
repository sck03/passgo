//! Own the complete pre-OK lifetime, including peer cancellation during dial.
use crate::{Error, Result};
use passgo_transport::Stream;
use std::future::Future;

#[cfg(test)]
pub(super) async fn run<T>(
    stream: &mut Stream,
    opening: impl Future<Output = Result<T>>,
) -> Result<T> {
    run_before(
        stream,
        tokio::time::Instant::now() + crate::dial::OPEN_TIMEOUT,
        opening,
    )
    .await
}
pub(super) async fn run_before<T>(
    stream: &mut Stream,
    deadline: tokio::time::Instant,
    opening: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! { biased;
        _ = stream.recv_control() => Err(Error::Cancelled),
        result = tokio::time::timeout_at(deadline, opening) =>
            result.unwrap_or_else(|_| Err(passgo_protocol::Error::Timeout.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use passgo_protocol::Protocol;
    use passgo_transport::{Carrier, ClientConnection, Gateway, Identity};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use tokio_util::sync::CancellationToken;

    struct Pending(Arc<AtomicBool>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn peer_reset_cancels_pending_allocation_on_both_carriers() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("cert");
        let pem = cert.cert.pem();
        let key = cert.signing_key.serialize_pem();
        for carrier in [Carrier::H2, Carrier::H3] {
            let tls =
                passgo_transport::tls::server(pem.as_bytes(), key.as_bytes(), b"h3").expect("tls");
            let (tcp, udp, address) =
                passgo_transport::server_listeners("127.0.0.1:0".parse().expect("address"), tls)
                    .expect("listeners");
            let (incoming, mut requests) = tokio::sync::mpsc::channel(1);
            let stop = CancellationToken::new();
            let gateway = Gateway {
                pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
                reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
                download: None,
                authenticate: Arc::new(|_| {
                    Some(Identity {
                        id: "fixture".into(),
                        cancel: CancellationToken::new(),
                    })
                }),
                capabilities: Arc::new(|_| bytes::Bytes::new()),
                incoming,
                path: "/passgo".into(),
            };
            let server = match carrier {
                Carrier::H2 => {
                    drop(udp);
                    let tls = passgo_transport::tls::server(pem.as_bytes(), key.as_bytes(), b"h2")
                        .expect("tls");
                    tokio::spawn(passgo_transport::serve_h2(tcp, tls, gateway, stop.clone()))
                }
                Carrier::H3 => {
                    drop(tcp);
                    tokio::spawn(passgo_transport::serve_h3(udp, gateway, stop.clone()))
                }
            };
            let connection =
                ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), carrier)
                    .await
                    .expect("connect");
            let stream = connection
                .open("localhost", "/passgo", &"ab".repeat(32), Protocol::Anchor)
                .await
                .expect("open");
            let mut remote = requests.recv().await.expect("request").stream;
            let dropped = Arc::new(AtomicBool::new(false));
            let guard = Pending(dropped.clone());
            let waiting = tokio::spawn(async move {
                run(&mut remote, async {
                    let _guard = guard;
                    std::future::pending::<Result<()>>().await
                })
                .await
            });
            tokio::task::yield_now().await;
            drop(stream);
            let result = tokio::time::timeout(Duration::from_secs(2), waiting)
                .await
                .expect("prompt cancellation")
                .expect("task");
            assert!(matches!(result, Err(Error::Cancelled)));
            assert!(dropped.load(Ordering::SeqCst));
            stop.cancel();
            server.abort();
        }
    }
}
