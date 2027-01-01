#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_protocol::{
    Protocol, Target,
    wire::{self, Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection, Stream};
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};
use serde_json::json;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpListener};

fn frame(op: &str, fields: Vec<V>) -> Frame {
    Frame::new(Protocol::Anchor, op, fields)
}
async fn recv(stream: &mut Stream) -> Frame {
    tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .unwrap()
        .unwrap()
        .frame
}
async fn open(connection: &Arc<ClientConnection>, token: &str) -> Stream {
    connection
        .open("localhost", "/passgo", token, Protocol::Anchor)
        .await
        .unwrap()
}
struct Peer(tokio::task::JoinHandle<u64>);
impl Drop for Peer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn interruption(
    address: SocketAddr,
    ca: Vec<u8>,
    token: String,
    from: Carrier,
    to: Carrier,
    delay: u64,
    ordinal: usize,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap();
    let connection = ClientConnection::connect(address, "localhost", Some(&ca), from)
        .await
        .unwrap();
    let mut stream = open(&connection, &token).await;
    stream
        .send(&frame(
            "OPEN",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                wire::encode_target(&Target::new(target.ip().to_string(), target.port()).unwrap()),
                V::from("tcp"),
                wire::list(&["stream"]),
                wire::limits(0, 65536),
            ],
        ))
        .await
        .unwrap();
    let ok = recv(&mut stream).await;
    assert_eq!(ok.op, "OK", "open rejection: {:?}", ok.text(0));
    let lease = ok.data(1).unwrap();
    let epoch = ok.uint(2).unwrap();
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut peer = Peer(tokio::spawn(async move {
        let (mut read, mut write) = socket.split();
        let count = tokio::io::copy(&mut read, &mut write).await.unwrap();
        write.shutdown().await.unwrap();
        count
    }));
    let payload: Vec<u8> = (0..1024)
        .map(|i| ((i * 31 + ordinal * 17) % 251) as u8)
        .collect();
    stream
        .send(&frame(
            "BYTES",
            vec![
                V::U(epoch),
                V::U(0),
                V::B(Bytes::copy_from_slice(&payload[..512])),
            ],
        ))
        .await
        .unwrap();
    let mut delivered = Vec::new();
    while delivered.len() < 512 {
        let next = recv(&mut stream).await;
        match next.op.as_str() {
            "BYTES" => {
                assert_eq!(next.uint(1).unwrap(), delivered.len() as u64);
                delivered.extend_from_slice(&next.data(2).unwrap());
            }
            // Deliberately discard upload acknowledgements and withhold the
            // download commit. The new lease must resolve this ambiguity.
            "COMMIT" => {}
            _ => panic!("unexpected pre-interruption frame: {}", next.op),
        }
    }
    assert_eq!(delivered, payload[..512]);
    drop(stream);
    drop(connection);
    tokio::time::sleep(Duration::from_secs(delay)).await;

    let connection = ClientConnection::connect(address, "localhost", Some(&ca), to)
        .await
        .unwrap();
    let mut stream = open(&connection, &token).await;
    stream
        .send(&frame(
            "ATTACH",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::B(lease),
                V::U(epoch),
                V::B(rand::random::<[u8; 16]>().to_vec().into()),
                V::U(delivered.len() as u64),
                V::Null,
                wire::list(&["stream"]),
            ],
        ))
        .await
        .unwrap();
    let attached = recv(&mut stream).await;
    assert_eq!(attached.op, "ATTACHED");
    assert_eq!(
        attached.uint(2).unwrap(),
        512,
        "actual target write progress"
    );
    let epoch = attached.uint(1).unwrap();
    // Replay the uncertain prefix with fresh bytes. It must reach the existing
    // socket exactly once, without a second accept or lost bytes.
    stream
        .send(&frame(
            "BYTES",
            vec![V::U(epoch), V::U(0), V::B(Bytes::copy_from_slice(&payload))],
        ))
        .await
        .unwrap();
    stream
        .send(&frame("FIN", vec![V::U(epoch), V::U(payload.len() as u64)]))
        .await
        .unwrap();
    let (mut upload_fin, mut download_fin) = (false, false);
    while !upload_fin || !download_fin {
        let next = recv(&mut stream).await;
        match next.op.as_str() {
            "BYTES" => {
                assert_eq!(next.uint(1).unwrap(), delivered.len() as u64);
                delivered.extend_from_slice(&next.data(2).unwrap());
                assert!(delivered.len() <= payload.len());
                stream
                    .send(&frame(
                        "COMMIT",
                        vec![V::U(epoch), V::U(delivered.len() as u64), V::Bool(false)],
                    ))
                    .await
                    .unwrap();
            }
            "FIN" => {
                assert_eq!(next.uint(1).unwrap(), payload.len() as u64);
                assert_eq!(delivered, payload);
                stream
                    .send(&frame(
                        "FIN_ACK",
                        vec![V::U(epoch), V::U(delivered.len() as u64)],
                    ))
                    .await
                    .unwrap();
                download_fin = true;
            }
            "FIN_ACK" => {
                assert_eq!(next.uint(1).unwrap(), payload.len() as u64);
                upload_fin = true;
            }
            "COMMIT" => {}
            _ => panic!("unexpected resumed frame: {}", next.op),
        }
    }
    // A successful case ends HTTP cleanly. Dropping it here simulates a second
    // interruption and correctly retains the server lease for 15 seconds; many
    // such overlapping leases can hit the device's eight-flow admission limit.
    stream.finish().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.recv().await {
                Err(passgo_transport::Error::Eof) => break,
                Ok(event) => assert_eq!(event.frame.op, "COMMIT"),
                Err(error) => panic!("resumed HTTP did not close cleanly: {error:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!((&mut peer.0).await.unwrap(), payload.len() as u64);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "100 real 1-5 second transport interruptions; run explicitly for acceptance"]
async fn one_hundred_interruptions_preserve_socket_and_byte_integrity() {
    let fixture = support::Fixture::new(false).await;
    let ca = std::fs::read(&fixture.ca).unwrap();
    let seed: u64 = rand::random();
    let mut schedule = Vec::with_capacity(100);
    for from in [Carrier::H2, Carrier::H3] {
        for to in [Carrier::H2, Carrier::H3] {
            for n in 0..25 {
                schedule.push((from, to, 1 + n % 5));
            }
        }
    }
    schedule.shuffle(&mut StdRng::seed_from_u64(seed));
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/reports")
        .join(format!("anchor-recovery-{seed:016x}"));
    std::fs::create_dir_all(&directory).unwrap();
    let mut cases = Vec::with_capacity(100);
    let mut failed = 0;
    for (ordinal, (from, to, delay)) in schedule.into_iter().enumerate() {
        let started = std::time::Instant::now();
        let address = fixture.server.addresses[0];
        let ca = ca.clone();
        let token = fixture.token.clone();
        let outcome = tokio::spawn(async move {
            tokio::time::timeout(
                Duration::from_secs(20),
                interruption(address, ca, token, from, to, delay, ordinal),
            )
            .await
            .unwrap();
        })
        .await;
        let passed = outcome.is_ok();
        failed += usize::from(!passed);
        cases.push(json!({"ordinal": ordinal + 1, "from": from, "to": to,
            "interruption_seconds": delay, "elapsed_seconds": started.elapsed().as_secs_f64(),
            "passed": passed, "error": outcome.err().map(|error| error.to_string())}));
        // Retain every result even if a later interruption fails or CI stops.
        std::fs::write(directory.join("results.json"), serde_json::to_vec_pretty(&json!({
            "schema": 1, "scope": "loopback wire driver; transport teardown and new connection; not physical network changes",
            "seed": seed, "requested_cases": 100, "completed_cases": cases.len(), "failed": failed,
            "completed": cases.len() == 100, "passed": cases.len() == 100 && failed == 0, "cases": cases,
        })).unwrap()).unwrap();
        if !passed || (ordinal + 1) % 10 == 0 {
            eprintln!(
                "Anchor recovery: {}/100 complete, {failed} failures",
                ordinal + 1
            );
        }
    }
    fixture.server.shutdown().await;
    eprintln!("Evidence: {}", directory.display());
    assert_eq!(
        failed, 0,
        "inspect all 100 outcomes in the acceptance report"
    );
}
