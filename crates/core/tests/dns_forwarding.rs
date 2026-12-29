#![allow(clippy::unwrap_used)]
mod support;
use bytes::Bytes;
use passgo_core::{
    client::Client,
    dns::{
        self, DnsConfig,
        rules::{AnswerMode, DnsRule, ResolverPath},
    },
    route::{Action, Rule},
};
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::{sync::Arc, time::Duration};
use tokio::net::UdpSocket;

fn query(host: &str, kind: u16) -> Bytes {
    let mut b = vec![0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in host.split('.') {
        b.push(part.len() as u8);
        b.extend_from_slice(part.as_bytes());
    }
    b.push(0);
    b.extend_from_slice(&kind.to_be_bytes());
    b.extend_from_slice(&[0, 1]);
    b.into()
}
fn configuration(
    f: &support::Fixture,
    resolver: std::net::SocketAddr,
) -> passgo_core::config::ClientConfig {
    let mut config = f.config(Protocol::Quota, Carrier::H2);
    config.rules = vec![Rule {
        condition: None,
        rule_set: None,
        requirements: Default::default(),
        name: "resolver-ip-direct".into(),
        domains: vec![],
        cidrs: vec!["127.0.0.0/8".parse().unwrap()],
        ports: vec![],
        action: Action::Direct,
        node: None,
        protocol: None,
    }];
    config.dns = Some(DnsConfig {
        listen: "127.0.0.1:5353".parse().unwrap(),
        direct_resolver: resolver,
        proxy_resolver: resolver,
        fake_ip: true,
        cache_capacity: 0,
        fake_ip_store: None,
        fake_ip_range: passgo_core::dns::FakeIp::IPV4_POOL,
        real_ip_domains: vec![],
        real_ip_suffixes: vec!["voice.example".into()],
        rules: vec![DnsRule {
            condition: None,
            query_type: vec![],
            domains: vec![],
            suffixes: vec!["voice.example".into()],
            answer: Some(AnswerMode::RealIp),
            resolver: ResolverPath::Proxy,
        }],
    });
    config
}
fn configured(f: &support::Fixture, resolver: std::net::SocketAddr) -> Arc<Client> {
    let token = f.token.clone();
    Client::with_credentials(
        configuration(f, resolver),
        Arc::new(move |_| Some(token.clone())),
    )
    .unwrap()
}

#[tokio::test]
async fn exhausted_fakeip_returns_servfail_without_upstream_and_keeps_existing_ids() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&f, sensor.local_addr().unwrap());
    for index in 0..32768 {
        client
            .fake_ip
            .allocate(&format!("n{index}.example"), false)
            .unwrap();
    }
    for tcp in [false, true] {
        let request = query("overflow.example", 1);
        let reply = dns::resolve_query(client.clone(), request.clone(), tcp)
            .await
            .unwrap();
        assert_eq!(&reply[..2], &request[..2]);
        assert_eq!(reply[3] & 15, 2);
        assert_eq!(&reply[6..12], &[0; 6]);
        assert_eq!(&reply[12..], &request[12..]);
    }
    let reply = dns::resolve_query(client.clone(), query("n0.example", 1), false)
        .await
        .unwrap();
    assert_eq!(reply[3] & 15, 0);
    let status = client.snapshot();
    let map = status.fake_ip.unwrap();
    assert_eq!(
        (map.used, map.capacity, map.state.as_str()),
        (Some(32768), 32768, "full")
    );
    assert!(status.events.iter().any(|e| e.reason == "DNS_CAPACITY"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), sensor.recv(&mut [0; 512]))
            .await
            .is_err()
    );
    assert!(
        dns::resolve_query(client, Bytes::from_static(b"bad"), false)
            .await
            .is_err()
    );
    f.server.shutdown().await;
}

