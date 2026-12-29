#![allow(clippy::unwrap_used)]
use passgo_control::Command;
use passgo_core::{client::Client, config::ClientConfig};
use serde_json::json;
use std::sync::Arc;
fn config() -> ClientConfig {
    toml::from_str(
        r#"listen=["127.0.0.1:0"]
[[nodes]]
name="fixture"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
"#,
    )
    .unwrap()
}
#[tokio::test]
async fn flow_pages_require_the_observed_instance_and_configuration() {
    let client = Client::with_credentials(config(), Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let observed = client.snapshot();
    for (instance, generation, error) in [
        (
            "old".to_owned(),
            observed.generation,
            Some("INSTANCE_CONFLICT"),
        ),
        (
            observed.instance.clone(),
            observed.generation + 1,
            Some("CONFLICT"),
        ),
        (observed.instance.clone(), observed.generation, None),
    ] {
        let response = client
            .command(Command::FlowPage {
                expected_instance: instance,
                expected_generation: generation,
                after: None,
            })
            .await;
        assert_eq!(response.error.as_deref(), error);
        assert_eq!(client.snapshot().generation, observed.generation);
    }
}
#[tokio::test]
async fn health_is_bounded_and_labels_are_shared_without_changing_json() {
    let client = Client::with_credentials(config(), Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let a = client.snapshot();
    let b = client.snapshot();
    assert!(Arc::ptr_eq(
        &a.resources.capabilities,
        &b.resources.capabilities
    ));
    assert!(Arc::ptr_eq(&a.selection_reasons, &b.selection_reasons));
    let health = client.command(Command::Health).await;
    assert!(health.snapshot.is_none());
    assert!(serde_json::to_vec(&health).unwrap().len() < 512);
    let h = health.health.unwrap();
    assert_eq!(h.active_flows, Some(a.flows.len()));
    assert_eq!(h.application_upload_bytes, Some(a.application_upload_bytes));
    assert_eq!(
        h.application_download_bytes,
        Some(a.application_download_bytes)
    );
    let old: passgo_control::HealthView =
        serde_json::from_value(json!({"instance":"legacy","generation":1,"running":true})).unwrap();
    assert!(old.application_upload_bytes.is_none() && old.active_flows.is_none());
    assert!(json!(a)["resources"]["capabilities"].is_object());
}
#[tokio::test]
async fn every_stale_mutation_is_rejected_across_daemon_restart_before_side_effects() {
    let old = Client::with_credentials(config(), Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let new = Client::with_credentials(config(), Arc::new(|_| Some("11".repeat(32)))).unwrap();
    assert_eq!(old.snapshot().generation, new.snapshot().generation);
    for mut value in [
        json!({"type":"start"}),
        json!({"type":"stop"}),
        json!({"type":"network_changed"}),
        json!({"type":"select","protocol":"quota","strategy":"manual"}),
        json!({"type":"select_node","name":"fixture","strategy":"manual"}),
        json!({"type":"family","family":"ipv6-only"}),
        json!({"type":"upload_limit","bytes_per_second":1024}),
        json!({"type":"adaptive_upload","enabled":true}),
        json!({"type":"close_flow","flow_id":1}),
        json!({"type":"routing","profile":"balanced"}),
        json!({"type":"outbound_mode","mode":"direct"}),
        json!({"type":"test_node","name":"fixture","protocol":"quota"}),
        json!({"type":"update_rules"}),
        json!({"type":"update_subscription"}),
        json!({"type":"apply_file","path":"missing.toml","source_revision":"x","active_revision":"y"}),
        json!({"type":"restart_file","path":"missing.toml","source_revision":"x","active_revision":"y"}),
        json!({"type":"save_profile","ticket":"x","active_revision":"y"}),
        json!({"type":"apply","configuration":"invalid"}),
    ] {
        value["expected_generation"] = json!(old.snapshot().generation);
        assert!(
            serde_json::from_value::<Command>(value.clone()).is_err(),
            "missing instance accepted"
        );
        value["expected_instance"] = json!(old.snapshot().instance);
        let result = new.command(serde_json::from_value(value).unwrap()).await;
        assert_eq!(result.error.as_deref(), Some("INSTANCE_CONFLICT"));
        assert_eq!(new.snapshot().generation, 1);
        assert!(new.snapshot().running);
        assert_eq!(new.snapshot().network_generation, 1);
    }
}
#[tokio::test]
async fn watch_from_previous_instance_returns_fresh_snapshot_without_waiting() {
    let client = Client::with_credentials(config(), Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client.command(Command::Watch {
            after_instance: "previous-daemon".into(),
            after_sequence: u64::MAX,
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        response.snapshot.unwrap().instance,
        client.snapshot().instance
    );
}
#[test]
fn managed_configuration_rejects_system_dns_bootstrap_on_all_node_families() {
    let mut config = config();
    for host in ["127.0.0.1", "::1"] {
        config.nodes[0].host = host.into();
        config.validate_runtime(true).unwrap();
    }
    config.nodes[0].host = "node.example.invalid".into();
    config.validate_runtime(false).unwrap();
    assert!(config.validate_runtime(true).is_err());
    config.nodes[0].bootstrap_resolver = Some("192.0.2.53:53".parse().unwrap());
    config.validate_runtime(true).unwrap();
    config.validate().unwrap();
    for peer in [
        "198.18.0.1:53",
        "[fd00:7061:7373::5]:53",
        "0.0.0.0:53",
        "224.0.0.1:53",
        "192.0.2.53:0",
    ] {
        config.nodes[0].bootstrap_resolver = Some(peer.parse().unwrap());
        assert!(config.validate().is_err());
    }
}
