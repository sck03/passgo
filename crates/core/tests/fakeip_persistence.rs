#![allow(clippy::unwrap_used)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use passgo_core::dns::FakeIp;
use scratch::Scratch;

fn profile(root: &std::path::Path, node: std::net::SocketAddr) -> std::path::PathBuf {
    let path = root.join("client.toml");
    std::fs::write(
        &path,
        format!(
            "listen=['127.0.0.1:1080']\n[[nodes]]\nname='test'\nhost='{}'\nport={}\nserver_name='localhost'\ntoken='{}'\n[dns]\nlisten='127.0.0.1:18553'\ndirect_resolver='127.0.0.1:15553'\nproxy_resolver='127.0.0.1:15553'\nfake_ip=true\nfake_ip_store='fakeip.db'\n",
            node.ip(), node.port(), "ab".repeat(32)
        ),
    )
    .unwrap();
    path
}

#[tokio::test]
async fn missing_synthetic_targets_fail_before_routing_allocation_or_node_io() {
    use passgo_core::client::{Client, FlowOptions};
    use passgo_protocol::{Error, Target};
    let dir = Scratch::new();
    let node = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let path = profile(dir.path(), node.local_addr().unwrap());
    let client = Client::from_file(&path).unwrap();
    let mut logged = client.subscribe_event_log();
    for host in ["198.18.0.1", "fd00:7061:7373::1"] {
        let tcp = client
            .open_tcp(Target::new(host, 443).unwrap(), FlowOptions::tcp())
            .await;
        assert!(matches!(tcp, Err(passgo_core::Error::Protocol(Error::Dns))));
        let udp = client
            .open_udp(Target::new(host, 443).unwrap(), FlowOptions::udp(false))
            .await;
        assert!(matches!(udp, Err(passgo_core::Error::Protocol(Error::Dns))));
        for _ in 0..2 {
            let event = logged.try_recv().unwrap();
            assert!(event.reason.starts_with("OPEN_FAKE_IP_MISSING "));
            assert!(event.reason.contains("stage=restore-target"));
            assert!(event.reason.contains("route=UNKNOWN"));
            assert!(!event.reason.contains(host));
        }
    }
    let snapshot = client.snapshot();
    assert!(snapshot.flows.is_empty());
    assert_eq!(snapshot.resources.flows_used, 0);
    assert_eq!(snapshot.resources.flow_buffer_used, 0);
    assert_eq!(snapshot.resources.connections_used, 0);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), node.accept())
            .await
            .is_err()
    );
}

#[test]
fn daemon_restart_preserves_both_address_families_and_never_reassigns_an_id() {
    use passgo_core::client::Client;
    let dir = Scratch::new();
    let path = profile(dir.path(), "127.0.0.1:443".parse().unwrap());
    let client = Client::from_file(&path).unwrap();
    let v4 = client.fake_ip.allocate("first.example", false).unwrap();
    let v6 = client.fake_ip.allocate("first.example", true).unwrap();
    drop(client);
    let client = Client::from_file(&path).unwrap();
    assert_eq!(client.fake_ip.reverse(v4).as_deref(), Some("first.example"));
    assert_eq!(client.fake_ip.reverse(v6).as_deref(), Some("first.example"));
    assert_ne!(
        client.fake_ip.allocate("second.example", false).unwrap(),
        v4
    );
    assert_eq!(client.fake_ip.allocate("first.example", false).unwrap(), v4);
    assert_eq!(client.fake_ip.allocate("first.example", true).unwrap(), v6);
}

