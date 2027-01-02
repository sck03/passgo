//! Input validation must match the types actually consumed by TLS and the control editor.
use passgo_core::config::{ClientConfig, Device, ServerConfig};
use passgo_protocol::Protocol;
#[path = "../../../tests/support/scratch.rs"]
mod scratch;

#[test]
fn device_overrides_are_literal_in_both_document_formats() {
    let root = scratch::Scratch::new();
    let path = root.path().join("server");
    let a = "12".repeat(32);
    let b = "34".repeat(32);
    for text in [
        format!(
            "listen: ['127.0.0.1:7443']\ncertificate: cert\nprivate-key: key\n\
             devices:\n  - {{id: my-router, token-sha256: '{a}'}}\n  - {{id: my_router, token-sha256: '{b}'}}\n\
             resources:\n  device-overrides: {{my-router: 3, my_router: 7}}\n"
        ),
        format!(
            "listen=['127.0.0.1:7443']\ncertificate='cert'\nprivate_key='key'\n\
             devices=[{{id='my-router', token_sha256='{a}'}}, {{id='my_router', token_sha256='{b}'}}]\n\
             [resources.device_overrides]\nmy-router=3\nmy_router=7\n"
        ),
    ] {
        std::fs::write(&path, text.replace("my-router", "unknown-id")).expect("fixture");
        let config = ServerConfig::load(&path).expect("two independent devices");
        assert_eq!(config.resources.device_overrides["unknown-id"], 3);
        assert_eq!(config.resources.device_overrides["my_router"], 7);
        let unknown = text
            .replacen("my-router", "other", 1)
            .replace(", my_router: 7", "")
            .replace("my_router=7", "");
        std::fs::write(&path, unknown).expect("fixture");
        assert!(
            ServerConfig::load(&path).is_err(),
            "unknown override accepted"
        );
        std::fs::write(&path, &text).expect("fixture");
        let config = ServerConfig::load(&path).expect("distinct punctuation");
        assert_eq!(config.resources.device_overrides["my-router"], 3);
        assert_eq!(config.resources.device_overrides["my_router"], 7);
        for encoded in [
            toml::to_string(&config).expect("TOML"),
            serde_yaml_ng::to_string(&config).expect("YAML"),
        ] {
            std::fs::write(&path, encoded).expect("round trip");
            let restored = ServerConfig::load(&path).expect("reload");
            assert_eq!(
                restored.resources.device_overrides,
                config.resources.device_overrides
            );
        }
    }
}

fn client() -> ClientConfig {
    toml::from_str("listen=['127.0.0.1:1080']\n[[nodes]]\nname='fixture'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'\n").expect("config")
}

#[test]
fn endpoint_paths_and_tls_names_are_checked_before_use() {
    let mut config = client();
    for path in [
        "/bad path",
        "/passgo?x=1",
        "/passgo#fragment",
        "relative",
        "/bad\npath",
    ] {
        config.path = path.into();
        assert!(
            config.validate().is_err(),
            "invalid path accepted: {path:?}"
        );
    }
    config.path = "/passgo/v1".into();
    for name in ["bad name", "localhost:443", "https://localhost", ""] {
        config.nodes[0].server_name = name.into();
        assert!(
            config.validate().is_err(),
            "invalid TLS name accepted: {name:?}"
        );
    }
    for name in ["localhost", "node.example", "127.0.0.1", "::1"] {
        config.nodes[0].server_name = name.into();
        config.validate().expect("valid TLS DNS/IP name");
    }
}

#[test]
fn device_verifiers_are_unique_as_bytes_across_case_and_reload_inputs() {
    let mut config = ServerConfig {
        protocol_ports: Default::default(),
        resources: Default::default(),
        udp_idle_secs: 120,
        listen: vec!["127.0.0.1:0".parse().expect("listener")],
        certificate: "unused.pem".into(),
        private_key: "unused-key.pem".into(),
        devices: vec![
            Device {
                id: "one".into(),
                token_sha256: "ab".repeat(32),
            },
            Device {
                id: "two".into(),
                token_sha256: "AB".repeat(32),
            },
        ],
        subscription: None,
        egress: Default::default(),
        protocols: Protocol::ALL.to_vec(),
        path: "/passgo".into(),
        upload_bytes_per_second: 1024,
    };
    assert!(config.validate().is_err());
    config.devices[1].token_sha256 = "cd".repeat(32);
    config.validate().expect("distinct identities");
    config.devices[1].id = "one".into();
    assert!(config.validate().is_err());
}

