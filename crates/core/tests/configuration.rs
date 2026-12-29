#![allow(clippy::unwrap_used)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use passgo_control::Command;
use passgo_core::{
    client::Client,
    config::{ClientConfig, Family},
};
use scratch::Scratch;
use std::{path::PathBuf, sync::Arc};

fn file() -> (Scratch, PathBuf) {
    let dir = Scratch::new();
    let path = dir.path().join("client.toml");
    std::fs::write(
        &path,
        r#"
listen = ["127.0.0.1:0"]
[[nodes]]
name = "fixture"
host = "127.0.0.1"
port = 443
server_name = "localhost"
token_env = "FIXTURE_TOKEN"
"#,
    )
    .unwrap();
    (dir, path)
}
fn open(path: &std::path::Path) -> Arc<Client> {
    Client::from_file_with_credentials(path, Arc::new(|_| Some("11".repeat(32)))).unwrap()
}

#[test]
fn tunnel_dns_peers_exclude_the_device_and_ipv6_subnet_router_anycast() {
    let mut config: passgo_core::config::TunConfig = toml::from_str(
        r#"
name="test-tun"
ipv4="198.19.255.1/30"
ipv6="fd00:7061:7373:1::1/126"
dns_hijack=true
"#,
    )
    .unwrap();
    for (address, expected) in [
        ("fd00:7061:7373:1::1/126", "fd00:7061:7373:1::2"),
        ("fd00:7061:7373:1::2/126", "fd00:7061:7373:1::1"),
        ("fd00:7061:7373:1::1/64", "fd00:7061:7373:1::2"),
    ] {
        config.ipv6 = Some(address.parse().unwrap());
        let (v4, v6) = config.dns_peers().unwrap();
        assert_eq!(v4.to_string(), "198.19.255.2");
        assert_eq!(v6.to_string(), expected);
        assert_ne!(v6, config.ipv6.unwrap().network());
    }
    config.ipv6 = Some("fd00::1/127".parse().unwrap());
    assert!(config.dns_peers().is_err());
    config.ipv6 = Some("fd00::1/126".parse().unwrap());
    config.ipv4 = "198.19.255.1/31".parse().unwrap();
    assert!(config.dns_peers().is_err());
}

#[tokio::test]
async fn saved_settings_survive_restart_and_file_is_exclusively_owned() {
    let (_dir, path) = file();
    let client = open(&path);
    assert!(client.snapshot().persistent_configuration);
    assert!(
        Client::from_file_with_credentials(&path, Arc::new(|_| Some("11".repeat(32)))).is_err()
    );
    assert!(
        client
            .command(Command::Family {
                expected_instance: client.snapshot().instance,
                expected_generation: 1,
                family: "ipv6-only".into()
            })
            .await
            .error
            .is_none()
    );
    assert!(
        client
            .command(Command::UploadLimit {
                expected_instance: client.snapshot().instance,
                expected_generation: 2,
                bytes_per_second: 12345
            })
            .await
            .error
            .is_none()
    );
    assert!(!client.configuration_changed().unwrap());
    assert_eq!(
        client
            .command(Command::VerifySavedConfig)
            .await
            .health
            .unwrap()
            .saved_file_matches,
        Some(true)
    );
    assert!(
        client
            .command(Command::Health)
            .await
            .health
            .unwrap()
            .saved_file_matches
            .is_none()
    );
    let saved = ClientConfig::load(&path).unwrap();
    assert_eq!(saved.family, Family::Ipv6Only);
    assert_eq!(saved.upload_bytes_per_second, 12345);
    drop(client);
    let restored = open(&path);
    assert_eq!(restored.snapshot().node_family, "ipv6-only");
    assert_eq!(restored.snapshot().upload_bytes_per_second, 12345);
}

#[tokio::test]
async fn disk_conflict_and_write_failure_preserve_live_state_until_explicit_reload() {
    let (_dir, path) = file();
    let client = open(&path);
    let mut external = ClientConfig::load(&path).unwrap();
    external.upload_bytes_per_second = 43210;
    std::fs::write(&path, toml::to_string(&external).unwrap()).unwrap();
    assert!(client.configuration_changed().unwrap());
    assert_eq!(
        client
            .command(Command::VerifySavedConfig)
            .await
            .health
            .unwrap()
            .saved_file_matches,
        Some(false)
    );
    let before = client.snapshot();
    let failed = client
        .command(Command::UploadLimit {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            bytes_per_second: 8765,
        })
        .await;
    assert_eq!(failed.error.as_deref(), Some("CONFIG_FILE_CONFLICT"));
    assert_eq!(client.snapshot().generation, before.generation);
    assert_eq!(
        client.snapshot().upload_bytes_per_second,
        before.upload_bytes_per_second
    );
    assert_eq!(
        ClientConfig::load(&path).unwrap().upload_bytes_per_second,
        43210
    );
    let reloaded = client
        .command(Command::ApplyFile {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            source_revision: passgo_core::config::file_revision(&path).unwrap(),
            active_revision: client.snapshot().active_revision,
            path: path.to_string_lossy().into_owned(),
        })
        .await;
    assert!(reloaded.error.is_none());
    assert_eq!(client.snapshot().upload_bytes_per_second, 43210);
    let moved = path.with_extension("test-backup");
    std::fs::rename(&path, &moved).unwrap();
    let failed = client
        .command(Command::Family {
            expected_instance: client.snapshot().instance,
            expected_generation: 2,
            family: "ipv4-only".into(),
        })
        .await;
    assert_eq!(failed.error.as_deref(), Some("CONFIG_SAVE_FAILED"));
    assert_eq!(client.snapshot().generation, 2);
    assert_eq!(client.snapshot().node_family, "auto");
    std::fs::rename(moved, path).unwrap();
}

