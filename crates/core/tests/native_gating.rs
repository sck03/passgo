#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_protocol::{
    Protocol, Target,
    wire::{self, Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection};
use std::time::Duration;
use tokio::net::UdpSocket;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn early_native_packets_have_no_egress_and_control_survives_datagram_pressure() {
    let fixture = support::Fixture::new(false).await;
    let ca = std::fs::read(&fixture.ca).unwrap();
    let connection = ClientConnection::connect(
        fixture.server.addresses[0],
        "localhost",
        Some(&ca),
        Carrier::H3,
    )
    .await
    .unwrap();
    for protocol in Protocol::ALL {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = peer.local_addr().unwrap();
        let mut stream = connection
            .open("localhost", "/passgo", &fixture.token, protocol)
            .await
            .unwrap();
        let packet = |epoch, seq| {
            let mut fields = vec![V::U(seq), V::B(Bytes::from_static(b"message"))];
            if protocol == Protocol::Anchor {
                fields.insert(0, V::U(epoch));
            }
            Frame::new(protocol, "PACKET", fields)
        };
        for seq in 0..32 {
            stream.send_native(&packet(1, seq)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let mut fields = vec![
            V::U(1),
            wire::encode_target(&Target::new(address.ip().to_string(), address.port()).unwrap()),
            V::from("udp"),
            wire::list(&["native-dgram"]),
        ];
        if protocol == Protocol::Quota {
            fields.push(
                passgo_protocol::quota::Contract::new(
                    passgo_protocol::quota::Class::Normal,
                    0,
                    65536,
                )
                .encode(),
            );
        } else if protocol == Protocol::Folio {
            fields.push(wire::list(&["plain"]));
        }
        fields.push(wire::limits(1000, 65536));
        stream
            .send(&Frame::new(protocol, protocol.open_op(), fields))
            .await
            .unwrap();
        let ok = tokio::time::timeout(Duration::from_secs(2), stream.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ok.frame.op, protocol.ok_op());
        let mut buffer = [0; 64];
        assert!(
            tokio::time::timeout(Duration::from_millis(40), peer.recv_from(&mut buffer))
                .await
                .is_err()
        );
        stream.activate_datagrams();
        stream.send_native(&packet(1, 100)).await.unwrap();
        let (_, remote) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .unwrap()
            .unwrap();
        for _ in 0..64 {
            peer.send_to(b"reply", remote).await.unwrap();
        }
        let mut reset = vec![V::from("PROTOCOL")];
        if protocol == Protocol::Anchor {
            reset.insert(0, V::U(1));
        }
        stream
            .send(&Frame::new(protocol, "RESET", reset))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match stream.recv().await {
                    Ok(event) if event.native => {}
                    Ok(event) => {
                        assert_eq!(event.frame.op, "RESET");
                        break;
                    }
                    Err(_) => break,
                }
            }
        })
        .await
        .unwrap();
    }
    fixture.server.shutdown().await;
}
