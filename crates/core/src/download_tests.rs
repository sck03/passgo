#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn peer(replies: Vec<&'static [u8]>) -> (reqwest::Url, tokio::task::JoinHandle<usize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = reqwest::Url::parse(&format!(
        "http://{}/read-only",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let task = tokio::spawn(async move {
        let mut requests = 0;
        for reply in replies {
            let (mut io, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(io.read_u8().await.unwrap());
                assert!(header.len() < 8192);
            }
            assert!(header.starts_with(b"GET /read-only HTTP/1.1\r\n"));
            requests += 1;
            io.write_all(reply).await.unwrap();
            io.shutdown().await.unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), listener.accept())
                .await
                .is_err(),
            "terminal downloads must not issue another request"
        );
        requests
    });
    (url, task)
}
fn observation() -> (Observer, Arc<Mutex<Vec<Progress>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    (
        Arc::new(move |event| captured.lock().unwrap().push(event)),
        events,
    )
}
fn http() -> reqwest::Client {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn transient_get_and_truncated_body_restart_with_exact_progress() {
    let (url, task) = peer(vec![
        b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nab",
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfull",
    ])
    .await;
    let (observer, events) = observation();
    assert_eq!(
        get(
            &http(),
            url,
            4,
            Duration::from_secs(6),
            false,
            Some(observer),
            "sites"
        )
        .await
        .unwrap(),
        b"full"
    );
    assert_eq!(task.await.unwrap(), 3);
    let events = events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.stage, Stage::Retry))
            .count(),
        2
    );
    let final_event = events.last().unwrap();
    assert!(matches!(final_event.stage, Stage::Complete));
    assert_eq!(final_event.attempt, 3);
    assert_eq!(final_event.received, 4);
    assert_eq!(final_event.total, Some(4));
    assert!(
        events
            .iter()
            .all(|event| !event.log_record().contains("127.0.0.1"))
    );
}

#[tokio::test]
async fn refused_redirect_partial_and_oversize_are_terminal() {
    for reply in [
        &b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"[..],
        &b"HTTP/1.1 302 Redirect\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n"[..],
        &b"HTTP/1.1 206 Partial\r\nContent-Length: 0\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n"[..],
    ] {
        let (url, task) = peer(vec![reply]).await;
        assert!(
            get(
                &http(),
                url,
                4,
                Duration::from_secs(2),
                false,
                None,
                "sites"
            )
            .await
            .is_err()
        );
        assert_eq!(task.await.unwrap(), 1);
    }
}

#[tokio::test]
async fn retries_share_one_deadline_and_cancellation_stops_new_requests() {
    let reply = b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n";
    let (url, task) = peer(vec![reply]).await;
    assert!(
        get(
            &http(),
            url,
            4,
            Duration::from_millis(100),
            false,
            None,
            "sites"
        )
        .await
        .is_err()
    );
    assert_eq!(task.await.unwrap(), 1);

    let (url, task) = peer(vec![reply]).await;
    let (sender, mut events) = tokio::sync::mpsc::channel(16);
    let observer = Arc::new(move |event: Progress| {
        sender.try_send(event.stage).unwrap();
    });
    let download = tokio::spawn(async move {
        get(
            &http(),
            url,
            4,
            Duration::from_secs(10),
            false,
            Some(observer),
            "sites",
        )
        .await
    });
    while !matches!(events.recv().await.unwrap(), Stage::Retry) {}
    download.abort();
    assert_eq!(task.await.unwrap(), 1);
}