#[tokio::test]
async fn platform_notification_and_saved_edit_keep_independent_revisions() {
    let (_dir, path) = file();
    let client = open(&path);
    let (changed, edited) = tokio::join!(
        client.network_changed(),
        client.command(Command::Family {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            family: "ipv6-only".into()
        })
    );
    changed.unwrap();
    assert!(edited.error.is_none());
    let state = client.snapshot();
    assert_eq!((state.generation, state.network_generation), (2, 2));
    assert_eq!(state.node_family, "ipv6-only");
    assert_eq!(ClientConfig::load(&path).unwrap().family, Family::Ipv6Only);
}

#[tokio::test]
async fn simultaneous_changes_cannot_overwrite_a_newer_saved_generation() {
    let (_dir, path) = file();
    let client = open(&path);
    let (a, b) = tokio::join!(
        client.command(Command::UploadLimit {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            bytes_per_second: 12000
        }),
        client.command(Command::UploadLimit {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            bytes_per_second: 24000
        }),
    );
    assert_ne!(a.error.is_none(), b.error.is_none());
    assert_eq!(a.error.or(b.error).as_deref(), Some("CONFLICT"));
    assert_eq!(
        ClientConfig::load(&path).unwrap().upload_bytes_per_second,
        client.snapshot().upload_bytes_per_second
    );
}

#[tokio::test]
async fn oversized_configuration_and_relative_import_are_bounded_and_preserved() {
    let (_dir, path) = file();
    let client = open(&path);
    let response = client
        .command(Command::Apply {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            configuration: " ".repeat(1024 * 1024 + 1),
        })
        .await;
    assert_eq!(response.error.as_deref(), Some("INVALID_CONFIG"));
    assert_eq!(client.snapshot().generation, 1);
    let mut config = ClientConfig::load(&path).unwrap();
    config.nodes[0].name = "too-long".repeat(16);
    assert!(config.validate().is_err());
    assert!(
        ClientConfig::load(&path)
            .unwrap()
            .routing
            .updates
            .cache_dir
            .is_absolute()
    );
}

#[tokio::test]
async fn invalid_nested_rules_preserve_disk_generation_and_live_routing() {
    let (_dir, path) = file();
    let client = open(&path);
    let original = std::fs::read_to_string(&path).unwrap();
    // Validation must finish before publishing configuration or saving over the active file.
    for expression in [
        "domain_regex=['(']",
        "any=[]",
        "not={missing=['udp']}",
        "rule_set=['sites:no-such-passgo-category']",
    ] {
        let configuration = format!(
            "{original}\n[[rules]]\nname='invalid'\naction='reject'\n[rules.match]\n{expression}\n"
        );
        let result = client
            .command(Command::Apply {
                expected_instance: client.snapshot().instance,
                expected_generation: 1,
                configuration,
            })
            .await;
        assert_eq!(result.error.as_deref(), Some("INVALID_CONFIG"));
        assert_eq!(client.snapshot().generation, 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(client.snapshot().running);
    }
    let configuration = format!(
        "{original}\n[[rules]]\nname='dns-category'\naction='reject'\n[rules.match]\nall=[{{rule_set=['sites:github']}},{{network=['udp']}}]\n"
    );
    assert!(
        client
            .command(Command::Apply {
                expected_instance: client.snapshot().instance,
                expected_generation: 1,
                configuration
            })
            .await
            .error
            .is_none()
    );
    assert_eq!(client.snapshot().generation, 2);
    let restored = ClientConfig::load(&path).unwrap();
    let target = passgo_protocol::Target::new("github.com", 443).unwrap();
    assert_eq!(
        restored
            .routing
            .decide_flow(&restored.rules, &target, passgo_protocol::Kind::Udp)
            .unwrap()
            .action,
        passgo_core::route::Action::Reject
    );
    assert!(
        restored
            .routing
            .decide_flow(&restored.rules, &target, passgo_protocol::Kind::Tcp)
            .is_none()
    );
}
