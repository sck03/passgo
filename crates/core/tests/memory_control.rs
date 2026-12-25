#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::Command;
use passgo_core::{Error, client::FlowOptions};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test]
async fn reclamation_and_platform_pressure_keep_active_flows_and_stable_fake_ips() {
    let fixture = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (mut r, mut w) = socket.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
            let client = fixture.client(protocol, carrier);
            let mapped = client.fake_ip.allocate("memory.invalid", true).unwrap();
            let tunnel = client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap();
            let id = tunnel.flow_id();
            let (mut app, io) = tokio::io::duplex(1024);
            let flow = tokio::spawn(tunnel.forward_io(Box::new(io)));
            let mut bytes = [0; 6];
            app.write_all(b"before").await.unwrap();
            app.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"before");
            let before = client.snapshot();
            let diagnostics = client
                .command(Command::Diagnostics {
                    expected_instance: before.instance.clone(),
                    expected_generation: before.generation,
                })
                .await
                .snapshot
                .unwrap();
            assert!(diagnostics.backpressure.is_some());
            assert_eq!(diagnostics.generation, before.generation);
            assert!(client.snapshot().backpressure.is_none());
            assert_eq!(
                client
                    .command(Command::Diagnostics {
                        expected_instance: before.instance.clone(),
                        expected_generation: 0
                    })
                    .await
                    .error
                    .as_deref(),
                Some("CONFLICT")
            );
            assert!(before.resources.memory.in_use_bytes > 0);
            let cleared = client
                .command(Command::ClearDnsCache {
                    expected_instance: before.instance.clone(),
                    expected_generation: before.generation,
                })
                .await
                .snapshot
                .unwrap();
            assert_eq!(cleared.generation, before.generation);
            assert_eq!(cleared.network_generation, before.network_generation);
            assert!(cleared.flows.iter().any(|flow| flow.id == id));
            let rejected = client
                .command(Command::ReleaseMemory {
                    expected_instance: before.instance.clone(),
                    expected_generation: 0,
                })
                .await;
            assert_eq!(rejected.error.as_deref(), Some("CONFLICT"));
            let rejected = client
                .command(Command::ReleaseMemory {
                    expected_instance: "stale".into(),
                    expected_generation: before.generation,
                })
                .await;
            assert_eq!(rejected.error.as_deref(), Some("INSTANCE_CONFLICT"));
            let released = client
                .command(Command::ReleaseMemory {
                    expected_instance: before.instance.clone(),
                    expected_generation: before.generation,
                })
                .await
                .snapshot
                .unwrap();
            assert_eq!(released.generation, before.generation);
            assert_eq!(released.network_generation, before.network_generation);
            assert_eq!(released.flows[0].id, id);
            assert_eq!(released.resources.memory.cached_bytes, Some(0));
            assert!(released.resources.memory.in_use_bytes > 0);
            client.memory_pressure(2).await.unwrap();
            let pressure = client.snapshot();
            assert_eq!(pressure.resources.memory.retention_suppressed, Some(true));
            assert_eq!(pressure.resources.memory.cached_bytes, Some(0));
            assert_eq!(
                client.fake_ip.reverse(mapped).as_deref(),
                Some("memory.invalid")
            );
            app.write_all(b"after!").await.unwrap();
            app.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"after!");
            client.memory_pressure(0).await.unwrap();
            assert_eq!(
                client.snapshot().resources.memory.retention_suppressed,
                Some(false)
            );
            assert!(client.memory_pressure(3).await.is_err());
            client
                .command(Command::CloseFlow {
                    expected_instance: before.instance,
                    expected_generation: before.generation,
                    flow_id: id,
                })
                .await;
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(3), flow)
                    .await
                    .unwrap()
                    .unwrap(),
                Err(Error::Cancelled)
            ));
            peer.abort();
        }
    }
    fixture.server.shutdown().await;
}
