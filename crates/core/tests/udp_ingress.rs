#![allow(clippy::unwrap_used)]
mod support;
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use tokio_util::sync::CancellationToken;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn socks_oversize_does_not_reopen_or_replay_native_udp() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let fixture = support::Fixture::new(false).await;
        for protocol in Protocol::ALL {
            let client = fixture.client(protocol, Carrier::H3);
            let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = target.local_addr().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = listener.local_addr().unwrap();
            let cancel = CancellationToken::new();
            let task = tokio::spawn(passgo_core::socks::serve(
                listener,
                client.clone(),
                cancel.clone(),
            ));
            let mut control = TcpStream::connect(proxy).await.unwrap();
            control.write_all(&[5, 1, 0]).await.unwrap();
            let mut hello = [0; 2];
            control.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 0]);
            control
                .write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let mut response = [0; 10];
            control.read_exact(&mut response).await.unwrap();
            assert_eq!(&response[..4], &[5, 0, 0, 1]);
            let relay = SocketAddr::from((
                [127, 0, 0, 1],
                u16::from_be_bytes([response[8], response[9]]),
            ));
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let send = |payload: &[u8]| {
                let mut frame = vec![0, 0, 0, 1, 127, 0, 0, 1];
                frame.extend_from_slice(&address.port().to_be_bytes());
                frame.extend_from_slice(payload);
                frame
            };
            let mut buffer = [0; 2048];
            socket.send_to(&send(b"first"), relay).await.unwrap();
            let (n, original_peer) = target.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..n], b"first");
            target.send_to(&buffer[..n], original_peer).await.unwrap();
            let (n, _) = socket.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[10..n], b"first");
            let flow = client.snapshot().flows[0].id;
            socket.send_to(&send(&[42; 1001]), relay).await.unwrap();
            socket.send_to(&send(b"last"), relay).await.unwrap();
            let (n, peer) = target.recv_from(&mut buffer).await.unwrap();
            assert_eq!(peer, original_peer);
            assert_eq!(&buffer[..n], b"last");
            target.send_to(&buffer[..n], peer).await.unwrap();
            let (n, _) = socket.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[10..n], b"last");
            let view = client.snapshot();
            assert_eq!(view.flows.len(), 1);
            assert_eq!(view.flows[0].id, flow);
            assert_eq!(
                view.resources
                    .udp_ingress
                    .packet_rejections
                    .get("UDP_PAYLOAD_EXCEEDED"),
                Some(&1)
            );
            cancel.cancel();
            task.await.unwrap().unwrap();
            client.cancellation().cancel();
        }
        fixture.server.shutdown().await;
    })
    .await
    .unwrap();
}
