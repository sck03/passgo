#![allow(clippy::unwrap_used)]
use super::*;
use passgo_protocol::wire::{Frame, Value};

#[tokio::test]
async fn receive_credit_does_not_wait_for_the_application_record_queue() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, peer) = listener.accept().await.unwrap();
            let mut connection = h2::server::Builder::new()
                .initial_window_size(32)
                .handshake::<_, Bytes>(socket)
                .await
                .unwrap();
            let (request, mut response) = connection.accept().await.unwrap().unwrap();
            let send = response
                .send_response(http::Response::new(()), false)
                .unwrap();
            accepted
                .send(bridge(send, request.into_body(), peer))
                .ok()
                .unwrap();
            while connection.accept().await.is_some() {}
        });
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut requests, connection) = h2::client::handshake(socket).await.unwrap();
        let client = tokio::spawn(async move { connection.await.unwrap() });
        let _tasks = Tasks(vec![server.abort_handle(), client.abort_handle()]);
        let request = http::Request::builder()
            .uri("https://localhost/")
            .body(())
            .unwrap();
        let (response, mut send) = requests.send_request(request, false).unwrap();
        let _response = response.await.unwrap();
        let mut peer = receiver.await.unwrap();

        let record = Frame::new(Protocol::Quota, "GRANT", vec![Value::U(65536)])
            .record()
            .unwrap();
        let batch: Bytes = [record.as_ref(), record.as_ref()].concat().into();
        assert!(batch.len() > 16 && batch.len() <= 32);
        send.reserve_capacity(32);
        assert_eq!(
            poll_fn(|cx| send.poll_capacity(cx)).await.unwrap().unwrap(),
            32
        );
        send.send_data(batch, false).unwrap();

        // Two records in one DATA chunk fill the one-record application queue.
        // Returning transport credit must not wait for that queue to drain, or
        // a core awaiting an opposite-direction send can deadlock both peers.
        send.reserve_capacity(32);
        poll_fn(|cx| {
            if send.capacity() == 32 {
                return std::task::Poll::Ready(());
            }
            match send.poll_capacity(cx) {
                std::task::Poll::Ready(Some(Ok(32))) => std::task::Poll::Ready(()),
                std::task::Poll::Ready(Some(Ok(_))) => {
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
                std::task::Poll::Pending => std::task::Poll::Pending,
                other => panic!("unexpected capacity state: {other:?}"),
            }
        })
        .await;
        for _ in 0..2 {
            assert_eq!(
                peer.recv_control().await.unwrap().frame.record().unwrap(),
                record
            );
        }
        drop(peer);
    })
    .await
    .expect("H2 receive credit waited for the full application queue");
}

#[tokio::test]
async fn writer_uses_capacity_after_its_notification_was_consumed() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, peer) = listener.accept().await.unwrap();
            let mut connection = h2::server::Builder::new()
                .initial_window_size(4096)
                .handshake::<_, Bytes>(socket)
                .await
                .unwrap();
            let (request, mut response) = connection.accept().await.unwrap().unwrap();
            let send = response
                .send_response(http::Response::new(()), false)
                .unwrap();
            accepted
                .send(bridge(send, request.into_body(), peer))
                .ok()
                .unwrap();
            while connection.accept().await.is_some() {}
        });
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut requests, connection) = h2::client::handshake(socket).await.unwrap();
        let client = tokio::spawn(async move { connection.await.unwrap() });
        let request = http::Request::builder()
            .uri("https://localhost/")
            .body(())
            .unwrap();
        let (response, mut send) = requests.send_request(request, false).unwrap();
        let response = response.await.unwrap();
        let mut peer = receiver.await.unwrap();

        // poll_capacity reports changes, not whether existing capacity is usable.
        // Consume that notification without using the reservation; the bridge
        // must send shorter records without waiting for another WINDOW_UPDATE.
        send.reserve_capacity(4096);
        let capacity = poll_fn(|cx| send.poll_capacity(cx)).await.unwrap().unwrap();
        assert!(capacity >= 4096);
        assert!(poll_fn(|cx| std::task::Poll::Ready(send.poll_capacity(cx).is_pending())).await);
        let stream = bridge(send, response.into_body(), address);
        let records = [
            Frame::new(Protocol::Quota, "GRANT", vec![Value::U(65536)]),
            Frame::new(
                Protocol::Quota,
                "BYTES",
                vec![Value::U(0), Value::B(Bytes::from(vec![23; 8192]))],
            ),
            Frame::new(Protocol::Quota, "FIN", vec![Value::U(8192)]),
        ];
        for record in records {
            stream.send(&record).await.unwrap();
            let event = peer.recv_control().await.unwrap();
            assert_eq!(event.frame.record().unwrap(), record.record().unwrap());
        }
        stream.finish().await.unwrap();
        assert!(matches!(peer.recv_control().await, Err(Error::Eof)));
        drop(stream);
        drop(peer);
        client.abort();
        server.abort();
        let _ = client.await;
        let _ = server.await;
    })
    .await
    .expect("writer stalled despite an existing H2 capacity reservation");
}
