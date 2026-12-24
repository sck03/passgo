//! Input validation must match the types actually consumed by TLS and the control editor.
use passgo_core::config::{ClientConfig, Device, ServerConfig};
use passgo_protocol::Protocol;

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
