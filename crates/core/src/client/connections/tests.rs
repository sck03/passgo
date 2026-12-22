#![allow(clippy::unwrap_used)]
use super::*;
use crate::{budget::Budget, session::udp::UdpState};
use passgo_transport::{Gateway, Identity};
use tokio::sync::mpsc;

#[tokio::test]
async fn native_response_before_open_ok_is_quarantined_until_control_validation() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = passgo_transport::tls::server(
        pem.as_bytes(),
        cert.signing_key.serialize_pem().as_bytes(),
        b"h3",
    )
    .unwrap();
    let (_, endpoint, address) =
        passgo_transport::server_listeners("127.0.0.1:0".parse().unwrap(), tls).unwrap();
    let (incoming, mut requests) = mpsc::channel(1);
    let stop = CancellationToken::new();
    let serving = tokio::spawn(passgo_transport::serve_h3(
        endpoint,
        Gateway {
            download: None,
            authenticate: Arc::new(|token| {
                (token == "ab".repeat(32)).then(|| Identity {
                    id: "test".into(),
                    cancel: CancellationToken::new(),
                })
            }),
            capabilities: Arc::new(|_| bytes::Bytes::new()),
            incoming,
            path: "/passgo".into(),
        },
        stop.clone(),
    ));
    struct Abort(tokio::task::JoinHandle<passgo_transport::Result<()>>);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _server = Abort(serving);
    let connection =
        ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H3)
            .await
            .unwrap();
    let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='localhost'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").unwrap();
    let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    for (protocol, denied) in Protocol::ALL
        .into_iter()
        .flat_map(|p| [(p, false), (p, true)])
    {
        let stream = connection
            .open("localhost", "/passgo", &"ab".repeat(32), protocol)
            .await
            .unwrap();
        let client = client.clone();
        let opening = tokio::spawn(async move {
            client
                .negotiate(
                    stream,
                    protocol,
                    &Target::new("localhost", 1).unwrap(),
                    &FlowOptions::udp(true),
                )
                .await
        });
        let mut remote = requests.recv().await.unwrap().stream;
        let request = remote.recv().await.unwrap();
        let (_, mut negotiated) = session::negotiate(&request.frame, &remote).unwrap();
        if protocol == Protocol::Anchor {
            negotiated.lease = Some([7; 32]);
        }
        let remote = Link {
            stream: remote,
            n: negotiated,
            budget: Budget::new(100_000_000),
            budget_wait_micros: Default::default(),
        };
        let payload = bytes::Bytes::from_static(b"response overtakes reliable OPEN_OK");
        UdpState::new(&remote)
            .send(payload.clone(), &remote)
            .await
            .unwrap();
        // QUIC datagrams and reliable stream data have independent ordering.
        // Delay only the control reply; the peer must retain, not deliver, data.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !opening.is_finished(),
            "native payload is not a control reply"
        );
        if denied {
            remote
                .send(&Frame::failure(protocol, Reject::Denied))
                .await
                .unwrap();
            assert!(matches!(
                opening.await.unwrap(),
                Err(crate::Error::Protocol(Reject::Denied))
            ));
            continue;
        }
        remote.send(&session::ok_frame(&remote.n)).await.unwrap();
        let mut link = opening.await.unwrap().unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), link.stream.recv())
            .await
            .expect("early native response must survive control negotiation")
            .unwrap();
        assert!(event.native);
        let data = UdpState::new(&link).receive(event, &link).await.unwrap();
        assert_eq!(data, vec![payload]);
    }
    stop.cancel();
}