fn grouped_server() -> ServerConfig {
    serde_json::from_value(serde_json::json!({
        "listen": ["127.0.0.1:21000", "127.0.0.1:21001"],
        "certificate": "unused.pem", "private_key": "unused-key.pem", "devices": [],
        "protocol_ports": {
            "anchor": [21000, 21001], "quota": [21000], "folio": [21001],
            "weave": [21000], "mosaic": [21001]
        }
    }))
    .expect("grouped server")
}

#[test]
fn protocol_groups_require_complete_nonzero_bounded_assignments() {
    let server = grouped_server();
    server.validate().expect("overlapping groups are supported");
    let mut config = client();
    config.nodes[0].protocol_ports = server.protocol_ports;
    config
        .validate()
        .expect("dedicated ports need not include the primary port");
    let encoded = passgo_core::config::document::encode(&config).expect("YAML");
    assert!(encoded.contains("protocol-ports:"));
    let decoded = passgo_core::config::document::decode(encoded.as_bytes()).expect("roundtrip");
    assert!(decoded.nodes == config.nodes);
    let original = config.nodes[0].protocol_ports.clone();
    for invalid in [vec![], vec![0], vec![21000, 21000], (1..=33).collect()] {
        config.nodes[0].protocol_ports = original.clone();
        config.nodes[0]
            .protocol_ports
            .insert(Protocol::Anchor, invalid);
        assert!(config.validate().is_err());
    }
    config.nodes[0].protocol_ports = original.clone();
    config.nodes[0].protocol_ports.remove(&Protocol::Folio);
    assert!(config.validate().is_err());
    config.nodes[0].protocol_ports = Protocol::ALL
        .into_iter()
        .enumerate()
        .map(|(i, protocol)| (protocol, (1 + i as u16 * 7..=7 + i as u16 * 7).collect()))
        .collect();
    assert!(
        config.validate().is_err(),
        "the union is bounded, not just each group"
    );
    config.nodes[0].protocol_ports = original;
    config.protocols = vec![Protocol::Anchor];
    config
        .validate()
        .expect("disabled protocols may have reserved groups");
}

#[test]
fn protocol_groups_cover_only_fixed_server_listeners() {
    let original = grouped_server();
    for listen in [
        vec!["127.0.0.1:21000"],
        vec!["127.0.0.1:21000", "127.0.0.1:21001", "127.0.0.1:21002"],
        vec!["127.0.0.1:21000", "127.0.0.1:0"],
    ] {
        let mut config = original.clone();
        config.listen = listen
            .into_iter()
            .map(|s| s.parse().expect("listener fixture"))
            .collect();
        assert!(config.validate().is_err());
    }
    let mut shared = original;
    shared.protocol_ports.clear();
    shared.listen = vec!["127.0.0.1:0".parse().expect("ephemeral listener")];
    shared
        .validate()
        .expect("shared ephemeral loopback remains available for tests");
}

#[test]
fn quick_listener_edits_remap_groups_atomically() {
    let mut config = grouped_server();
    config
        .revise_listener_ports(22000, 22001, None)
        .expect("remap");
    assert_eq!(config.protocol_ports[&Protocol::Anchor], [22000, 22001]);
    assert_eq!(config.protocol_ports[&Protocol::Folio], [22001]);
    assert!(
        config.revise_listener_ports(23000, 0, None).is_err(),
        "cannot empty a group"
    );
    assert_eq!(config.listen[0].port(), 22000);
    assert_eq!(config.protocol_ports[&Protocol::Folio], [22001]);
    let mut single = grouped_server();
    single.listen.truncate(1);
    for ports in single.protocol_ports.values_mut() {
        *ports = vec![21000];
    }
    single
        .revise_listener_ports(23000, 23001, None)
        .expect("add backup");
    assert!(
        single
            .protocol_ports
            .values()
            .all(|ports| ports == &[23000, 23001])
    );
}
