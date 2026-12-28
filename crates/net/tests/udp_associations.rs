#![allow(clippy::unwrap_used)]
#[path = "../../core/tests/support/mod.rs"]
mod support;
use etherparse::PacketBuilder;
use passgo_net::packet_port;
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tun_oversize_keeps_the_original_native_association() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let fixture = support::Fixture::new(false).await;
        // Mosaic's fragmented business ceiling exceeds an unfragmented TUN
        // packet. Its large-message boundary is tested by the Mosaic fixture.
        for protocol in Protocol::ALL
            .into_iter()
            .filter(|p| !p.descriptor().fragmented_udp())
        {
            let client = fixture.client(protocol, Carrier::H3);
            let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = target.local_addr().unwrap();
            let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
            let cancel = CancellationToken::new();
            let task = tokio::spawn(runner.run(false, cancel.clone()));
            let packet = |data: &[u8]| {
                let mut bytes = Vec::new();
                PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                    .udp(41000, address.port())
                    .write(&mut bytes, data)
                    .unwrap();
                bytes
            };
            let mut buffer = [0; 2048];
            port.input.send(packet(b"first")).await.unwrap();
            let (n, original_peer) = target.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..n], b"first");
            target.send_to(&buffer[..n], original_peer).await.unwrap();
            assert_eq!(&port.output.recv().await.unwrap()[28..], b"first");
            let flow = client.snapshot().flows[0].id;
            let limit = client.snapshot().flows[0].negotiated_payload.unwrap();
            port.input.send(packet(&vec![42; limit + 1])).await.unwrap();
            port.input.send(packet(b"last")).await.unwrap();
            let (n, peer) = target.recv_from(&mut buffer).await.unwrap();
            assert_eq!(peer, original_peer);
            assert_eq!(&buffer[..n], b"last");
            target.send_to(&buffer[..n], peer).await.unwrap();
            assert_eq!(&port.output.recv().await.unwrap()[28..], b"last");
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
