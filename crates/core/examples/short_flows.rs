//! Sequential loopback flows. Isolated peers; no host routing or WAN traffic.
use passgo_core::{
    client::{Client, FlowOptions},
    config::ClientConfig,
};
use passgo_protocol::Target;
use passgo_transport::{Carrier, Gateway, Identity};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("cert");
    let pem = cert.cert.pem();
    let private =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp/short-flows");
    std::fs::create_dir_all(&private).expect("directory");
    let ca = private.join("ca.pem");
    std::fs::write(&ca, &pem).expect("CA");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen");
    let address = listener.local_addr().expect("address");
    let tls = passgo_transport::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h2",
    )
    .expect("tls");
    let calls = Arc::new(AtomicUsize::new(0));
    let caps_calls = calls.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let stop = CancellationToken::new();
    let serving = tokio::spawn(passgo_transport::serve_h2(
        listener,
        tls,
        Gateway {
            pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
            download: None,
            authenticate: Arc::new(|_| {
                Some(Identity {
                    id: "bench".into(),
                    cancel: CancellationToken::new(),
                })
            }),
            capabilities: Arc::new(move |_| {
                caps_calls.fetch_add(1, Ordering::Relaxed);
                bytes::Bytes::from_static(br#"{"wire_version":2,"instance":"11111111111111111111111111111111","generation":1,"anchor_attach":true,"folio_repair":false,"protocols":["anchor"],"tcp":true,"udp":true}"#)
            }),
            incoming: tx,
            path: "/passgo".into(),
        },
        stop.clone(),
    ));
    // The gateway counts preparation requests and rejects every OPEN. No target
    // allocation occurs, and no ambiguous business operation is retried.
    let mut config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[routing]\nprofile='proxy-all'\n[[nodes]]\nname='bench'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'").expect("config");
    config.nodes[0].port = address.port();
    config.nodes[0].ca_file = Some(ca);
    config.carriers = vec![Carrier::H2];
    config.node_strategy = passgo_core::config::Strategy::Manual;
    config.protocol_strategy = passgo_core::config::Strategy::Manual;
    config.protocols = vec![passgo_protocol::Protocol::Anchor];
    let peer = tokio::spawn(async move {
        while let Some(mut request) = rx.recv().await {
            request.stream.recv_control().await.expect("receive OPEN");
            request
                .stream
                .send(&passgo_protocol::wire::Frame::failure(
                    request.protocol,
                    passgo_protocol::Error::Denied,
                ))
                .await
                .expect("send explicit denial");
            request.stream.finish().await.expect("finish denial");
        }
    });
    let mut samples = Vec::new();
    let client = Client::with_credentials(config.clone(), Arc::new(|_| Some("ab".repeat(32))))
        .expect("client");
    let cold = std::env::args().any(|a| a == "--cold");
    for _ in 0..64 {
        let fresh;
        let client = if cold {
            fresh = Client::with_credentials(config.clone(), Arc::new(|_| Some("ab".repeat(32))))
                .expect("client");
            &fresh
        } else {
            &client
        };
        let start = Instant::now();
        let result = client
            .open_tcp(
                Target::new("127.0.0.1", 1).expect("target"),
                FlowOptions::tcp(),
            )
            .await;
        assert!(
            matches!(
                &result,
                Err(passgo_core::Error::Protocol(passgo_protocol::Error::Denied))
            ),
            "expected explicit DENIED, got {:?}",
            result.err()
        );
        samples.push(start.elapsed().as_micros());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    samples.sort_unstable();
    println!(
        "{}",
        serde_json::json!({"samples":64,"p50_us":samples[32],"p95_us":samples[60],"capability_requests":calls.load(Ordering::Relaxed),"scope":"local H2 preparation and explicit DENIED, no business replay"})
    );
    stop.cancel();
    peer.abort();
    serving.abort();
}
