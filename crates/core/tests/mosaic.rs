#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::{Client, FlowOptions};
use passgo_protocol::{Protocol, Target, WINDOW};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    time::timeout,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reliable_and_coded_tcp_preserve_bytes_and_shutdown() {
    let fixture = support::Fixture::new(false).await;
    for carrier in [Carrier::H2, Carrier::H3] {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = target.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            let (mut read, mut write) = socket.split();
            tokio::io::copy(&mut read, &mut write).await.unwrap();
            write.shutdown().await.unwrap();
            assert!(
                timeout(Duration::from_millis(100), target.accept())
                    .await
                    .is_err()
            );
        });
        let mut config = fixture.config(Protocol::Mosaic, carrier);
        config.resources.buffer_bytes = 32 * 1024 * 1024;
        config.resources.window_bytes = 2 * 1024 * 1024;
        config.upload_bytes_per_second = 0;
        let token = fixture.token.clone();
        let client =
            Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
        let tunnel = client
            .open_tcp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::tcp(),
            )
            .await
            .unwrap();
        let (app, core) = tokio::io::duplex(WINDOW);
        let forward = tokio::spawn(tunnel.forward_io(Box::new(core)));
        let (mut read, mut write) = tokio::io::split(app);
        let data: Vec<u8> = (0..1024 * 1024).map(|i| (i % 239) as u8).collect();
        timeout(Duration::from_secs(20), async {
            tokio::join!(
                async {
                    write.write_all(&data).await.unwrap();
                    write.shutdown().await.unwrap();
                },
                async {
                    let mut output = vec![0; data.len()];
                    read.read_exact(&mut output).await.unwrap();
                    assert_eq!(output, data);
                    assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
                }
            );
            forward.await.unwrap().unwrap();
            echo.await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(client.snapshot().resources.flows_used, 0);
    }
    fixture.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_udp_fragments_large_messages_without_reopening_the_association() {
    let fixture = support::Fixture::new(false).await;
    let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let mut buffer = vec![0; 16001];
        let mut peer = None;
        for _ in 0..3 {
            let (size, source) = target.recv_from(&mut buffer).await.unwrap();
            assert!(peer.is_none_or(|old| old == source));
            peer = Some(source);
            target.send_to(&buffer[..size], source).await.unwrap();
        }
    });
    let client = fixture.client(Protocol::Mosaic, Carrier::H3);
    let mut tunnel = client
        .open_udp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            FlowOptions::udp(true).packet_size(16000),
        )
        .await
        .unwrap();
    assert_eq!(tunnel.packet_limit(), 16000);
    timeout(Duration::from_secs(15), async {
        for size in [0, 1200, 16000] {
            let bytes = bytes::Bytes::from(vec![0x93; size]);
            tunnel.send(bytes.clone()).await.unwrap();
            assert_eq!(tunnel.recv().await.unwrap(), bytes);
        }
        tunnel.close().await;
        echo.await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(client.snapshot().resources.flows_used, 0);
    fixture.server.shutdown().await;
}
