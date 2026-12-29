#![allow(clippy::unwrap_used)]
use passgo_control::profile::{Action, Request, View, removal_sections};
use passgo_core::config::editor;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

struct Profile(PathBuf);
impl Profile {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("editor-contract-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("client.toml");
        std::fs::write(
            &path,
            r#"listen=["127.0.0.1:1080"]
[[nodes]]
name="fixture"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="FIXTURE_TOKEN"
[dns]
listen="127.0.0.1:1053"
direct_resolver="127.0.0.1:53"
proxy_resolver="127.0.0.1:53"
[tun]
name="passgo-test"
ipv4="172.30.0.1/30"
ipv6="fd42::1/126"
mtu=1500
dns_hijack=false
[url_test]
url="https://example.invalid/check"
[subscription]
url="https://example.invalid/nodes"
interval_hours=0
[profile_source]
url="https://example.invalid/profile"
"#,
        )
        .unwrap();
        Self(path)
    }
    fn call(&self, action: Action) -> Value {
        serde_json::from_slice(&editor::request(
            &self.0,
            &serde_json::to_vec(&Request { version: 1, action }).unwrap(),
        ))
        .unwrap()
    }
    fn view(&self) -> View {
        serde_json::from_value(self.call(Action::Inspect {})["profile"].clone()).unwrap()
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

#[test]
fn dns_editor_exposes_only_fields_accepted_by_the_dns_validator() {
    let profile = Profile::new();
    let base = profile.call(Action::Rule {
        kind: passgo_control::profile::rules::Kind::Dns,
        index: None,
    });
    let document = base["rule"]["document"].clone();
    let presented = profile.call(Action::Draft {
        revision: "test-revision".to_string(),
        index: Some(9),
        kind: passgo_control::profile::rules::Kind::Dns,
        document: document.clone(),
        selection: vec!["match".into()],
        edit: None,
    });
    assert_eq!(presented["rule"]["revision"], "test-revision");
    assert_eq!(presented["rule"]["index"], 9);
    let keys: Vec<_> = presented["rule"]["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|f| f["key"].as_str().expect("key"))
        .collect();
    assert_eq!(
        keys,
        [
            "domain",
            "domain_suffix",
            "domain_keyword",
            "domain_regex",
            "rule_set"
        ]
    );
    for key in [
        "source_ip_cidr",
        "source_port",
        "ingress",
        "application",
        "process",
        "ip_cidr",
        "network",
    ] {
        let rejected = profile.call(Action::Draft {
            revision: "absent".to_string(),
            index: None,
            kind: passgo_control::profile::rules::Kind::Dns,
            document: document.clone(),
            selection: vec!["match".into()],
            edit: Some(passgo_control::profile::rules::Edit::Fields {
                values: BTreeMap::from([(key.into(), "tun".into())]),
            }),
        });
        assert_eq!(rejected["error"], "RULE_FIELD_UNKNOWN");
    }
}

#[tokio::test]
async fn process_collection_requirement_changes_with_the_same_configuration_snapshot() {
    let profile = Profile::new();
    let client = passgo_core::client::Client::from_file_with_credentials(
        &profile.0,
        std::sync::Arc::new(|_| Some("ab".repeat(32))),
    )
    .unwrap();
    assert!(!client.needs_process_identity());
    let mut config = client.config();
    config.rules = vec![
        serde_json::from_value(
            json!({"name":"process","action":"proxy","match":{"process":["fixture.exe"]}}),
        )
        .unwrap(),
    ];
    let before = client.snapshot();
    let result = client
        .command(passgo_control::Command::Apply {
            expected_instance: before.instance,
            expected_generation: before.generation,
            configuration: toml::to_string(&config).unwrap(),
        })
        .await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert!(client.needs_process_identity());
}

#[test]
fn schema_drives_all_removal_confirmations_and_section_navigation() {
    let profile = Profile::new();
    let view = profile.view();
    for field in &view.fields {
        assert_eq!(field.section, field.key.split('.').next().unwrap());
        assert_eq!(field.sensitive, field.input == "password");
    }
    assert!(
        view.fields
            .iter()
            .any(|field| field.section == "proxy_groups")
    );
    for section in ["dns", "tun", "url_test", "subscription", "profile_source"] {
        let values = BTreeMap::from([(format!("{section}.enabled"), "false".into())]);
        let confirm = removal_sections(&view.fields, &values);
        assert_eq!(confirm, [section]);
        let rejected = profile.call(Action::Preview {
            revision: view.revision.clone(),
            values: values.clone(),
            confirm_remove: vec![],
        });
        assert_eq!(
            rejected["explanation"]["validation_error"],
            "PROFILE_REMOVE_CONFIRM_REQUIRED"
        );
        let accepted = profile.call(Action::Preview {
            revision: view.revision.clone(),
            values,
            confirm_remove: confirm,
        });
        assert_eq!(accepted["explanation"]["valid"], true, "{accepted}");
    }
}

#[test]
fn credentials_never_enter_drafts_and_preview_reports_only_a_redacted_change() {
    let profile = Profile::new();
    let view = profile.view();
    let token = "ab".repeat(32);
    let values = BTreeMap::from([("nodes.0.token".into(), token.clone())]);
    let result = profile.call(Action::SaveDraft {
        revision: view.revision.clone(),
        values: values.clone(),
    });
    assert_eq!(result["error"], "DRAFT_FIELDS_INVALID");
    assert!(!profile.0.with_extension("toml.draft").exists());
    let preview = profile.call(Action::Preview {
        revision: view.revision.clone(),
        values,
        confirm_remove: vec![],
    });
    assert_eq!(preview["explanation"]["valid"], true);
    assert_eq!(preview["explanation"]["change_count"], 1);
    assert_eq!(preview["explanation"]["changes"][0]["after"], "已更换");
    assert!(!preview.to_string().contains(&token));
    let saved_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(profile.0.with_extension("toml.draft"), json!({"version":1,"revision":view.revision,"saved_at":saved_at,"values":{"nodes.0.token":token}}).to_string()).unwrap();
    let old = profile.call(Action::ReadDraft {});
    assert_eq!(old["error"], "DRAFT_SENSITIVE_FIELDS_DISCARD_REQUIRED");
    assert!(!old.to_string().contains(&token));
    assert_eq!(
        profile.call(Action::ClearDraft {})["outcome"],
        "draft_cleared"
    );
}

#[test]
fn cache_clear_preserves_its_specific_receipt_and_rejects_an_active_owner() {
    let profile = Profile::new();
    let view = profile.view();
    let result = profile.call(Action::ClearFakeIpCache {
        revision: view.revision.clone(),
    });
    assert_eq!(result["notice"], "没有已保存的 Fake-IP 缓存。");
    let before = std::fs::read(&profile.0).unwrap();
    let _owner = passgo_core::client::Client::from_file_with_credentials(
        &profile.0,
        std::sync::Arc::new(|_| Some("ab".repeat(32))),
    )
    .unwrap();
    let refused = profile.call(Action::ClearFakeIpCache {
        revision: view.revision,
    });
    assert!(!refused["error"].is_null());
    assert_eq!(std::fs::read(&profile.0).unwrap(), before);
}