#[tokio::test]
async fn category_and_record_type_conditions_reject_before_any_upstream_query() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = configuration(&f, sensor.local_addr().unwrap());
    config.dns.as_mut().unwrap().rules.insert(
        0,
        toml::from_str(
            r#"
query_type = ["AAAA"]
resolver = "reject"
[match]
all = [{ rule_set = ["sites:github"] }, { not = { domain_suffix = ["allowed.github.com"] } }]
"#,
        )
        .unwrap(),
    );
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let blocked = dns::resolve_query(client.clone(), query("github.com", 28), false)
        .await
        .unwrap();
    assert_eq!(blocked[3] & 15, 5);
    let allowed_a = dns::resolve_query(client.clone(), query("github.com", 1), false)
        .await
        .unwrap();
    assert_eq!(allowed_a[3] & 15, 0);
    assert_eq!(
        &allowed_a[allowed_a.len() - 4..allowed_a.len() - 2],
        &[198, 18]
    );
    let allowed_aaaa = dns::resolve_query(client, query("allowed.github.com", 28), false)
        .await
        .unwrap();
    assert_eq!(allowed_aaaa[3] & 15, 0);
    assert_eq!(
        &allowed_aaaa[allowed_aaaa.len() - 16..allowed_aaaa.len() - 14],
        &[0xfd, 0]
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sensor.recv(&mut [0; 4096]))
            .await
            .is_err()
    );
    f.server.shutdown().await;
}
#[tokio::test]
async fn real_ip_is_resolved_through_proxy_and_wrong_question_is_rejected() {
    let f = support::Fixture::new(false).await;
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&f, upstream.local_addr().unwrap());
    let fake = dns::resolve_query(client.clone(), query("web.example", 1), false)
        .await
        .unwrap();
    assert_eq!(&fake[fake.len() - 4..fake.len() - 2], &[198, 18]);
    let task = tokio::spawn(async move {
        for wrong in [false, true] {
            let mut b = [0; 4096];
            let (n, peer) = upstream.recv_from(&mut b).await.unwrap();
            assert_ne!(&b[..2], &[0x12, 0x34]);
            b[2] = 0x81;
            b[3] = 0x80;
            b[7] = 1;
            if wrong {
                b[13] = b'x';
            }
            let mut answer = b[..n].to_vec();
            answer.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 203, 0, 113, 7]);
            upstream.send_to(&answer, peer).await.unwrap();
        }
    });
    let real = dns::resolve_query(client.clone(), query("eu.voice.example", 1), false)
        .await
        .unwrap();
    assert_eq!(&real[..2], &[0x12, 0x34]);
    assert_eq!(&real[real.len() - 4..], &[203, 0, 113, 7]);
    let invalid = dns::resolve_query(client, query("eu.voice.example", 1), false)
        .await
        .unwrap();
    assert_eq!(invalid[3] & 15, 2);
    task.await.unwrap();
    f.server.shutdown().await;
}
#[tokio::test]
async fn denied_proxy_dns_never_falls_back_to_local_resolver() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&f, sensor.local_addr().unwrap());
    f.server
        .server
        .policy
        .reload(passgo_core::config::EgressConfig::default())
        .unwrap();
    let reply = dns::resolve_query(client, query("stun.voice.example", 1), false)
        .await
        .unwrap();
    assert_eq!(reply[3] & 15, 2);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sensor.recv(&mut [0; 4096]))
            .await
            .is_err()
    );
    f.server.shutdown().await;
}

#[tokio::test]
async fn stopped_dns_neither_allocates_fakeip_nor_sends_direct_queries() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&f, sensor.local_addr().unwrap());
    assert!(
        client
            .command(passgo_control::Command::Stop {
                expected_instance: client.snapshot().instance,
                expected_generation: 1
            })
            .await
            .error
            .is_none()
    );
    for name in ["printer.lan", "web.example"] {
        let reply = dns::resolve_query(client.clone(), query(name, 1), false)
            .await
            .unwrap();
        assert_eq!(reply[3] & 15, 2);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sensor.recv(&mut [0; 4096]))
            .await
            .is_err()
    );
    assert!(
        client
            .command(passgo_control::Command::Start {
                expected_instance: client.snapshot().instance,
                expected_generation: 2
            })
            .await
            .error
            .is_none()
    );
    let first = dns::resolve_query(client, query("first.example", 1), false)
        .await
        .unwrap();
    assert_eq!(&first[first.len() - 4..], &[198, 18, 0, 1]);
    f.server.shutdown().await;
}

#[tokio::test]
async fn network_change_cancels_pending_direct_dns_without_retry() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&f, sensor.local_addr().unwrap());
    let task = tokio::spawn(dns::resolve_query(
        client.clone(),
        query("printer.lan", 1),
        false,
    ));
    tokio::time::timeout(Duration::from_secs(2), sensor.recv(&mut [0; 4096]))
        .await
        .unwrap()
        .unwrap();
    let response = client
        .command(passgo_control::Command::NetworkChanged {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
        })
        .await;
    assert!(response.error.is_none());
    assert_eq!(client.snapshot().network_generation, 2);
    let answer = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(answer[3] & 15, 2);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sensor.recv(&mut [0; 4096]))
            .await
            .is_err()
    );
    f.server.shutdown().await;
}

async fn positive_reply(sensor: &UdpSocket, last: u8) -> (Vec<u8>, std::net::SocketAddr) {
    let mut b = [0; 4096];
    let (n, peer) = tokio::time::timeout(Duration::from_secs(2), sensor.recv_from(&mut b))
        .await
        .unwrap()
        .unwrap();
    b[2] = 0x81;
    b[3] = 0x80;
    b[7] = 1;
    let mut reply = b[..n].to_vec();
    reply.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, last]);
    (reply, peer)
}