#[test]
fn check_tun_subnets_against_active_fake_ip_ranges_before_opening_state() {
    use passgo_core::{Error, config::ClientConfig};
    let dir = Scratch::new();
    let path = profile(dir.path(), "127.0.0.1:443".parse().unwrap());
    let mut config = ClientConfig::load(&path).unwrap();
    config.tun = Some(
        toml::from_str(
            "name='passgo0'\nipv4='198.19.255.1/30'\nipv6='fdfe:dcba:9876::1/126'\nmtu=1500",
        )
        .unwrap(),
    );
    let conflict = |cfg: &ClientConfig, field: &str| {
        assert!(matches!(cfg.validate(), Err(Error::ConfigField { key, .. }) if key == field));
    };
    conflict(&config, "tun.ipv4");
    config.dns.as_mut().unwrap().fake_ip_range = "198.18.0.0/16".parse().unwrap();
    config.validate().unwrap();
    config.tun.as_mut().unwrap().ipv4 = "198.19.255.1/14".parse().unwrap();
    conflict(&config, "tun.ipv4");
    config.tun.as_mut().unwrap().ipv4 = "172.19.0.1/30".parse().unwrap();
    for v6 in ["fd00:7061:7373::1/126", "fd00:7061:7373::1/48"] {
        config.tun.as_mut().unwrap().ipv6 = Some(v6.parse().unwrap());
        conflict(&config, "tun.ipv6");
    }
    config.dns.as_mut().unwrap().fake_ip = false;
    conflict(&config, "tun.ipv6");
    config.dns.as_mut().unwrap().fake_ip_store = None;
    config.validate().unwrap();
    config
        .dns
        .as_mut()
        .unwrap()
        .rules
        .push(toml::from_str("domains=['portal.example']\nanswer='fake-ip'").unwrap());
    conflict(&config, "tun.ipv6");
    assert!(!dir.path().join("fakeip.db").exists());
}

#[test]
fn retained_journal_is_visible_to_preflight_when_default_answers_are_real() {
    use passgo_core::client::Client;
    let dir = Scratch::new();
    let path = profile(dir.path(), "127.0.0.1:443".parse().unwrap());
    let base = std::fs::read_to_string(&path)
        .unwrap()
        .replace("fake_ip=true", "fake_ip=false");
    std::fs::write(&path, format!("control='local-control'\n{base}")).unwrap();
    let client = Client::from_file(&path).unwrap();
    let owner = Client::check_file(&path).unwrap().unwrap();
    assert!(owner.confirmed_by(&client.snapshot()));
}

#[test]
fn preflight_is_read_only_and_only_trusts_the_matching_journal_owner() {
    use passgo_core::client::Client;
    let dir = Scratch::new();
    let path = profile(dir.path(), "127.0.0.1:443".parse().unwrap());
    let store = dir.path().join("state/fakeip.db");
    let base = std::fs::read_to_string(&path)
        .unwrap()
        .replace("fakeip.db", "state/fakeip.db");
    let config = format!("control='local-control'\n{base}");
    std::fs::write(&path, &config).unwrap();
    assert!(Client::check_file(&path).unwrap().is_none());
    assert!(!store.parent().unwrap().exists());
    let client = Client::from_file(&path).unwrap();
    let owner = Client::check_file(&path).unwrap().unwrap();
    let mut snapshot = client.snapshot();
    assert!(owner.confirmed_by(&snapshot));
    snapshot.fake_ip.as_mut().unwrap().state = "write_failed".into();
    assert!(!owner.confirmed_by(&snapshot));
    let other = dir.path().join("other.toml");
    std::fs::write(&other, &config).unwrap();
    assert!(
        !Client::check_file(&other)
            .unwrap()
            .unwrap()
            .confirmed_by(&client.snapshot())
    );
    std::fs::write(
        &path,
        config.replace(
            "fake_ip=true",
            "fake_ip=true\nfake_ip_range='198.18.20.0/24'",
        ),
    )
    .unwrap();
    assert!(
        !Client::check_file(&path)
            .unwrap()
            .unwrap()
            .confirmed_by(&client.snapshot())
    );
    std::fs::write(&path, &base).unwrap();
    assert!(Client::check_file(&path).is_err());
    drop(client);
    let original = std::fs::read(&store).unwrap();
    assert!(Client::check_file(&path).unwrap().is_none());
    assert_eq!(std::fs::read(&store).unwrap(), original);
    for contents in [
        "",
        "PGFAKE1 198.18.0.0/15\n1 ok.test\n",
        "PGFAKE1 198.18.0.0/15\n1 truncated",
        "PGFAKE1 198.18.20.0/24\n",
        "bad\n",
    ] {
        std::fs::write(&store, contents).unwrap();
        let valid = contents.is_empty() || contents.ends_with("ok.test\n");
        assert_eq!(Client::check_file(&path).is_ok(), valid);
        assert_eq!(std::fs::read_to_string(&store).unwrap(), contents);
    }
    std::fs::remove_file(&store).unwrap();
    std::fs::create_dir(&store).unwrap();
    assert!(Client::check_file(&path).is_err());
}

