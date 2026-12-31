//! Reproducible loopback transfer measurements, not a product throughput limit.
#![allow(clippy::unwrap_used)]
#[path = "../tests/support/mod.rs"]
mod support;

use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let cycles: usize = std::env::args()
        .nth(1)
        .map_or(1, |s| s.parse().expect("cycle count"));
    assert!((1..=20).contains(&cycles));
    let bytes = 8 * 1024 * 1024;
    let data = Arc::new((0..bytes).map(|n| (n % 239) as u8).collect::<Vec<_>>());
    for mode in ["auto", "manual512", "shared4", "manual2m"] {
        let fixture = support::Fixture::configured(false, |config| {
            // Match the historical measurement's explicit test rate.
            if mode == "shared4" {
                config.resources.buffer_bytes = 4 * 1024 * 1024;
            }
        })
        .await;
        for cycle in 0..cycles {
            for download in [false, true] {
                for shift in 0..Protocol::ALL.len() {
                    let protocol = Protocol::ALL[(shift + cycle) % Protocol::ALL.len()];
                    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let address = target.local_addr().unwrap();
                    let expected = data.clone();
                    let peer = tokio::spawn(async move {
                        let (mut stream, _) = target.accept().await.unwrap();
                        if download {
                            stream.write_all(&expected).await.unwrap();
                            stream.shutdown().await.unwrap();
                            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
                        } else {
                            let mut received = vec![0; expected.len()];
                            stream.read_exact(&mut received).await.unwrap();
                            assert_eq!(received.as_slice(), expected.as_slice());
                            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
                            stream.shutdown().await.unwrap();
                        }
                    });
                    let mut config = fixture.config(protocol, Carrier::H3);
                    match mode {
                        "manual512" => config.resources.window_bytes = 512 * 1024,
                        "manual2m" => config.resources.window_bytes = 2 * 1024 * 1024,
                        "shared4" => config.resources.buffer_bytes = 4 * 1024 * 1024,
                        _ => {}
                    }
                    let token = fixture.token.clone();
                    let client =
                        Client::with_credentials(config, Arc::new(move |_| Some(token.clone())))
                            .unwrap();
                    let tunnel = client
                        .open_tcp(
                            Target::new(address.ip().to_string(), address.port()).unwrap(),
                            FlowOptions::tcp(),
                        )
                        .await
                        .unwrap();
                    let path = client.snapshot().flows.into_iter().next().unwrap();
                    let (mut app, core) = tokio::io::duplex(49152);
                    let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
                    let started = Instant::now();
                    tokio::time::timeout(Duration::from_secs(60), async {
                        if download {
                            app.shutdown().await.unwrap();
                            let mut received = vec![0; data.len()];
                            app.read_exact(&mut received).await.unwrap();
                            assert_eq!(received.as_slice(), data.as_slice());
                        } else {
                            app.write_all(&data).await.unwrap();
                            app.shutdown().await.unwrap();
                        }
                        assert_eq!(app.read(&mut [0]).await.unwrap(), 0);
                        forward.await.unwrap().unwrap();
                        peer.await.unwrap();
                    })
                    .await
                    .expect("complete transfer deadline");
                    let elapsed = started.elapsed().as_secs_f64();
                    assert_eq!(client.snapshot().resources.flows_used, 0);
                    println!(
                        "{}",
                        json!({"mode":mode,"cycle":cycle,"direction":if download {"Download"} else {"Upload"},
                        "protocol":protocol.key(),"carrier":"h3","bytes_per_direction":bytes,
                        "duration_ms":elapsed*1000.0,"app_mbps_per_direction":bytes as f64*8.0/elapsed/1_000_000.0,
                        "negotiated_window_B":path.negotiated_window,"sampled":false,
                        "explicit_test_rate_Bps":100_000_000,"scope":"loopback; verified content and EOF; no WAN claim"})
                    );
                }
            }
        }
        fixture.server.shutdown().await;
    }
}
