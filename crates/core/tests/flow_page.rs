#![allow(clippy::unwrap_used)]
mod support;

use passgo_control::{Command, FLOW_ENDPOINT_PAGE_SIZE, Response};
use passgo_core::client::FlowOptions;
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::net::TcpListener;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn endpoint_pages_are_bounded_and_do_not_rebuild_or_replace_configuration() {
    let fixture = support::Fixture::new(false).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let client = fixture.client(Protocol::Anchor, Carrier::H2);
    let mut tunnels = Vec::new();
    let mut peers = Vec::new();
    for _ in 0..FLOW_ENDPOINT_PAGE_SIZE + 1 {
        tunnels.push(
            client
                .open_tcp(
                    Target::new(address.ip().to_string(), address.port()).unwrap(),
                    FlowOptions::tcp(),
                )
                .await
                .unwrap(),
        );
        peers.push(target.accept().await.unwrap().0);
    }
    let mut snapshot = client.snapshot();
    let nodes = snapshot.nodes.clone();
    let policy = snapshot.selection_policy.clone();
    let first = Command::FlowPage {
        expected_instance: snapshot.instance.clone(),
        expected_generation: snapshot.generation,
        after: None,
    };
    let response = client.command(first.clone()).await;
    response.validate_for(&first).unwrap();
    assert!(response.snapshot.is_none());
    let encoded = serde_json::to_string(&response).unwrap();
    assert!(!encoded.contains("protocol_catalog"));
    assert!(!encoded.contains("routing_profile"));
    assert!(!encoded.contains(&fixture.token));
    assert!(
        encoded.len()
            < serde_json::to_vec(&Response::ok(snapshot.clone()))
                .unwrap()
                .len()
    );
    let page = response.flow_page.unwrap();
    assert_eq!(page.flows.len(), FLOW_ENDPOINT_PAGE_SIZE);
    assert!(page.flows.iter().all(|flow| flow.endpoints.is_some()));
    let after = page.next.unwrap();
    assert!(page.apply_to(&mut snapshot));
    assert_eq!(snapshot.nodes, nodes);
    assert_eq!(snapshot.selection_policy, policy);
    let next = Command::FlowPage {
        expected_instance: snapshot.instance.clone(),
        expected_generation: snapshot.generation,
        after: Some(after),
    };
    let response = client.command(next.clone()).await;
    response.validate_for(&next).unwrap();
    let page = response.flow_page.unwrap();
    assert_eq!(page.flows.len(), 1);
    assert!(page.next.is_none());
    assert_eq!(page.health.active_flows, FLOW_ENDPOINT_PAGE_SIZE + 1);
    assert!(page.apply_to(&mut snapshot));
    assert_eq!(snapshot.flows_after, Some(after));
    let rejected = client
        .command(Command::FlowPage {
            expected_instance: snapshot.instance.clone(),
            expected_generation: snapshot.generation + 1,
            after: None,
        })
        .await;
    assert_eq!(rejected.error.as_deref(), Some("CONFLICT"));
    assert!(rejected.flow_page.is_none());
    drop(tunnels);
    drop(peers);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !client.snapshot().flows.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fixture.server.shutdown().await;
}
