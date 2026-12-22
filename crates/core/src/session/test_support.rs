#![allow(clippy::unwrap_used)]
use super::*;
use crate::budget::Budget;
use crate::session;
use bytes::Bytes;
use passgo_transport::{Carrier, ClientConnection, Gateway, Identity, Stream};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_util::sync::CancellationToken;
pub(crate) struct Harness {
    pub link: Link,
    pub remote: Stream,
    serving: tokio::task::JoinHandle<passgo_transport::Result<()>>,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.serving.abort();
    }
}
pub(crate) async fn harness(protocol: Protocol, mut options: session::Options) -> Harness {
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
        download: None,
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
    let packet_limit = options.bind_path(stream.native_limit()).unwrap();
    let opening = session::open_frame(
        protocol,
        &Target::new("localhost", 1).unwrap(),
        &options,
        packet_limit,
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
            budget_wait_micros: Default::default(),
        },
        remote,
        serving,
    }
}
