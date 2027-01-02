#![allow(clippy::unwrap_used)]
#[path = "support/relay.rs"]
mod relay;
mod support;
use passgo_core::server::Capabilities;
use passgo_protocol::{
    Protocol, Target,
    wire::{self, Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection, Stream};
use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream, UdpSocket},
    time::timeout,
};

async fn connection(f: &support::Fixture, address: SocketAddr) -> Arc<ClientConnection> {
    let ca = std::fs::read(&f.ca).unwrap();
    ClientConnection::connect(address, "localhost", Some(&ca), Carrier::H3)
        .await
        .unwrap()
}
async fn open(
    connection: &Arc<ClientConnection>,
    token: &str,
    target: &TcpListener,
) -> (Stream, TcpStream) {
    let mut stream = connection
        .open("localhost", "/passgo", token, Protocol::Anchor)
        .await
        .unwrap();
    let dest = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    stream
        .send(&Frame::new(
            Protocol::Anchor,
            "OPEN",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                wire::encode_target(&dest),
                V::from("tcp"),
                wire::list(&["stream"]),
                wire::limits(0, 65536),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(stream.recv().await.unwrap().frame.op, "OK");
    (stream, target.accept().await.unwrap().0)
}
async fn capacity(connection: &Arc<ClientConnection>, token: &str) -> passgo_control::FlowCapacity {
    let bytes = connection.capabilities("localhost", token).await.unwrap();
    serde_json::from_slice::<Capabilities>(&bytes)
        .unwrap()
        .resources
        .unwrap()
}
fn reset(socket: TcpStream) {
    socket2::SockRef::from(&socket)
        .set_linger(Some(Duration::ZERO))
        .unwrap();
    drop(socket);
}
async fn verify_other_request(
    connection: &Arc<ClientConnection>,
    token: &str,
    target: &TcpListener,
) -> (Stream, TcpStream) {
    timeout(Duration::from_secs(2), async {
        while capacity(connection, token).await.global_used != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (mut other, mut peer) = open(connection, token, target).await;
        peer.write_all(b"healthy").await.unwrap();
        let data = other.recv().await.unwrap().frame;
        assert_eq!(data.op, "BYTES");
        assert_eq!(&data.data(2).unwrap()[..], b"healthy");
        (other, peer)
    })
    .await
    .expect("flow credit released before the RESET deadline")
}

#[tokio::test]
async fn stalled_reset_releases_the_flow_and_revocation_preserves_its_first_error() {
    timeout(Duration::from_secs(8), async {
        let f = support::Fixture::configured(false, |c| c.resources.flows = 1).await;
        let mut events = f.server.server.subscribe_event_log();
        let conn = connection(&f, f.server.addresses[0]).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut stalled, peer) = open(&conn, &f.token, &listener).await;
        reset(peer);
        assert_eq!(stalled.recv().await.unwrap().frame.op, "RESET");
        // Intentionally omit the HTTP FIN on the first request.
        let healthy = verify_other_request(&conn, &f.token, &listener).await;
        let mut config = f.server_config.clone();
        config.devices[0].token_sha256 = hex::encode(rand::random::<[u8; 32]>());
        f.server.server.reload(config).unwrap();
        let reason = events.recv().await.unwrap().reason;
        assert!(reason.starts_with("FORWARD_IO "), "{reason}");
        assert!(reason.contains("wire_reason=DIAL outcome=forward-failed"));
        assert!(reason.len() <= 1024);
        assert!(reason.contains("cause=connection-reset"), "{reason}");
        assert!(reason.contains("reset_result=cancelled"), "{reason}");
        assert!(!reason.contains("reset_cancel_ms=none"));
        drop((healthy, stalled));
        f.server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn one_way_interruption_reports_eof_timeout_without_holding_business_credit() {
    timeout(Duration::from_secs(10), async {
        let f = support::Fixture::configured(false, |c| c.resources.flows = 1).await;
        let mut events = f.server.server.subscribe_event_log();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let stats = Arc::new(relay::Stats::default());
        let task = tokio::spawn(relay::run(
            socket,
            f.server.addresses[0],
            stats.clone(),
            Default::default(),
        ));
        let conn = connection(&f, addr).await;
        let monitoring = connection(&f, f.server.addresses[0]).await;
        let (stalled, peer) = open(&conn, &f.token, &listener).await;
        stats.cut_downstream.store(true, Ordering::Relaxed);
        reset(peer);
        let healthy = verify_other_request(&monitoring, &f.token, &listener).await;
        let before = capacity(&monitoring, &f.token).await;
        assert_eq!(before.global_used, 1);
        let event = events.recv().await.unwrap();
        for value in [
            "FORWARD_IO ",
            "wire_reason=DIAL",
            "cause=connection-reset",
            "stage=forward",
            "reset_result=timeout",
            "reset_stage=peer-eof",
            "reset_cancel_ms=none",
        ] {
            assert!(event.reason.contains(value), "{}", event.reason);
        }
        assert!(stats.view()["intentional_drops"][1].as_u64().unwrap() > 0);
        assert_eq!(stats.overflow.load(Ordering::Relaxed), 0);
        let after = capacity(&monitoring, &f.token).await;
        assert!(after.buffer_used < before.buffer_used);
        assert_eq!(after.global_used, 1);
        assert!(!task.is_finished(), "relay exited: {}", stats.view());
        drop((stalled, healthy));
        task.abort();
        f.server.shutdown().await;
    })
    .await
    .unwrap();
}
