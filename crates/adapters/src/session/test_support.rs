#![allow(clippy::unwrap_used)]
use super::*;
use crate::budget::Budget;
use crate::session;
use bytes::Bytes;
use passgo_protocol::{Protocol, Target};
use passgo_transport::{Carrier, ClientConnection, Gateway, Identity, Stream};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::mpsc};
use tokio_util::sync::CancellationToken;
pub struct Harness {
    pub link: Link,
    pub remote: Stream,
    serving: tokio::task::JoinHandle<passgo_transport::Result<()>>,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.serving.abort();
    }
}
pub async fn harness(protocol: Protocol, options: session::Options) -> Harness {
    harness_on(protocol, options, Carrier::H2).await
}
pub async fn harness_on(
    protocol: Protocol,
    mut options: session::Options,
    carrier: Carrier,
) -> Harness {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca = cert.cert.pem();
    let tls = passgo_transport::tls::server(
        ca.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        match carrier {
            Carrier::H2 => b"h2",
            Carrier::H3 => b"h3",
        },
    )
    .unwrap();
    let (incoming, mut requests) = mpsc::channel(1);
    let gateway = Gateway {
        pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
        reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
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
    let stop = CancellationToken::new();
    let (address, serving) = match carrier {
        Carrier::H2 => {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            (
                listener.local_addr().unwrap(),
                tokio::spawn(passgo_transport::serve_h2(listener, tls, gateway, stop)),
            )
        }
        Carrier::H3 => {
            let endpoint =
                passgo_transport::h3_endpoint("127.0.0.1:0".parse().unwrap(), tls).unwrap();
            (
                endpoint.local_addr().unwrap(),
                tokio::spawn(passgo_transport::serve_h3(endpoint, gateway, stop)),
            )
        }
    };
    let connection = ClientConnection::connect(address, "localhost", Some(ca.as_bytes()), carrier)
        .await
        .unwrap();
    let stream = connection
        .open("localhost", "/passgo", &"a".repeat(64), protocol)
        .await
        .unwrap();
    let remote = requests.recv().await.unwrap().stream;
    let packet_limit = options.bind_path(stream.native_limit()).unwrap();
    let mut opening = session::open_frame(
        protocol,
        &Target::new("localhost", 1).unwrap(),
        &options,
        packet_limit,
    );
    if protocol == Protocol::Mosaic && !options.repair && !options.require_repair {
        opening.fields[4] = passgo_protocol::wire::list(&["plain"]);
    }
    let (_, mut n) = session::negotiate(&opening, &stream).unwrap();
    n.window = 4096;
    n.rx_grant = 4096;
    n.tx_grant = 4096;
    Harness {
        link: Link {
            stream,
            n,
            budget: Budget::new(100_000_000),
            network_generation: 0,
            budget_wait_micros: Default::default(),
        },
        remote,
        serving,
    }
}
