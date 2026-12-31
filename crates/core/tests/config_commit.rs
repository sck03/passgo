#![allow(clippy::unwrap_used)]

use passgo_control::Command;
use passgo_core::{
    client::Client,
    config::{ClientConfig, document},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const PROFILE: &str = "listen: [127.0.0.1:7890]\nprotocols: [anchor]\nproxies:
  - name: A
    host: proxy.example.org
    port: 443
    server-name: proxy.example.org
";

struct Fixture(PathBuf);
impl Fixture {
    fn new(ext: &str, source: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("passgo-edit-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(format!("profile.{ext}"));
        let body = if ext == "yaml" {
            source.to_owned()
        } else {
            let config = document::decode(source.as_bytes()).unwrap();
            document::encode_for_path(&path, &config).unwrap()
        };
        fs::write(&path, format!("# keep this comment\n{body}")).unwrap();
        Self(path)
    }

    fn open(&self) -> Arc<Client> {
        Client::from_file_with_credentials(&self.0, Arc::new(|_| Some("11".repeat(32)))).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn live_selection_matches_restart_and_preserves_rejected_revisions() {
    for ext in ["yaml", "toml"] {
        for (ports, allowed) in [
            ("    protocol-ports: {anchor: [443]}\n", false),
            ("    protocol-ports: {anchor: [443], quota: [444]}\n", true),
            ("", true),
        ] {
            let file = Fixture::new(ext, &format!("{PROFILE}{ports}"));
            let original = fs::read(&file.0).unwrap();
            let client = file.open();
            let old = client.snapshot();
            let quota = old
                .protocol_catalog
                .iter()
                .find(|v| v.key == "quota")
                .unwrap();
            let status = quota.selection.as_ref().unwrap();
            assert!(!status.enabled);
            assert_eq!(status.selectable, allowed);
            let response = client
                .command(Command::Select {
                    expected_instance: old.instance.clone(),
                    expected_generation: old.generation,
                    protocol: "quota".into(),
                    strategy: "manual".into(),
                })
                .await;
            let current = client.snapshot();
            assert_eq!(response.error, status.reason);
            if allowed {
                assert_eq!(current.generation, old.generation + 1);
                assert_eq!(current.protocol_order.as_ref(), ["quota", "anchor"]);
                assert!(
                    fs::read_to_string(&file.0)
                        .unwrap()
                        .contains("# keep this comment")
                );
            } else {
                assert_eq!(response.error.as_deref(), Some("PROTOCOL_PORTS_REQUIRED"));
                assert_eq!(old.active_revision, current.active_revision);
                assert_eq!(current.generation, old.generation);
                assert_eq!(current.protocol_order, old.protocol_order);
                assert_eq!(original, fs::read(&file.0).unwrap());
            }
            drop(client);
            assert_eq!(
                file.open().snapshot().protocol_order,
                current.protocol_order
            );
        }
    }
}

#[tokio::test]
async fn edits_and_exports_preserve_exact_operands_and_comments() {
    let mut source = format!("{PROFILE}rules:\n");
    for (i, (key, operand)) in [
        ("domain-keyword", " example "),
        ("domain-keyword", " "),
        ("domain-regex", "example "),
        ("domain-regex", "a,b"),
        ("process", " app "),
    ]
    .into_iter()
    .enumerate()
    {
        source.push_str(&format!(
            "  - name: rule-{}\n    action: direct\n    match:\n      {key}: ['{operand}']\n",
            i + 1
        ));
    }
    source.push_str("  - name: explicit\n    action: proxy\n    node: A\n");
    let expected = document::decode(source.as_bytes()).unwrap();
    let rules = serde_json::to_value(&expected.rules).unwrap();
    for ext in ["yaml", "toml"] {
        let file = Fixture::new(ext, &source);
        let canonical = document::encode_for_path(Path::new(&file.0), &expected).unwrap();
        let exported = document::decode(canonical.as_bytes()).unwrap();
        assert_eq!(serde_json::to_value(exported.rules).unwrap(), rules);
        let client = file.open();
        for enabled in [true, false] {
            let old = client.snapshot();
            let response = client
                .command(Command::AdaptiveUpload {
                    expected_instance: old.instance,
                    expected_generation: old.generation,
                    enabled,
                })
                .await;
            assert_eq!(response.error, None);
            let restored = ClientConfig::load(&file.0).unwrap();
            assert_eq!(restored.adaptive_upload, enabled);
            assert_eq!(serde_json::to_value(restored.rules).unwrap(), rules);
            assert!(
                fs::read_to_string(&file.0)
                    .unwrap()
                    .starts_with("# keep this comment\n")
            );
        }
        drop(client);
        assert!(!file.open().snapshot().adaptive_upload);
    }
}

#[test]
fn canonical_export_omits_recoverable_defaults() {
    let source = PROFILE.replace("protocols: [anchor]\n", "");
    let config = document::decode(source.as_bytes()).unwrap();
    let yaml = document::encode(&config).unwrap();
    for field in [
        "adaptive-upload",
        "resources:",
        "token-env",
        "port-strategy",
        "routing:",
        "protocols:",
    ] {
        assert!(!yaml.contains(field), "{field} appeared in {yaml}");
    }
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        serde_json::to_value(document::decode(yaml.as_bytes()).unwrap()).unwrap()
    );
}

#[tokio::test]
async fn concurrent_edits_commit_one_reviewed_generation_and_keep_external_changes() {
    for ext in ["yaml", "toml"] {
        let file = Fixture::new(ext, PROFILE);
        let client = file.open();
        let snapshot = client.snapshot();
        let command = |mode: &str| Command::OutboundMode {
            expected_instance: snapshot.instance.clone(),
            expected_generation: snapshot.generation,
            mode: mode.into(),
        };
        let (a, b) = tokio::join!(
            client.command(command("global")),
            client.command(command("direct"))
        );
        assert_ne!(a.error.is_some(), b.error.is_some());
        let state = client.snapshot();
        assert_eq!(state.generation, snapshot.generation + 1);
        let saved = ClientConfig::load(&file.0).unwrap();
        assert_eq!(
            saved.routing.mode.text(),
            if a.error.is_none() {
                "global"
            } else {
                "direct"
            }
        );
        let current_doc = fs::read_to_string(&file.0).unwrap();
        assert!(current_doc.starts_with("# keep this comment\n"));
        let external = format!("{current_doc}\n# external change\n");
        fs::write(&file.0, &external).unwrap();
        let res = client
            .command(Command::AdaptiveUpload {
                expected_instance: state.instance,
                expected_generation: state.generation,
                enabled: true,
            })
            .await;
        assert!(res.error.is_some());
        assert_eq!(fs::read_to_string(&file.0).unwrap(), external);
        assert_eq!(client.snapshot().generation, state.generation);
        assert!(!client.snapshot().adaptive_upload);
        drop(client);
        assert_eq!(
            ClientConfig::load(&file.0).unwrap().routing.mode,
            saved.routing.mode
        );
    }
}
