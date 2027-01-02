#![allow(clippy::unwrap_used)]
mod support;
use passgo_control::Command;
use passgo_core::{
    client::{Client, FlowOptions},
    config::{NodeGroup, Strategy, document},
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
const YAML: &str = r#"
listen: [127.0.0.1:0]
proxies:
  - name: VPS-A
    host: 127.0.0.1
    port: 443
    server-name: localhost
    token-env: TOKEN_A
  - name: VPS-B
    host: 127.0.0.1
    port: 8443
    server-name: localhost
    token-env: TOKEN_B
proxy-groups:
  - name: 日常主备
    type: fallback
    proxies: [VPS-A, VPS-B]
  - name: 固定出口
    type: select
    proxies: [VPS-A, VPS-B]
    selected: VPS-B
rules:
  - DOMAIN,example.com,DIRECT
  - RULE-SET,sites:icloud,DIRECT
  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve
  - DST-PORT,8000-9000,固定出口
  - MATCH,日常主备
"#;
#[test]
fn readable_rules_are_exact_and_roundtrip_without_losing_groups() {
    let mut config = document::decode(YAML.as_bytes()).unwrap();
    config.routing.load(std::path::Path::new(".")).unwrap();
    config.routing.prepare_rules(&config.rules).unwrap();
    config.validate().unwrap();
    let a = Target::new("example.com", 443).unwrap();
    let sub = Target::new("sub.example.com", 443).unwrap();
    assert!(config.rules[0].matches(&a));
    assert!(!config.rules[0].matches(&sub));
    let output = document::encode(&config).unwrap();
    assert!(output.contains("type: select"));
    assert!(output.starts_with("listen:"));
    assert!(output.contains("proxies:\n- name: VPS-A\n  host:"));
    assert!(output.find("\nproxy-groups:").unwrap() < output.find("\nrules:").unwrap());
    let nodes = document::encode_nodes(&config.nodes).unwrap();
    assert!(nodes.starts_with("proxies:\n- name:"));
    assert!(!nodes.contains(": null"));
    assert!(document::nodes(nodes.as_bytes()).unwrap() == config.nodes);
    assert!(output.contains("RULE-SET,sites:icloud,DIRECT"));
    let restored = document::decode(output.as_bytes()).unwrap();
    assert_eq!(restored.proxy_groups[1].selected.as_deref(), Some("VPS-B"));
    assert_eq!(
        serde_json::to_value(&config.rules).unwrap(),
        serde_json::to_value(&restored.rules).unwrap()
    );
}
#[test]
fn export_omits_nested_defaults_and_keeps_explicit_limits_and_named_rules() {
    let mut config = document::decode(
        br#"
listen: ["127.0.0.1:1080"]
proxies: [{ name: example, host: 192.0.2.1, server-name: example.invalid, port: 443 }]
resources: { pending: 0 }
rules:
  - name: named
    action: direct
    match: { domain: [private.example] }
  - name: voice
    action: proxy
    requirements: { native-udp: true, udp-queue-ms: 90 }
  - IP-CIDR6,2001:db8::/32,DIRECT
dns:
  listen: 127.0.0.1:1053
  direct-resolver: 192.0.2.2:53
  proxy-resolver: 192.0.2.3:53
  fake-ip: true
"#,
    )
    .unwrap();
    let text = document::encode(&config).unwrap();
    assert!(text.contains("pending: 0") && text.contains("IP-CIDR6,2001:db8::/32,DIRECT"));
    assert_eq!(text.matches("requirements:").count(), 1);
    assert!(
        text.contains("name: named")
            && text.contains("native-udp: true")
            && text.contains("udp-queue-ms: 90")
    );
    for key in [
        "cache-capacity:",
        "fake-ip-range:",
        "resumable:",
        "udp-min-packet:",
        "token-env:",
        "port-strategy:",
    ] {
        assert!(!text.contains(key), "{key}");
    }
    let dns = config.dns.as_mut().unwrap();
    dns.fake_ip_range = "198.18.0.0/16".parse().unwrap();
    dns.cache_capacity = 12;
    for path in ["copy.yaml", "copy.toml"] {
        let copy = document::encode_for_path(std::path::Path::new(path), &config).unwrap();
        let back = document::decode(copy.as_bytes()).unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            serde_json::to_value(&back).unwrap()
        );
    }
}

