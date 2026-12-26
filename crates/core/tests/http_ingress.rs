#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::{client::Client, socks};
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

async fn ingress(
    client: Arc<Client>,
) -> (
    std::net::SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<passgo_core::Result<()>>,
) {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(socks::serve(socket, client, cancel.clone()));
    (address, cancel, task)
}
async fn headers(socket: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        bytes.push(socket.read_u8().await.unwrap());
        if bytes.ends_with(b"\r\n\r\n") {
            return bytes;
        }
        assert!(bytes.len() < 32768);
    }
}
#[tokio::test]
async fn completed_http_bodies_drain_protocol_shutdown_without_server_failures() {
    for carrier in [Carrier::H2, Carrier::H3] {
        for protocol in Protocol::ALL {
            let f = support::Fixture::new(false).await;
            let mut events = f.server.server.subscribe_event_log();
            let client = f.client(protocol, carrier);
            let (proxy, cancel, task) = ingress(client.clone()).await;
            let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = target.local_addr().unwrap();
            let peer = tokio::spawn(async move {
                let (mut socket, _) = target.accept().await.unwrap();
                headers(&mut socket).await;
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nhello",
                    )
                    .await
                    .unwrap();
                let mut tail = Vec::new();
                socket.read_to_end(&mut tail).await.unwrap();
                assert!(tail.is_empty());
                socket.shutdown().await.unwrap();
            });
            let mut app = TcpStream::connect(proxy).await.unwrap();
            app.write_all(
                format!(
                    "GET http://{address}/ HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let mut body = Vec::new();
            tokio::time::timeout(Duration::from_secs(3), app.read_to_end(&mut body))
                .await
                .unwrap()
                .unwrap();
            assert!(body.ends_with(b"hello"));
            peer.await.unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while client.snapshot().flows_total != 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let event = tokio::time::timeout(Duration::from_millis(150), events.recv()).await;
            assert!(
                event.is_err(),
                "{protocol:?}/{carrier:?}: unexpected server failure"
            );
            cancel.cancel();
            task.await.unwrap().unwrap();
            f.server.shutdown().await;
        }
    }
}

#[tokio::test]
async fn http_upload_progress_outlives_the_response_header_idle_limit() {
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let (proxy, cancel, task) = ingress(f.client(Protocol::Quota, Carrier::H2)).await;
    tokio::time::timeout(Duration::from_secs(45), async {
        let peer = tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            headers(&mut socket).await;
            let mut body = [0; 33];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(&body, &[b'x'; 33]);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let mut app = TcpStream::connect(proxy).await.unwrap();
        app.write_all(format!("POST http://{address}/ HTTP/1.1\r\nHost: {address}\r\nContent-Length: 33\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        for index in 0..33 {
            if index != 0 { tokio::time::sleep(Duration::from_secs(1)).await; }
            app.write_all(b"x").await.unwrap();
        }
        assert!(headers(&mut app).await.starts_with(b"HTTP/1.1 200"));
        peer.await.unwrap();
    }).await.unwrap();
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}
#[tokio::test]
async fn connect_waits_for_open_and_preserves_early_bytes_and_half_close() {
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let (proxy, cancel, task) = ingress(f.client(Protocol::Anchor, Carrier::H2)).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut app = TcpStream::connect(proxy).await.unwrap();
        app.write_all(
            format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\nearly").as_bytes(),
        )
        .await
        .unwrap();
        assert!(headers(&mut app).await.starts_with(b"HTTP/1.1 200"));
        let (mut peer, _) = target.accept().await.unwrap();
        app.shutdown().await.unwrap();
        let mut incoming = Vec::new();
        peer.read_to_end(&mut incoming).await.unwrap();
        assert_eq!(incoming, b"early");
        peer.write_all(b"after-fin").await.unwrap();
        peer.shutdown().await.unwrap();
        incoming.clear();
        app.read_to_end(&mut incoming).await.unwrap();
        assert_eq!(incoming, b"after-fin");
    })
    .await
    .unwrap();
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}
#[tokio::test]
async fn http_forwarding_streams_body_and_removes_proxy_credentials_and_hop_headers() {
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let (proxy, cancel, task) = ingress(f.client(Protocol::Quota, Carrier::H3)).await;
    tokio::time::timeout(Duration::from_secs(10),async {
        let mut app=TcpStream::connect(proxy).await.unwrap();
        app.write_all(format!("POST http://{address}/sample?q=1 HTTP/1.1\r\nHost: wrong.invalid\r\nContent-Length: 5\r\nProxy-Authorization: secret\r\nConnection: close, x-private\r\nX-Private: strip\r\n\r\nhello").as_bytes()).await.unwrap();
        let (mut peer,_)=target.accept().await.unwrap();let head=String::from_utf8(headers(&mut peer).await).unwrap().to_lowercase();
        assert!(head.starts_with("post /sample?q=1 http/1.1"));assert!(head.contains(&format!("host: {address}")));assert!(!head.contains("secret"));assert!(!head.contains("x-private"));
        let mut body=[0;5];peer.read_exact(&mut body).await.unwrap();assert_eq!(&body,b"hello");
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld").await.unwrap();peer.shutdown().await.unwrap();
        assert!(headers(&mut app).await.starts_with(b"HTTP/1.1 200"));app.read_exact(&mut body).await.unwrap();assert_eq!(&body,b"world");
    }).await.unwrap();
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}
#[tokio::test]
async fn invalid_or_denied_http_never_opens_a_target_socket() {
    let f = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.rules = vec![toml::from_str("name='deny'\naction='reject'").unwrap()];
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let (proxy, cancel, task) = ingress(client).await;
    for (request, code) in [
        (
            format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n"),
            403,
        ),
        (
            "GET /relative HTTP/1.1\r\nHost: example.invalid\r\n\r\n".into(),
            400,
        ),
        (
            format!("CONNECT http://{address}/path HTTP/1.1\r\nHost: {address}\r\n\r\n"),
            400,
        ),
        (
            "GET http://127.0.0.1:99999/ HTTP/1.1\r\nHost: localhost\r\n\r\n".into(),
            400,
        ),
    ] {
        let mut app = TcpStream::connect(proxy).await.unwrap();
        app.write_all(request.as_bytes()).await.unwrap();
        let head = tokio::time::timeout(Duration::from_secs(3), headers(&mut app))
            .await
            .unwrap();
        assert!(
            head.starts_with(format!("HTTP/1.1 {code}").as_bytes()),
            "request={request:?}, response={:?}",
            String::from_utf8_lossy(&head)
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), target.accept())
            .await
            .is_err()
    );
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}

#[tokio::test]
async fn stopped_core_cancels_upgraded_http_and_releases_target() {
    let f = support::Fixture::new(false).await;
    let token = f.token.clone();
    let client = Client::with_credentials(
        f.config(Protocol::Quota, Carrier::H2),
        Arc::new(move |_| Some(token.clone())),
    )
    .unwrap();
    let (proxy, cancel, task) = ingress(client.clone()).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let mut app = TcpStream::connect(proxy).await.unwrap();
    app.write_all(format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let (mut peer, _) = target.accept().await.unwrap();
    assert!(headers(&mut app).await.starts_with(b"HTTP/1.1 200"));
    let state = client.snapshot();
    assert!(
        client
            .command(passgo_control::Command::Stop {
                expected_instance: state.instance,
                expected_generation: state.generation
            })
            .await
            .error
            .is_none()
    );
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), peer.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), app.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    cancel.cancel();
    task.await.unwrap().unwrap();
    f.server.shutdown().await;
}
