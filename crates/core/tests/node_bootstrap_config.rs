#![allow(clippy::unwrap_used)]
use passgo_core::config::ClientConfig;

fn config(host: &str, peer: &str) -> ClientConfig {
    serde_json::from_value(serde_json::json!({
        "listen":["127.0.0.1:1080"],
        "nodes":[{"name":"node","host":host,"port":24443,
            "server_name":"node.example","token_env":"NODE_TOKEN","bootstrap_resolver":peer}],
        "dns":{"listen":"127.0.0.1:1053","direct_resolver":"127.0.0.1:5353",
            "proxy_resolver":"192.0.2.53:53"}
    }))
    .unwrap()
}

#[test]
fn node_domain_cannot_bootstrap_through_the_clients_own_dns_listener() {
    for peer in ["127.0.0.1:1053", "[::ffff:127.0.0.1]:1053"] {
        assert!(config("node.example", peer).validate().is_err());
    }
}

#[test]
fn independent_local_dns_and_numeric_nodes_remain_available() {
    for peer in ["127.0.0.1:5353", "192.0.2.53:53", "[::1]:5353"] {
        assert!(config("node.example", peer).validate().is_ok());
    }
    assert!(config("192.0.2.10", "127.0.0.1:1053").validate().is_ok());
}