#[tokio::test]
async fn late_answer_after_cache_clear_cannot_replace_a_fresh_answer() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = configuration(&f, sensor.local_addr().unwrap());
    config.dns.as_mut().unwrap().cache_capacity = 8;
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let lookup = || dns::resolve_query(client.clone(), query("printer.lan", 1), false);
    let delayed = tokio::spawn(lookup());
    let (old, old_peer) = positive_reply(&sensor, 4).await;
    let before = client.snapshot();
    let cleared = client
        .command(passgo_control::Command::ClearDnsCache {
            expected_instance: before.instance,
            expected_generation: before.generation,
        })
        .await;
    assert!(cleared.error.is_none());

    let fresh = tokio::spawn(lookup());
    let (new, new_peer) = positive_reply(&sensor, 5).await;
    sensor.send_to(&new, new_peer).await.unwrap();
    assert_eq!(fresh.await.unwrap().unwrap().last(), Some(&5));
    sensor.send_to(&old, old_peer).await.unwrap();
    assert_eq!(delayed.await.unwrap().unwrap().last(), Some(&4));

    let cached = tokio::time::timeout(Duration::from_secs(2), lookup())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cached.last(), Some(&5));
    f.server.shutdown().await;
}

#[tokio::test]
async fn positive_cache_tracks_network_and_paths_but_not_budget_edits() {
    let f = support::Fixture::new(false).await;
    let sensor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let template = configured(&f, sensor.local_addr().unwrap());
    let mut config = template.config();
    config.family = passgo_core::config::Family::Auto;
    config.dns.as_mut().unwrap().cache_capacity = 8;
    let token = f.token.clone();
    let client = Client::with_credentials(config, Arc::new(move |_| Some(token.clone()))).unwrap();
    let fake = client.fake_ip.allocate("cache.example", false).unwrap();
    let observed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = observed.clone();
    let echo = tokio::spawn(async move {
        for _ in 0..4 {
            let (reply, peer) = positive_reply(&sensor, 4).await;
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            sensor.send_to(&reply, peer).await.unwrap();
        }
    });
    for step in 0..6 {
        if step == 2 {
            assert!(
                client
                    .command(passgo_control::Command::NetworkChanged {
                        expected_instance: client.snapshot().instance,
                        expected_generation: 1
                    })
                    .await
                    .error
                    .is_none()
            );
        }
        if step == 3 {
            assert!(
                client
                    .command(passgo_control::Command::UploadLimit {
                        expected_instance: client.snapshot().instance,
                        expected_generation: 2,
                        bytes_per_second: 1000000
                    })
                    .await
                    .error
                    .is_none()
            );
        }
        if step == 4 {
            let before = client.snapshot();
            assert!(
                client
                    .command(passgo_control::Command::Family {
                        expected_instance: before.instance,
                        expected_generation: before.generation,
                        family: "ipv4-only".into(),
                    })
                    .await
                    .error
                    .is_none()
            );
        }
        if step == 5 {
            let before = client.snapshot();
            for (instance, generation, error) in [
                ("stale".into(), before.generation, "INSTANCE_CONFLICT"),
                (before.instance.clone(), 0, "CONFLICT"),
            ] {
                assert_eq!(
                    client
                        .command(passgo_control::Command::ClearDnsCache {
                            expected_instance: instance,
                            expected_generation: generation,
                        })
                        .await
                        .error
                        .as_deref(),
                    Some(error)
                );
            }
            dns::resolve_query(client.clone(), query("printer.lan", 1), false)
                .await
                .unwrap();
            assert_eq!(observed.load(std::sync::atomic::Ordering::Relaxed), 3);
            let cleared = client
                .command(passgo_control::Command::ClearDnsCache {
                    expected_instance: before.instance.clone(),
                    expected_generation: before.generation,
                })
                .await
                .snapshot
                .unwrap();
            assert_eq!(cleared.instance, before.instance);
            assert_eq!(cleared.generation, before.generation);
            assert_eq!(cleared.network_generation, before.network_generation);
            assert_eq!(
                client.fake_ip.reverse(fake).as_deref(),
                Some("cache.example")
            );
        }
        let mut q = query("printer.lan", 1).to_vec();
        q[0] = step;
        let answer = dns::resolve_query(client.clone(), q.into(), false)
            .await
            .unwrap();
        assert_eq!(answer[0], step);
        assert_eq!(&answer[answer.len() - 4..], &[1, 2, 3, 4]);
        assert_eq!(
            observed.load(std::sync::atomic::Ordering::Relaxed),
            [1, 1, 2, 2, 3, 4][step as usize]
        );
    }
    echo.await.unwrap();
    f.server.shutdown().await;
}