#[test]
fn cache_clear_observes_profile_revision_and_running_owner() {
    use sha2::{Digest, Sha256};
    let dir = Scratch::new();
    let root = dir.path();
    let profile = root.join("client.toml");
    let text = format!(
        "listen=['127.0.0.1:1080']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='{}'\n[dns]\nlisten='127.0.0.1:18553'\ndirect_resolver='127.0.0.1:15553'\nproxy_resolver='127.0.0.1:15553'\nfake_ip=true\nfake_ip_store='fakeip.db'\n",
        "ab".repeat(32)
    );
    std::fs::write(&profile, &text).unwrap();
    let revision = hex::encode(Sha256::digest(text.as_bytes()));
    let clear = |revision: String| {
        serde_json::from_slice::<serde_json::Value>(&passgo_core::config::editor::request(
            &profile,
            &serde_json::to_vec(&passgo_control::profile::Request {
                version: 1,
                action: passgo_control::profile::Action::ClearFakeIpCache { revision },
            })
            .unwrap(),
        ))
        .unwrap()
    };
    let client = passgo_core::client::Client::from_file(&profile).unwrap();
    assert!(clear(revision.clone())["error"].is_string());
    drop(client);
    let previous = std::fs::read(root.join("fakeip.db")).unwrap();
    assert!(clear("stale".into())["error"].is_string());
    assert_eq!(std::fs::read(root.join("fakeip.db")).unwrap(), previous);
    let result = clear(revision);
    assert_eq!(result["outcome"], "saved");
    assert_eq!(result["explanation"]["cleared"], true);
    assert_eq!(std::fs::metadata(root.join("fakeip.db")).unwrap().len(), 0);
}
#[test]
fn custom_ranges_are_bounded_and_cache_reset_requires_exclusive_ownership() {
    let dir = Scratch::new();
    let path = dir.path().join("fakeip.db");
    let range = "198.18.10.0/24".parse().unwrap();
    let map = FakeIp::persistent_with_range(32768, &path, range).unwrap();
    let ip = map.allocate("first.example", false).unwrap();
    assert_eq!(ip.to_string(), "198.18.10.1");
    assert_eq!(map.status().capacity, 254);
    assert_eq!(map.reverse(ip).as_deref(), Some("first.example"));
    assert!(map.reverse("198.18.0.1".parse().unwrap()).is_none());
    assert!(FakeIp::synthetic("198.18.0.1".parse().unwrap()));
    assert!(FakeIp::clear_persistent(&path).is_err());
    drop(map);
    let previous = std::fs::read(&path).unwrap();
    assert!(
        FakeIp::persistent_with_range(32768, &path, "198.18.11.0/24".parse().unwrap()).is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    assert!(FakeIp::clear_persistent(&path).unwrap());
    let map =
        FakeIp::persistent_with_range(32768, &path, "198.18.11.0/24".parse().unwrap()).unwrap();
    assert_eq!(map.status().used, Some(0));
    drop(map);
    std::fs::write(&path, "unrelated database contents").unwrap();
    assert!(FakeIp::clear_persistent(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "unrelated database contents"
    );
    for invalid in ["10.0.0.0/16", "203.0.113.0/24", "198.18.0.0/25"] {
        assert!(FakeIp::with_range(32768, invalid.parse().unwrap()).is_err());
    }
}
#[test]
fn restart_preserves_ids_and_a_second_owner_cannot_open_the_journal() {
    let dir = Scratch::new();
    let path = dir.path().join("fakeip.db");
    let map = FakeIp::persistent(10, &path).unwrap();
    let a = map.allocate("first.example", false).unwrap();
    assert!(FakeIp::persistent(10, &path).is_err());
    drop(map);
    let map = FakeIp::persistent(10, &path).unwrap();
    assert_eq!(map.reverse(a).unwrap(), "first.example");
    assert_ne!(map.allocate("second.example", false).unwrap(), a);
    assert_eq!(map.allocate("first.example", false).unwrap(), a);
    drop(map);
    std::fs::write(&path, "1 first.example\n1 second.example\n").unwrap();
    assert!(FakeIp::persistent(10, &path).is_err());
    assert!(FakeIp::clear_persistent(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "1 first.example\n1 second.example\n"
    );
    drop(dir);
    assert!(!path.exists());
}
