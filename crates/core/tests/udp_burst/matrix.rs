//! Run the same pause / drain / resume experiment on all UDP delivery paths.
use super::support::Fixture;
use bytes::Bytes;
use passgo_core::client::{Client, FlowOptions, IngressDrop};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{
    net::UdpSocket,
    time::{sleep, timeout},
};

fn client(fixture: &Fixture, budget: usize, via: Option<(Protocol, Carrier)>) -> Arc<Client> {
    let (protocol, carrier) = via.unwrap_or((Protocol::Anchor, Carrier::H2));
    let mut config = fixture.config(protocol, carrier);
    if via.is_none() {
        config.rules = vec![toml::from_str("name='direct'\naction='direct'").unwrap()];
    }
    config.resources.buffer_bytes = budget;
    let token = fixture.token.clone();
    Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap()
}

async fn ingress(client: &Client, budget: usize, max: usize, size: Option<usize>) {
    let mut table = client.udp_associations(max);
    let mut inbox = None;
    let sizes = |i: usize| size.unwrap_or([0, 1, 32, 1200][i % 4]);
    let mut accepted = 0;
    for n in 0..128 {
        let len = sizes(n);
        match table.dispatch(
            0,
            len,
            || Bytes::from(vec![n as u8; len]),
            |_, rx| inbox = Some(rx),
        ) {
            Ok(()) => accepted += 1,
            Err(IngressDrop::QueueFull) => (),
            Err(_) => panic!("unexpected ingress rejection"),
        }
    }
    assert_eq!(accepted, 128);
    let charged = client.buffer_usage();
    let mut inbox = inbox.unwrap();
    for i in 0..accepted {
        assert_eq!(inbox.recv().await.unwrap(), vec![i as u8; sizes(i)]);
    }
    let idle = client.buffer_usage();
    assert!(charged >= idle + 128 * 128);
    for n in 0..1024 {
        let len = sizes(n);
        assert!(
            table
                .dispatch(
                    0,
                    len,
                    || Bytes::from(vec![n as u8; len]),
                    |_, _| panic!("reopened")
                )
                .is_ok()
        );
        assert_eq!(inbox.recv().await.unwrap(), vec![n as u8; len]);
    }
    assert_eq!(client.buffer_usage(), idle);
    drop(inbox);
    assert_eq!(client.buffer_usage(), 0);
    println!(
        "{}",
        json!({"path":"ingress", "configured_budget_B":budget, "max_payload_B":max,
        "packet_type":size.map_or_else(||"mixed".to_owned(),|s|s.to_string()),
        "offered_while_paused":128,"accepted_or_read":accepted,"queue_full":128-accepted,
        "after_resume_passed":1024, "pool_charged_B":charged, "idle_pool_charge_B":idle,
        "pool_capacity_B":client.snapshot().resources.flow_buffer_limit})
    );
}

async fn replies(fixture: &Fixture, budget: usize, via: Option<(Protocol, Carrier)>) {
    let client = client(fixture, budget, via);
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let native = via.is_some_and(|(_, c)| c == Carrier::H3);
    let mut flow = client
        .open_udp(
            Target::new("127.0.0.1", peer.local_addr().unwrap().port()).unwrap(),
            FlowOptions::udp(native),
        )
        .await
        .unwrap();
    flow.send(Bytes::from_static(b"seed")).await.unwrap();
    let (_, addr) = peer.recv_from(&mut [0; 8]).await.unwrap();
    for n in 0..32 {
        peer.send_to(&[n], addr).await.unwrap();
        sleep(Duration::from_millis(3)).await;
    }
    sleep(Duration::from_millis(if via.is_none() { 40 } else { 100 })).await;
    let paused = client.snapshot();
    let flow_view = paused
        .flows
        .iter()
        .find(|f| f.id == flow.flow_id())
        .unwrap();
    let udp = flow_view.udp.as_ref().unwrap();
    let d = flow_view.datagrams.as_ref();
    assert_eq!(d.is_some(), native);
    assert_eq!(udp.dropped, 0);
    assert_eq!(paused.resources.udp_ingress.packets, 0);
    assert_eq!(d.map(|x| x.queue_dropped).unwrap_or_default(), 0);
    let mut seen = [false; 32];
    for _ in 0..32 {
        let packet = flow.recv().await.unwrap();
        assert_eq!(packet.len(), 1);
        assert!(!std::mem::replace(&mut seen[packet[0] as usize], true));
    }
    let idle = client.buffer_usage();
    for n in 32..64 {
        peer.send_to(&[n], addr).await.unwrap();
        assert_eq!(flow.recv().await.unwrap().as_ref(), &[n]);
    }
    // A receiver on another worker can finish before the sender publishes its
    // accepted-packet counter. Keep all payload assertions above and wait for
    // the independent observation within the existing outer case deadline.
    let resumed = loop {
        let snapshot = client.snapshot();
        let udp = snapshot
            .flows
            .iter()
            .find(|f| f.id == flow.flow_id())
            .unwrap()
            .udp
            .as_ref()
            .unwrap();
        if udp.received >= 64 || udp.dropped != 0 {
            break snapshot;
        }
        tokio::task::yield_now().await;
    };
    let current = resumed
        .flows
        .iter()
        .find(|f| f.id == flow.flow_id())
        .unwrap()
        .udp
        .as_ref()
        .unwrap();
    assert_eq!(
        (current.received, current.reply_queue_bytes, current.dropped),
        (64, 0, 0)
    );
    println!(
        "{}",
        json!({"path":if via.is_some() {"proxy"} else {"direct"}, "configured_budget_B":budget,
        "protocol":via.map(|(p,_)|format!("{p:?}")), "delivery":via.map(|(_,c)|format!("{c:?}")),
        "packet_type":"1", "offered_while_paused":32,"accepted_or_read":seen.iter().filter(|v|**v).count(),
        "app_dropped":udp.dropped, "transport_queue_dropped":d.map(|d|d.queue_dropped),
        "transport_rx_records":d.map(|d|d.received), "ingress_drops_observed":paused.resources.udp_ingress.packets,
        "after_resume_passed":32, "pool_charged_B":paused.resources.flow_buffer_used,
        "idle_pool_charge_B":idle, "pool_capacity_B":paused.resources.flow_buffer_limit,
        "reply_peak_B":current.reply_peak_bytes, "reply_at_pause_B":udp.reply_queue_bytes,
        "received_at_pause":udp.received})
    );
    flow.close().await;
    assert!(client.snapshot().flows.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_queues_drain_and_resume_across_budgets() {
    for budget in [4 << 20, 64 << 20, 0] {
        let fixture = Fixture::configured(false, |c| c.resources.buffer_bytes = budget).await;
        let local = client(&fixture, budget, None);
        for max in [1472, 16000] {
            for size in [Some(0), Some(1), Some(32), Some(1200), None] {
                timeout(Duration::from_secs(5), ingress(&local, budget, max, size))
                    .await
                    .unwrap();
            }
        }
        for via in std::iter::once(None).chain(
            [Carrier::H2, Carrier::H3]
                .into_iter()
                .flat_map(|c| Protocol::ALL.into_iter().map(move |p| Some((p, c)))),
        ) {
            timeout(Duration::from_secs(10), replies(&fixture, budget, via))
                .await
                .unwrap_or_else(|_| panic!("UDP loopback timed out: {via:?}, pool={budget}"));
        }
        fixture.server.shutdown().await;
    }
}
