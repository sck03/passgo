#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinSet,
};

#[tokio::test]
async fn cancelled_h2_stream_releases_its_anchor_lease_while_connection_remains_busy() {
    cancelled_anchor_lease(false).await;
}

#[tokio::test]
async fn cancelled_active_h2_stream_releases_its_anchor_lease() {
    cancelled_anchor_lease(true).await;
}

async fn cancelled_anchor_lease(active_forward: bool) {
    let fixture = support::Fixture::new(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let live = active.clone();
    let peer = tokio::spawn(async move {
        let mut sockets = JoinSet::new();
        loop {
            tokio::select! {
                socket = listener.accept() => {
                    let (mut socket, _) = socket.unwrap();
                    let live=live.clone();live.fetch_add(1,Ordering::SeqCst);
                    sockets.spawn(async move {
                        let mut data=[0;1024];
                        while let Ok(n) = socket.read(&mut data).await {
                            if n == 0 || socket.write_all(&data[..n]).await.is_err() { break; }
                        }
                        live.fetch_sub(1,Ordering::SeqCst);
                    });
                },
                Some(_) = sockets.join_next(), if !sockets.is_empty() => {},
            }
        }
    });
    let client = fixture.client(Protocol::Anchor, Carrier::H2);
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(
            client
                .open_tcp(target.clone(), FlowOptions::tcp())
                .await
                .unwrap(),
        );
    }
    let cancelled = client
        .open_tcp(target.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while active.load(Ordering::SeqCst) != 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    if active_forward {
        let (mut app, core) = tokio::io::duplex(1024);
        let task = tokio::spawn(cancelled.forward_io(Box::new(core)));
        app.write_all(&[7; 1024]).await.unwrap();
        let mut reply = [0; 1024];
        tokio::time::timeout(Duration::from_secs(2), app.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, [7; 1024]);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    } else {
        drop(cancelled);
    }
    let released = tokio::time::timeout(Duration::from_secs(18), async {
        while active.load(Ordering::SeqCst) != 3 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .is_ok();
    drop(held);
    fixture.server.shutdown().await;
    peer.abort();
    assert!(
        released,
        "cancelled H2 stream must reset even while sibling streams retain the connection"
    );
}