#[test]
fn invalid_yaml_expansion_rules_and_groups_fail_before_runtime() {
    for text in [
        YAML.replace("type: fallback", "type: load-balance"),
        YAML.replace("[VPS-A, VPS-B]", "[VPS-A, VPS-A]"),
        YAML.replace("[VPS-A, VPS-B]", "[日常主备]"),
        YAML.replace("selected: VPS-B", "selected: missing"),
        YAML.replace(
            "DOMAIN,example.com,DIRECT",
            "DOMAIN,example.com,DIRECT,unknown",
        ),
        YAML.replace(
            "RULE-SET,sites:icloud,DIRECT",
            "RULE-SET,sites:icloud,DIRECT,no-resolve",
        ),
        YAML.replace("name: VPS-A", "name: DIRECT"),
        format!("{YAML}\nlisten: [127.0.0.1:1]"),
        format!("{YAML}\nnode-strategy: fallback\nnode_strategy: auto"),
        format!("a: {}0{}", "[".repeat(40), "]".repeat(40)),
        format!("a: [{}]", vec!["0"; 33000].join(",")),
    ] {
        assert!(
            document::decode(text.as_bytes())
                .and_then(|c| c.validate())
                .is_err()
        );
    }
    let mut old = document::decode(YAML.replace("sites:icloud", "site:icloud").as_bytes()).unwrap();
    old.routing.load(std::path::Path::new(".")).unwrap();
    assert!(old.routing.prepare_rules(&old.rules).is_err());
    assert!(
        document::decode(
            format!("x: &x [{}]\ny: [*x,*x,*x]", vec!["0"; 12000].join(",")).as_bytes()
        )
        .is_err()
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_vps_groups_are_isolated_selection_is_confirmed_and_existing_flows_survive() {
    let first = support::Fixture::new(false).await;
    let second = support::Fixture::new(false).await;
    let mut config = first.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].name = "A".into();
    let mut node = second.config(Protocol::Quota, Carrier::H2).nodes.remove(0);
    node.name = "B".into();
    node.token_env = "TOKEN_B".into();
    config.nodes.push(node);
    config.proxy_groups = vec![NodeGroup {
        name: "fixed".into(),
        strategy: Strategy::Manual,
        proxies: vec!["A".into(), "B".into()],
        selected: Some("A".into()),
    }];
    config.rules = vec![toml::from_str("name='fixed'\naction='proxy'\nnode='fixed'").unwrap()];
    let (a, b) = (first.token.clone(), second.token.clone());
    let client = Client::with_credentials(
        config,
        Arc::new(move |key| {
            Some(if key == "TOKEN_B" {
                b.clone()
            } else {
                a.clone()
            })
        }),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let original = client
        .open_tcp(target.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let peer = listener.accept().await.unwrap();
    assert_eq!(client.snapshot().flows[0].node, "A");
    let snapshot = client.snapshot();
    let change = || Command::SelectGroup {
        expected_instance: snapshot.instance.clone(),
        expected_generation: snapshot.generation,
        group: "fixed".into(),
        member: "B".into(),
    };
    assert!(client.command(change()).await.error.is_none());
    assert_eq!(
        client.command(change()).await.error.as_deref(),
        Some("CONFLICT")
    );
    let next = client.open_tcp(target, FlowOptions::tcp()).await.unwrap();
    let second_peer = listener.accept().await.unwrap();
    let flows = client.snapshot().flows;
    assert_eq!(flows.len(), 2);
    assert!(flows.iter().any(|f| f.node == "A"));
    assert!(flows.iter().any(|f| f.node == "B"));
    assert!(
        tokio::time::timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err()
    );
    drop((original, next, peer, second_peer));
    first.server.shutdown().await;
    second.server.shutdown().await;
}

#[test]
fn toml_and_yaml_share_compilation_and_preserve_destination_format() {
    let yaml = document::decode(YAML.as_bytes()).unwrap();
    let text = document::encode_for_path(std::path::Path::new("profile.toml"), &yaml).unwrap();
    assert!(text.contains("[[proxy-groups]]"));
    assert!(text.contains("RULE-SET,sites:icloud,DIRECT"));
    let toml = document::decode(text.as_bytes()).unwrap();
    assert_eq!(
        serde_json::to_value(&yaml).unwrap(),
        serde_json::to_value(&toml).unwrap()
    );
    assert!(document::decode(b"listen: []\n---\nlisten: []").is_err());
    assert!(document::decode(b"listen: !secret []").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_group_retries_ports_on_one_vps_but_never_uses_a_healthy_neighbor() {
    let other = support::Fixture::new(false).await;
    let pinned = support::Fixture::new(false).await;
    let mut config = other.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].name = "A".into();
    config.nodes[0].token = Some(other.token.clone());
    let mut selected = pinned.config(Protocol::Quota, Carrier::H2).nodes.remove(0);
    selected.name = "B".into();
    selected.token = Some(pinned.token.clone());
    selected.ports.push(selected.port);
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    selected.port = unused.local_addr().unwrap().port();
    selected.port_strategy = passgo_core::config::PortStrategy::Ordered;
    config.nodes.push(selected);
    config.proxy_groups = vec![NodeGroup {
        name: "fixed".into(),
        strategy: Strategy::Manual,
        proxies: vec!["A".into(), "B".into()],
        selected: Some("B".into()),
    }];
    config.rules = vec![toml::from_str("name='sensitive'\naction='proxy'\nnode='fixed'").unwrap()];
    config.protocol_strategy = Strategy::Auto;
    config.protocols.push(Protocol::Anchor);
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    drop(unused);
    let connect = || Client::with_credentials(config.clone(), Arc::new(|_| None)).unwrap();
    let client = connect();
    let flow = client
        .open_tcp(destination.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let peer = target.accept().await.unwrap();
    assert_eq!(client.snapshot().flows[0].node, "B");
    drop((peer, flow, client));
    pinned.server.shutdown().await;
    let client = connect();
    assert!(
        client
            .open_tcp(destination.clone(), FlowOptions::tcp())
            .await
            .is_err()
    );
    assert!(
        client
            .open_udp(destination, FlowOptions::udp(false))
            .await
            .is_err()
    );
    assert!(client.snapshot().flows.is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
    other.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_fallback_recovers_preopen_failure_but_never_replays_denial() {
    let first = support::Fixture::new(false).await;
    let second = support::Fixture::new(false).await;
    let mut config = first.config(Protocol::Quota, Carrier::H2);
    config.nodes[0].name = "A".into();
    let mut b = second.config(Protocol::Quota, Carrier::H2).nodes.remove(0);
    b.name = "B".into();
    b.token_env = "TOKEN_B".into();
    config.nodes.push(b);
    config.rules = vec![toml::from_str("name='pin'\naction='proxy'\nnode='B'").unwrap()];
    let a_token = first.token.clone();
    let b_token = second.token.clone();
    let credentials: passgo_core::client::TokenProvider = Arc::new(move |key| {
        Some(if key == "TOKEN_B" {
            b_token.clone()
        } else {
            a_token.clone()
        })
    });
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = Target::new("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    config.proxy_groups = vec![NodeGroup {
        name: "daily".into(),
        strategy: Strategy::Fallback,
        proxies: vec!["A".into(), "B".into()],
        selected: None,
    }];
    config.rules[0].node = Some("daily".into());
    first.server.shutdown().await;
    // A fails before any OPEN, so B is eligible.
    let client = Client::with_credentials(config.clone(), credentials.clone()).unwrap();
    let flow = client
        .open_tcp(destination.clone(), FlowOptions::tcp())
        .await
        .unwrap();
    let peer = target.accept().await.unwrap();
    assert_eq!(client.snapshot().flows[0].node, "B");
    drop((flow, peer, client));
    let mut server = first.server_config;
    server.egress.deny = vec!["127.0.0.1/32".parse().unwrap()];
    let denied = passgo_core::server::Server::start(server).await.unwrap();
    config.nodes[0].port = denied.addresses[0].port();
    let client = Client::with_credentials(config, credentials).unwrap();
    assert!(matches!(
        client.open_tcp(destination, FlowOptions::tcp()).await,
        Err(passgo_core::Error::Protocol(passgo_protocol::Error::Denied))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), target.accept())
            .await
            .is_err()
    );
    denied.shutdown().await;
    second.server.shutdown().await;
}
