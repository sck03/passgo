#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{Error, client::FlowOptions};
use passgo_protocol::{
    Protocol, Target,
    wire::{Frame, Value as V},
};
use passgo_transport::{Carrier, ClientConnection};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_h3_application_feedback_releases_device_slots_and_target_sockets() {
    let fixture = support::Fixture::configured(false, |c| {
        c.resources.device_flows = Some(8);
        c.resources.queue_ms = 0;
    })
    .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let connection = ClientConnection::connect(
        fixture.server.addresses[0],
        "localhost",
        Some(&std::fs::read(&fixture.ca).unwrap()),
        Carrier::H3,
    )
    .await
    .unwrap();
    let mut streams = Vec::new();
    let mut targets = Vec::new();
    for _ in 0..8 {
        let mut stream = connection
            .open("localhost", "/passgo", &fixture.token, Protocol::Quota)
            .await
            .unwrap();
        stream
            .send(&Frame::new(
                Protocol::Quota,
                "OFFER",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::A(vec![
                        V::U(4),
                        V::B(vec![127, 0, 0, 1].into()),
                        V::U(address.port() as u64),
                    ]),
                    V::from("tcp"),
                    V::A(vec![V::from("stream")]),
                    V::A(vec![
                        V::from("normal"),
                        V::from("ordinary"),
                        V::U(0),
                        V::U(0),
                        V::U(65536),
                        V::U(65536),
                    ]),
                    V::A(vec![V::U(65536), V::U(0), V::U(65536)]),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(stream.recv_control().await.unwrap().frame.op, "ACCEPT");
        let (mut target, _) = listener.accept().await.unwrap();
        target.write_all(&vec![7; 131072]).await.unwrap();
        let mut bytes = 0;
        while bytes < 65536 {
            let event = stream.recv_control().await.unwrap();
            if event.frame.op == "BYTES" {
                bytes += event.frame.data(1).unwrap().len();
            }
        }
        streams.push(stream);
        targets.push(target);
    }
    let client = fixture.client(Protocol::Quota, Carrier::H3);
    assert!(matches!(
        client
            .open_tcp(
                Target::new(address.ip().to_string(), address.port()).unwrap(),
                FlowOptions::tcp()
            )
            .await,
        Err(Error::Protocol(passgo_protocol::Error::DeviceLimit))
    ));
    tokio::time::timeout(Duration::from_secs(36), async {
        for stream in &mut streams {
            match stream.recv_control().await {
                Ok(event) => {
                    assert_eq!(event.frame.op, "RESET");
                    assert_eq!(event.frame.text(0).unwrap(), "TIMEOUT");
                }
                Err(error) => assert!(matches!(
                    error,
                    passgo_transport::Error::Closed | passgo_transport::Error::Eof
                )),
            }
        }
        for target in &mut targets {
            assert!(matches!(target.read(&mut [0; 1]).await, Ok(0) | Err(_)));
        }
    })
    .await
    .unwrap();
    let opened = client
        .open_tcp(
            Target::new(address.ip().to_string(), address.port()).unwrap(),
            FlowOptions::tcp(),
        )
        .await
        .unwrap();
    drop(opened);
    drop(streams);
    drop(targets);
    fixture.server.shutdown().await;
}
