use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn transfer(sender: &quinn::Connection, receiver: &quinn::Connection, payload: &[u8]) {
    let sending = async {
        let mut stream = sender.open_uni().await.unwrap();
        stream.write_all(payload).await.unwrap();
        stream.finish().unwrap();
        assert_eq!(stream.stopped().await.unwrap(), None);
    };
    let receiving = async {
        let mut stream = receiver.accept_uni().await.unwrap();
        assert_eq!(stream.read_to_end(payload.len()).await.unwrap(), payload);
    };
    tokio::join!(sending, receiving);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bbr_recovers_from_a_path_mtu_black_hole_without_losing_stream_bytes() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let parameters = Parameters::new(32 * 1024, Congestion::Bbr);
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pem = cert.cert.pem();
        let server_tls = crate::tls::server(
            pem.as_bytes(),
            cert.signing_key.serialize_pem().as_bytes(),
            b"h3",
        )
        .unwrap();
        let server = endpoint_configured(
            crate::socket::udp_socket("127.0.0.1:0".parse().unwrap()).unwrap(),
            server_tls,
            parameters,
        )
        .unwrap();
        let server_address = server.local_addr().unwrap();
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_address = socket.local_addr().unwrap();
        let max_payload = Arc::new(AtomicUsize::new(usize::MAX));
        let dropped = Arc::new(AtomicUsize::new(0));
        let limit = max_payload.clone();
        let losses = dropped.clone();
        let relaying = tokio::spawn(async move {
            let mut client = None;
            // One maximum-size UDP datagram, independent of stream credit.
            let mut buffer = vec![0; u16::MAX as usize];
            loop {
                let (size, source) = socket.recv_from(&mut buffer).await.unwrap();
                let destination = if source == server_address {
                    client.expect("client sends the first handshake datagram")
                } else {
                    if let Some(expected) = client {
                        assert_eq!(source, expected);
                    } else {
                        client = Some(source);
                    }
                    server_address
                };
                // Silently drop large UDP payloads; no ICMP or host route changes.
                if size > limit.load(Ordering::SeqCst) {
                    losses.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                assert_eq!(
                    socket.send_to(&buffer[..size], destination).await.unwrap(),
                    size
                );
            }
        });
        let relay_task = channel::Tasks(vec![relaying.abort_handle()]);

        let tls = crate::tls::client(Some(pem.as_bytes()), b"h3").unwrap();
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from((*tls).clone()).unwrap();
        let mut config = quinn::ClientConfig::new(Arc::new(crypto));
        // Exercise the production H3 transport policy on both QUIC endpoints.
        config.transport_config(build_transport(parameters));
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let connecting = client
            .connect_with(config, relay_address, "localhost")
            .unwrap();
        let accepting = async { server.accept().await.unwrap().await.unwrap() };
        let (client_connection, server_connection) = tokio::join!(connecting, accepting);
        let client_connection = client_connection.unwrap();

        let payload = (0..parameters.connection_window() as usize * 2 + 37)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let warmup = &payload[..parameters.window as usize * 2];
        transfer(&client_connection, &server_connection, warmup).await;
        transfer(&server_connection, &client_connection, warmup).await;
        tokio::time::timeout(Duration::from_secs(4), async {
            while client_connection.stats().path.current_mtu != 1452
                || server_connection.stats().path.current_mtu != 1452
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("default MTU discovery did not reach its upper bound");
        for connection in [&client_connection, &server_connection] {
            assert!(connection.stats().path.sent_plpmtud_probes > 0);
            assert_eq!(connection.stats().path.black_holes_detected, 0);
        }

        // A changed path drops oversized application packets. Only the data
        // below drives recovery; no keep-alives or artificial pings are added.
        max_payload.store(1280, Ordering::SeqCst);
        transfer(&client_connection, &server_connection, &payload).await;
        transfer(&server_connection, &client_connection, &payload).await;
        assert!(dropped.load(Ordering::Relaxed) > 0);
        for connection in [&client_connection, &server_connection] {
            let path = connection.stats().path;
            assert!(path.black_holes_detected > 0, "{path:?}");
            assert_eq!(path.current_mtu, 1200, "{path:?}");
            assert!(connection.close_reason().is_none());
        }
        assert!(payload.len() > parameters.window as usize);
        assert!(payload.len() > parameters.connection_window() as usize);

        client.close(0u32.into(), b"done");
        server.close(0u32.into(), b"done");
        drop(relay_task);
        assert!(relaying.await.unwrap_err().is_cancelled());
    })
    .await
    .expect("BBR stream did not recover from the MTU black hole before the deadline");
}
