#![allow(clippy::unwrap_used)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use passgo_control::profile::{Action, Request, Response, View};
use passgo_core::{
    client::Client,
    config::{ClientConfig, editor},
};
use scratch::Scratch;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

fn fixture() -> (Scratch, PathBuf) {
    let dir = Scratch::new();
    let path = dir.path().join("client.toml");
    std::fs::write(
        &path,
        r#"
listen=["127.0.0.1:0"]
[[nodes]]
name="one"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="PRIVATE_NAME"
[[nodes]]
name="two"
host="127.0.0.2"
port=443
server_name="localhost"
token_env="OTHER_NAME"
[dns]
listen="127.0.0.1:5353"
direct_resolver="127.0.0.1:5301"
proxy_resolver="127.0.0.1:5302"
real_ip_domains=["fixture.invalid"]
[tun]
name="pgtest"
ipv4="198.19.255.1/30"
ipv6="fd00:7061:7373:1::1/126"
mtu=1500
dns_hijack=true
"#,
    )
    .unwrap();
    (dir, path)
}
#[test]
fn shared_udp_default_field_roundtrips_and_rejects_tcp_modes_without_changing_the_file() {
    let (_dir, path) = fixture();
    let before = inspect(&path);
    let field = before
        .fields
        .iter()
        .find(|field| field.key == "transport.udp_mode")
        .unwrap();
    assert_eq!(field.value, "auto");
    let response = call(
        &path,
        Action::Save {
            revision: before.revision,
            values: BTreeMap::from([("transport.udp_mode".into(), "stream-dgram".into())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(response.error.is_none());
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        ClientConfig::load(&path).unwrap().default_udp_mode,
        Some(passgo_protocol::Mode::StreamDgram)
    );
    let current = inspect(&path);
    let invalid = call(
        &path,
        Action::Save {
            revision: current.revision,
            values: BTreeMap::from([("transport.udp_mode".into(), "stream".into())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert_eq!(invalid.error_field.as_deref(), Some("transport.udp_mode"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}
fn call(path: &Path, action: Action) -> Response {
    serde_json::from_slice(&editor::request(
        path,
        &serde_json::to_vec(&Request { version: 1, action }).unwrap(),
    ))
    .unwrap()
}
fn export_backup(path: &Path) -> Response {
    passgo_control::profile::transfer::export(&mut |action| Ok(call(path, action))).unwrap()
}
fn inspect(path: &Path) -> View {
    call(path, Action::Inspect {}).profile.unwrap()
}
fn values(view: &View) -> BTreeMap<String, String> {
    view.fields
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect()
}
#[test]
fn inline_credentials_survive_page_edits_without_entering_ordinary_views() {
    let (_dir, path) = fixture();
    let token = "3c".repeat(32);
    let mut config = ClientConfig::load(&path).unwrap();
    config.nodes[0].token = Some(token.clone());
    std::fs::write(
        &path,
        passgo_core::config::document::encode_for_path(&path, &config).unwrap(),
    )
    .unwrap();
    let before = call(&path, Action::Inspect {});
    assert!(!serde_json::to_string(&before).unwrap().contains(&token));
    let response = call(
        &path,
        Action::Save {
            revision: before.profile.unwrap().revision,
            values: BTreeMap::from([("nodes.0.name".into(), "renamed".into())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(response.error.is_none());
    assert!(!serde_json::to_string(&response).unwrap().contains(&token));
    assert_eq!(
        ClientConfig::load(&path).unwrap().nodes[0].token,
        Some(token.clone())
    );
    let original = std::fs::read(&path).unwrap();
    let revision = response.profile.unwrap().revision;
    let invalid = call(
        &path,
        Action::Save {
            revision: revision.clone(),
            values: BTreeMap::from([("nodes.0.token".into(), "x".repeat(64))]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert_eq!(invalid.error_field.as_deref(), Some("nodes.0.token"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let token = "5d".repeat(32);
    let changed = call(
        &path,
        Action::Save {
            revision,
            values: BTreeMap::from([("nodes.0.token".into(), token.clone())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(changed.error.is_none());
    assert!(!serde_json::to_string(&changed).unwrap().contains(&token));
    assert_eq!(
        ClientConfig::load(&path).unwrap().nodes[0].token,
        Some(token.clone())
    );
    let backup = export_backup(&path);
    assert!(
        backup.explanation.unwrap()["text"]
            .as_str()
            .unwrap()
            .contains(&token)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn listeners_sources_and_update_schedules_share_sparse_cas_validation() {
    let (_dir, path) = fixture();
    let original = std::fs::read(&path).unwrap();
    let before = inspect(&path);
    for key in ["profile_source.url", "subscription.url"] {
        let field = before.fields.iter().find(|field| field.key == key).unwrap();
        assert_eq!(field.input, "password");
        assert!(field.sensitive, "keep {key} out of persisted drafts");
    }
    for (key, value) in [
        ("inbound.listen", "0.0.0.0:1080"),
        ("inbound.listen", "127.0.0.1:1080\n127.0.0.1:1080"),
        ("inbound.listen", ""),
        ("updates.interval_hours", "1"),
        ("updates.sites_url", "http://source.invalid/sites.pgr"),
        ("subscription.interval_hours", "8761"),
    ] {
        let mut overlay = BTreeMap::from([(key.into(), value.into())]);
        if key.starts_with("subscription.") {
            overlay.extend([
                ("subscription.enabled".into(), "true".into()),
                (
                    "subscription.url".into(),
                    "https://source.invalid/nodes".into(),
                ),
                ("inbound.listen".into(), "127.0.0.1:1080".into()),
            ]);
        }
        let response = call(
            &path,
            Action::Save {
                revision: before.revision.clone(),
                values: overlay,
                output: None,
                confirm_remove: vec![],
            },
        );
        assert!(response.error.is_some(), "{key}");
        assert_eq!(response.error_field.as_deref(), Some(key));
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    let mut next = BTreeMap::from([
        ("inbound.listen".into(), "127.0.0.1:1081\n[::1]:1082".into()),
        ("dns.listen".into(), "127.0.0.1:5355".into()),
        ("profile_source.enabled".into(), "true".into()),
        (
            "profile_source.url".into(),
            "https://source.invalid/full?secret=private".into(),
        ),
        ("subscription.enabled".into(), "true".into()),
        (
            "subscription.url".into(),
            "https://source.invalid/nodes".into(),
        ),
        ("subscription.interval_hours".into(), "24".into()),
        ("updates.interval_hours".into(), "24".into()),
        (
            "updates.sites_url".into(),
            "https://source.invalid/sites.pgr".into(),
        ),
        ("updates.verify_sha256".into(), "false".into()),
    ]);
    next.insert(
        "updates.cache_dir".into(),
        path.parent().unwrap().join("rules").display().to_string(),
    );
    let result = call(
        &path,
        Action::Save {
            revision: before.revision.clone(),
            values: next,
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let config = ClientConfig::load(&path).unwrap();
    assert_eq!(config.listen.len(), 2);
    assert_eq!(config.dns.unwrap().listen.port(), 5355);
    assert_eq!(
        config.profile_source.unwrap().url,
        "https://source.invalid/full?secret=private"
    );
    assert_eq!(config.subscription.unwrap().interval_hours, 24);
    assert_eq!(config.routing.updates.interval_hours, 24);
    assert_eq!(
        config.routing.updates.sites_url.as_deref(),
        Some("https://source.invalid/sites.pgr")
    );
    assert!(!config.routing.updates.verify_sha256);
    let saved = std::fs::read(&path).unwrap();
    let stale = call(
        &path,
        Action::Save {
            revision: before.revision,
            values: BTreeMap::from([("dns.listen".into(), "127.0.0.1:5356".into())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(stale.error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), saved);
}

#[test]
fn full_online_import_remembers_source_without_enabling_node_updates() {
    let (_dir, path) = fixture();
    let original = std::fs::read(&path).unwrap();
    for url in [
        "http://source.invalid/full",
        "https://name:secret@source.invalid/full",
        "https://source.invalid/full#part",
    ] {
        assert!(passgo_core::config::document::with_source(&original, url).is_err());
    }
    let text = passgo_core::config::document::with_source(
        &original,
        "https://source.invalid/full?private=query",
    )
    .unwrap();
    let candidate = passgo_core::config::document::decode(text.as_bytes()).unwrap();
    assert!(candidate.subscription.is_none());
    assert_eq!(
        candidate.profile_source.unwrap().url,
        "https://source.invalid/full?private=query"
    );
    let staged = editor::stage_import(&path, &text)
        .unwrap()
        .explanation
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let preview = &staged["preview"];
    let result = call(
        &path,
        Action::CommitImport {
            upload: staged["upload"].as_str().unwrap().into(),
            revision: preview["revision"].as_str().unwrap().into(),
            candidate: preview["candidate_sha256"].as_str().unwrap().into(),
        },
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let config = ClientConfig::load(&path).unwrap();
    assert!(config.subscription.is_none());
    assert!(config.profile_source.is_some());
}

#[test]
fn restore_dependencies_are_read_only_and_missing_rules_cannot_commit() {
    use passgo_core::config::import;
    let (_dir, path) = fixture();
    let original = std::fs::read(&path).unwrap();
    let mut config: ClientConfig = toml::from_str(std::str::from_utf8(&original).unwrap()).unwrap();
    config.nodes[0].ca_file = Some("missing-private-ca.pem".into());
    config.dns.as_mut().unwrap().fake_ip_store = Some("missing-fake-ip.db".into());
    let bytes = toml::to_string(&config).unwrap().into_bytes();
    let p = import::preview(&path, &bytes).unwrap();
    assert_eq!(p["valid"], true);
    assert!(
        p["dependencies"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "ca" && e["state"] == "missing")
    );
    assert!(
        p["dependencies"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "credentials" && e["state"] == "not_checked")
    );
    assert!(
        !p["dependencies"]
            .to_string()
            .contains("missing-private-ca.pem")
    );
    config.routing.rule_sets.push(
        serde_json::from_value(serde_json::json!({
            "name":"fixture", "path":"missing.rules", "sha256":"0".repeat(64)
        }))
        .unwrap(),
    );
    let bytes = toml::to_string(&config).unwrap().into_bytes();
    let p = import::preview(&path, &bytes).unwrap();
    assert_eq!(p["valid"], false);
    assert!(
        import::commit(
            &path,
            &bytes,
            p["revision"].as_str().unwrap(),
            p["candidate_sha256"].as_str().unwrap()
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn chunked_import_is_inert_bounded_and_requires_one_confirmed_commit() {
    let (_dir, path) = fixture();
    let original = std::fs::read_to_string(&path).unwrap();
    let candidate = original.clone() + &"\n# upload fixture".repeat(6000);
    let mut upload = None;
    let mut preview = None;
    for (index, part) in candidate.as_bytes().chunks(4096).enumerate() {
        let request = || Action::ImportChunk {
            upload: upload.clone(),
            offset: index * 4096,
            total: candidate.len(),
            text: String::from_utf8(part.to_vec()).unwrap(),
        };
        let response = call(&path, request());
        assert!(response.error.is_none(), "{:?}", response.error);
        let value = response.explanation.unwrap();
        upload = Some(value["upload"].as_str().unwrap().to_owned());
        if index == 0 {
            assert!(
                call(
                    &path,
                    Action::ImportChunk {
                        upload: upload.clone(),
                        offset: 0,
                        total: candidate.len(),
                        text: "duplicate".into()
                    }
                )
                .error
                .is_some()
            );
            assert!(
                call(
                    &path,
                    Action::AbortImport {
                        upload: "wrong".into()
                    }
                )
                .error
                .is_some()
            );
        }
        if !value["preview"].is_null() {
            preview = Some(value["preview"].clone());
        }
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let preview = preview.unwrap();
    let commit = || Action::CommitImport {
        upload: upload.clone().unwrap(),
        revision: preview["revision"].as_str().unwrap().into(),
        candidate: preview["candidate_sha256"].as_str().unwrap().into(),
    };
    let result = call(&path, commit());
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.outcome, "saved");
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("# upload fixture"));
    let original = passgo_core::config::document::decode(original.as_bytes()).unwrap();
    assert!(ClientConfig::load(&path).unwrap().nodes == original.nodes);
    assert!(call(&path, commit()).error.is_some());
    assert!(!path.with_added_extension("passgo-upload").exists());
}

#[tokio::test]
async fn active_profile_can_stage_and_abort_but_cannot_commit_an_import() {
    let (_dir, path) = fixture();
    let original = std::fs::read(&path).unwrap();
    let active =
        Client::from_file_with_credentials(&path, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
    let staged = editor::stage_import(&path, std::str::from_utf8(&original).unwrap()).unwrap();
    let staged = staged.explanation.unwrap();
    let upload = staged["upload"].as_str().unwrap().to_owned();
    let preview = &staged["preview"];
    let commit = || Action::CommitImport {
        upload: upload.clone(),
        revision: preview["revision"].as_str().unwrap().into(),
        candidate: preview["candidate_sha256"].as_str().unwrap().into(),
    };
    assert!(call(&path, commit()).error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(call(&path, Action::AbortImport { upload }).error.is_none());
    assert!(!path.with_added_extension("passgo-upload").exists());
    drop(active);
    let staged = editor::stage_import(&path, std::str::from_utf8(&original).unwrap()).unwrap();
    let staged = staged.explanation.unwrap();
    assert!(
        call(
            &path,
            Action::CommitImport {
                upload: staged["upload"].as_str().unwrap().into(),
                revision: staged["preview"]["revision"].as_str().unwrap().into(),
                candidate: staged["preview"]["candidate_sha256"]
                    .as_str()
                    .unwrap()
                    .into(),
            }
        )
        .error
        .is_none()
    );
}

#[test]
fn chunked_import_rejects_expiry_conflict_oversize_and_invalid_toml() {
    let (_dir, path) = fixture();
    let original = std::fs::read_to_string(&path).unwrap();
    assert!(
        call(
            &path,
            Action::ImportChunk {
                upload: None,
                offset: 0,
                total: 1048577,
                text: "x".into()
            }
        )
        .error
        .is_some()
    );
    assert!(
        call(
            &path,
            Action::ImportChunk {
                upload: None,
                offset: 0,
                total: 1,
                text: "!".into()
            }
        )
        .error
        .is_some()
    );
    assert!(!path.with_added_extension("passgo-upload").exists());
    let stage = call(
        &path,
        Action::ImportChunk {
            upload: None,
            offset: 0,
            total: original.len(),
            text: original.clone(),
        },
    )
    .explanation
    .unwrap();
    let upload = stage["upload"].as_str().unwrap().to_owned();
    let preview = &stage["preview"];
    std::fs::write(&path, original.clone() + "\n# changed").unwrap();
    assert!(
        call(
            &path,
            Action::CommitImport {
                upload: upload.clone(),
                revision: preview["revision"].as_str().unwrap().into(),
                candidate: preview["candidate_sha256"].as_str().unwrap().into()
            }
        )
        .error
        .is_some()
    );
    let staged = path.with_added_extension("passgo-upload");
    let text = std::fs::read_to_string(&staged).unwrap();
    let (header, body) = text.split_once('\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_str(header).unwrap();
    header["started"] = serde_json::json!(0);
    std::fs::write(&staged, format!("{header}\n{body}")).unwrap();
    assert!(
        call(
            &path,
            Action::CommitImport {
                upload: upload.clone(),
                revision: preview["revision"].as_str().unwrap().into(),
                candidate: preview["candidate_sha256"].as_str().unwrap().into()
            }
        )
        .error
        .is_some()
    );
    assert!(call(&path, Action::AbortImport { upload }).error.is_none());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original + "\n# changed"
    );
}

#[test]
fn explicit_backup_round_trips_without_comments_or_sidecar_credentials() {
    let (_dir, path) = fixture();
    let old = std::fs::read_to_string(&path).unwrap() + "\n# private-comment-must-not-export\n";
    std::fs::write(&path, &old).unwrap();
    std::fs::write(path.with_file_name("secrets.json"), "never-export-sidecar").unwrap();
    let inspected = call(&path, Action::Inspect {});
    assert!(inspected.explanation.is_none());
    let exported = export_backup(&path);
    assert!(exported.error.is_none());
    let value = exported.explanation.unwrap();
    let text = value["text"].as_str().unwrap();
    assert!(!text.contains("private-comment-must-not-export"));
    assert!(!text.contains("never-export-sidecar"));
    assert!(text.contains("PRIVATE_NAME")); // Reference only; credentials are provisioned separately.
    let current = ClientConfig::load(&path).unwrap();
    let backup = path.with_file_name("backup.toml");
    std::fs::write(&backup, text).unwrap();
    let restored = ClientConfig::load(&backup).unwrap();
    assert_eq!(
        serde_json::to_value(current).unwrap(),
        serde_json::to_value(restored).unwrap()
    );
    assert!(passgo_core::config::import::preview(&path, text.as_bytes()).is_ok());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
    assert_eq!(value["revision"], inspect(&path).revision);
    let missing = export_backup(&path.with_file_name("absent.toml"));
    assert_eq!(missing.error.as_deref(), Some("PROFILE_NOT_FOUND"));
}

#[test]
fn structured_preview_shares_validation_is_bounded_and_does_not_write() {
    let (_dir, path) = fixture();
    let old = std::fs::read(&path).unwrap();
    let view = inspect(&path);
    let preview = |key: &str, value: &str, revision: &str| {
        call(
            &path,
            Action::Preview {
                revision: revision.into(),
                values: BTreeMap::from([(key.into(), value.into())]),
                confirm_remove: vec![],
            },
        )
    };
    let response = preview("dns.cache_capacity", "42", &view.revision);
    assert!(response.error.is_none());
    let changes = response.explanation.unwrap();
    assert_eq!(changes["changes"][0]["key"], "dns.cache_capacity");
    assert_eq!(changes["changes"][0]["after"], "42");
    assert_eq!(changes["source"], "local_profile");
    for (key, value, revision) in [
        ("dns.cache_capacity", "513", view.revision.as_str()),
        ("unknown", "value", view.revision.as_str()),
        ("dns.enabled", "false", view.revision.as_str()),
        ("dns.cache_capacity", "42", "stale"),
    ] {
        let reply = preview(key, value, revision);
        assert!(reply.error.is_some() || reply.explanation.is_some_and(|v| v["valid"] == false));
    }
    assert_eq!(std::fs::read(&path).unwrap(), old);
}

#[test]
fn full_import_is_validated_revision_checked_and_digest_bound() {
    use passgo_core::config::import;
    let (_dir, path) = fixture();
    let old = std::fs::read(&path).unwrap();
    let mut next = old.clone();
    next.extend_from_slice(b"\n# candidate\n");
    let preview = import::preview(&path, &next).unwrap();
    let revision = preview["revision"].as_str().unwrap();
    let candidate = preview["candidate_sha256"].as_str().unwrap();
    assert!(import::preview(&path, b"not a profile").is_err());
    assert!(import::commit(&path, &old, revision, candidate).is_err());
    assert!(import::commit(&path, &next, "stale", candidate).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), old);
    let committed = import::commit(&path, &next, revision, candidate).unwrap();
    use sha2::Digest;
    assert_eq!(
        committed["revision"],
        hex::encode(sha2::Sha256::digest(std::fs::read(&path).unwrap()))
    );
    let fresh = path.with_file_name("fresh.toml");
    let p = import::preview(&fresh, &next).unwrap();
    assert_eq!(p["revision"], "absent");
    import::commit(&fresh, &next, "absent", candidate).unwrap();
    std::fs::write(&fresh, b"corrupted old config").unwrap();
    let p = import::preview(&fresh, &next).unwrap();
    import::commit(&fresh, &next, p["revision"].as_str().unwrap(), candidate).unwrap();
    assert!(ClientConfig::load(&fresh).is_ok());
}

#[test]
fn explain_uses_the_same_unknown_semantics_without_dns_or_writes() {
    use passgo_control::profile::rules::Kind;
    let (_dir, path) = fixture();
    let document = serde_json::json!({"name":"unknown-not","action":"reject","match":{"not":{"ip_cidr":["192.0.2.0/24"]}}});
    assert!(
        call(
            &path,
            Action::PutRule {
                kind: Kind::Route,
                revision: inspect(&path).revision,
                index: None,
                document,
                output: None
            }
        )
        .error
        .is_none()
    );
    let old = std::fs::read(&path).unwrap();
    let response = call(
        &path,
        Action::Explain {
            host: "example.invalid".into(),
            port: 443,
            network: "tcp".into(),
            query_type: None,
        },
    )
    .explanation
    .unwrap();
    assert_eq!(response["action"], "proxy");
    assert_eq!(response["trace"][1]["result"], "unknown");
    assert_eq!(response["trace"][2]["result"], "unknown");
    assert_eq!(std::fs::read(&path).unwrap(), old);
}

#[tokio::test]
async fn full_import_respects_runtime_ownership() {
    use passgo_core::config::import;
    let (_dir, path) = fixture();
    let data = std::fs::read(&path).unwrap();
    let preview = import::preview(&path, &data).unwrap();
    let _client =
        Client::from_file_with_credentials(&path, Arc::new(|_| Some("11".repeat(32)))).unwrap();
    assert!(
        import::commit(
            &path,
            &data,
            preview["revision"].as_str().unwrap(),
            preview["candidate_sha256"].as_str().unwrap()
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), data);
}

#[test]
fn rule_transactions_validate_and_reorder_without_replacing_other_settings() {
    use passgo_control::profile::rules::Kind;
    let (_dir, path) = fixture();
    let draft = call(
        &path,
        Action::Rule {
            kind: Kind::Route,
            index: None,
        },
    )
    .rule
    .unwrap();
    let initial = draft.revision.clone();
    let r = call(
        &path,
        Action::PutRule {
            kind: Kind::Route,
            revision: initial.clone(),
            index: None,
            document: draft.document.clone(),
            output: None,
        },
    );
    assert!(r.error.is_none());
    let before = std::fs::read(&path).unwrap();
    assert!(
        call(
            &path,
            Action::PutRule {
                kind: Kind::Route,
                revision: initial,
                index: None,
                document: draft.document.clone(),
                output: None
            }
        )
        .error
        .is_some()
    );
    let revision = inspect(&path).revision;
    let mut invalid = draft.document.clone();
    invalid["match"] = serde_json::json!({"not":{}});
    assert!(
        call(
            &path,
            Action::PutRule {
                kind: Kind::Route,
                revision: revision.clone(),
                index: Some(0),
                document: invalid,
                output: None
            }
        )
        .error
        .is_some()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let mut second = draft.document;
    second["name"] = "second".into();
    assert!(
        call(
            &path,
            Action::PutRule {
                kind: Kind::Route,
                revision,
                index: None,
                document: second,
                output: None
            }
        )
        .error
        .is_none()
    );
    assert!(
        call(
            &path,
            Action::MoveRule {
                kind: Kind::Route,
                revision: inspect(&path).revision,
                from: 1,
                to: 0,
                output: None
            }
        )
        .error
        .is_none()
    );
    let config = ClientConfig::load(&path).unwrap();
    assert_eq!(config.rules[0].name, "second");
    assert_eq!(config.nodes.len(), 2);
    assert!(config.dns.is_some() && config.tun.is_some());
    let mut fields = values(&inspect(&path));
    fields.insert("dns.enabled".into(), "false".into());
    fields.insert("tun.enabled".into(), "false".into());
    assert!(
        call(
            &path,
            Action::Save {
                revision: inspect(&path).revision,
                values: fields.clone(),
                output: None,
                confirm_remove: vec![]
            }
        )
        .error
        .as_ref()
        .is_some_and(|e| e.contains("CONFIRM"))
    );
    assert!(
        call(
            &path,
            Action::Save {
                revision: inspect(&path).revision,
                values: fields,
                output: None,
                confirm_remove: vec!["dns".into(), "tun".into()]
            }
        )
        .error
        .is_none()
    );
}

#[test]
fn editor_validates_complete_groups_and_preserves_unedited_configuration() {
    let (_dir, path) = fixture();
    let before = ClientConfig::load(&path).unwrap();
    let view = inspect(&path);
    let json = serde_json::to_string(&view).unwrap();
    // Explicit offline editing exposes credential references, never vault contents.
    assert!(json.contains("PRIVATE_NAME"));
    assert!(json.contains("nodes.0.token_env"));
    let mut fields = values(&view);
    fields.insert("dns.cache_capacity".into(), "42".into());
    fields.insert("tun.mtu".into(), "1400".into());
    assert!(
        call(
            &path,
            Action::Save {
                revision: view.revision.clone(),
                values: fields.clone(),
                output: None,
                confirm_remove: vec![],
            }
        )
        .error
        .is_none()
    );
    let after = ClientConfig::load(&path).unwrap();
    assert!(before.nodes == after.nodes);
    assert_eq!(after.dns.unwrap().real_ip_domains, vec!["fixture.invalid"]);
    assert_eq!(after.tun.unwrap().mtu, 1400);
    assert_eq!(
        call(
            &path,
            Action::Save {
                revision: view.revision,
                values: fields,
                output: None,
                confirm_remove: vec![],
            }
        )
        .error
        .as_deref(),
        Some("PROFILE_CONFLICT")
    );
    let bytes = std::fs::read(&path).unwrap();
    for (key, value) in [
        ("dns.listen", "0.0.0.0:53"),
        ("dns.cache_capacity", "513"),
        ("tun.mtu", "1200"),
        ("tun.ipv6", ""),
        ("dns.enabled", "false"),
    ] {
        let view = inspect(&path);
        let mut fields = values(&view);
        fields.insert(key.into(), value.into());
        assert!(
            call(
                &path,
                Action::Save {
                    revision: view.revision,
                    values: fields,
                    output: None,
                    confirm_remove: vec![],
                }
            )
            .error
            .is_some()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[tokio::test]
async fn owned_profile_rejects_offline_mutations_but_can_stage_a_new_copy() {
    let (_dir, path) = fixture();
    let client =
        Client::from_file_with_credentials(&path, Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let view = inspect(&path);
    let fields = values(&view);
    let original = std::fs::read(&path).unwrap();
    assert!(
        call(
            &path,
            Action::Save {
                revision: view.revision.clone(),
                values: fields.clone(),
                output: None,
                confirm_remove: vec![],
            }
        )
        .error
        .is_some()
    );
    let output = path.with_file_name("edited.toml");
    let save = || Action::Save {
        revision: view.revision.clone(),
        values: fields.clone(),
        output: Some(output.to_string_lossy().into_owned()),
        confirm_remove: vec![],
    };
    assert!(call(&path, save()).error.is_none());
    assert!(call(&path, save()).error.is_some());
    assert_eq!(original, std::fs::read(&path).unwrap());
    assert!(!client.configuration_changed().unwrap());
}

#[test]
fn private_trust_import_is_bounded_validated_and_scoped_to_one_node() {
    let (_dir, path) = fixture();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let invalids = vec![
        vec![],
        b"garbage".to_vec(),
        cert.signing_key.serialize_pem().into_bytes(),
        vec![0; 16385],
    ];
    let original = std::fs::read(&path).unwrap();
    for bytes in invalids {
        assert!(
            call(
                &path,
                Action::ImportCa {
                    revision: inspect(&path).revision,
                    node: "one".into(),
                    certificate: hex::encode(bytes)
                }
            )
            .error
            .is_some()
        );
        assert_eq!(original, std::fs::read(&path).unwrap());
    }
    for bytes in [cert.cert.der().to_vec(), cert.cert.pem().into_bytes()] {
        assert!(
            call(
                &path,
                Action::ImportCa {
                    revision: inspect(&path).revision,
                    node: "one".into(),
                    certificate: hex::encode(bytes)
                }
            )
            .error
            .is_none()
        );
        let config = ClientConfig::load(&path).unwrap();
        let ca = config.nodes[0].ca_file.as_ref().unwrap();
        assert_eq!(
            ca.parent().unwrap(),
            path.canonicalize().unwrap().parent().unwrap()
        );
        assert!(config.nodes[1].ca_file.is_none());
        let pem = std::fs::read(ca).unwrap();
        assert!(passgo_transport::tls::client(Some(&pem), b"h2").is_ok());
        assert!(
            passgo_transport::tls::import_certificate(
                &[pem, b"ignored trailing text".to_vec()].concat()
            )
            .is_err()
        );
    }
    assert!(
        call(
            &path,
            Action::ClearCa {
                revision: inspect(&path).revision,
                node: "one".into()
            }
        )
        .error
        .is_none()
    );
    assert!(
        ClientConfig::load(&path).unwrap().nodes[0]
            .ca_file
            .is_none()
    );
}

#[test]
fn malformed_or_oversized_editor_requests_have_no_side_effects() {
    let (_dir, path) = fixture();
    let before = std::fs::read(&path).unwrap();
    for request in [
        vec![b' '; 65537],
        br#"{"version":2,"action":{"type":"inspect"}}"#.to_vec(),
        br#"{"version":1,"action":{"type":"inspect","extra":true}}"#.to_vec(),
    ] {
        let response: Response = serde_json::from_slice(&editor::request(&path, &request)).unwrap();
        assert!(response.error.is_some());
    }
    let view = inspect(&path);
    let mut fields = values(&view);
    fields.remove("dns.fake_ip");
    fields.insert("unknown".into(), "true".into());
    assert!(
        call(
            &path,
            Action::Save {
                revision: view.revision,
                values: fields,
                output: None,
                confirm_remove: vec![],
            }
        )
        .error
        .is_some()
    );
    assert_eq!(before, std::fs::read(&path).unwrap());
}

#[test]
fn daemon_replacement_preserves_one_fakeip_journal_and_cached_mappings() {
    let (_dir, path) = fixture();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("[dns]", "[dns]\nfake_ip_store=\"restart-fakeip.db\"");
    std::fs::write(&path, &text).unwrap();
    let candidate = path.with_file_name("replacement.toml");
    std::fs::write(&candidate, text).unwrap();
    let credentials: passgo_core::client::TokenProvider = Arc::new(|_| Some("11".repeat(32)));
    let original = Client::from_file_with_credentials(&path, credentials.clone()).unwrap();
    let ip = original.fake_ip.allocate("cached.invalid", true).unwrap();
    assert!(Client::from_file_with_credentials(&candidate, credentials).is_err());
    let replacement = original.replacement_from_file(&candidate).unwrap();
    assert!(Arc::ptr_eq(&original.fake_ip, &replacement.fake_ip));
    drop(original);
    assert_eq!(
        replacement.fake_ip.reverse(ip).as_deref(),
        Some("cached.invalid")
    );
}
#[test]
fn structured_nodes_urltest_first_profile_and_history_restore_are_transactional() {
    let (_dir, path) = fixture();
    let fresh = path.with_file_name("new.toml");
    let v = inspect(&fresh);
    assert_eq!(v.revision, "absent");
    let mut fields = values(&v);
    fields.insert("nodes.0.host".into(), "192.0.2.7".into());
    fields.insert("url_test.enabled".into(), "true".into());
    fields.insert(
        "url_test.url".into(),
        "https://example.invalid/health".into(),
    );
    let response = call(
        &fresh,
        Action::Save {
            revision: v.revision,
            values: fields,
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(
        ClientConfig::load(&fresh).unwrap().nodes[0].host,
        "192.0.2.7"
    );
    let first = std::fs::read(&fresh).unwrap();
    let history_dir = fresh.with_file_name("new.toml.passgo-history");
    std::fs::create_dir(&history_dir).unwrap();
    std::fs::write(history_dir.join(".pending"), b"interrupted write").unwrap();
    for index in 0..12 {
        let v = inspect(&fresh);
        let mut fields = values(&v);
        fields.insert("nodes.0.port".into(), (5000 + index).to_string());
        assert!(
            call(
                &fresh,
                Action::Save {
                    revision: v.revision,
                    values: fields,
                    output: None,
                    confirm_remove: vec![]
                }
            )
            .error
            .is_none()
        );
    }
    assert!(!history_dir.join(".pending").exists());
    let history = passgo_core::config::history::list(&fresh).unwrap();
    assert_eq!(history.as_array().unwrap().len(), 8);
    let id = history[0]["revision"].as_str().unwrap();
    let preview = passgo_core::config::history::restore(&fresh, id, None).unwrap();
    let read_only = call(
        &fresh,
        Action::Restore {
            revision: id.into(),
            expected_revision: None,
        },
    );
    assert_eq!(read_only.outcome, "read_only");
    assert!(read_only.notice.contains("只读"));
    let before = std::fs::read(&fresh).unwrap();
    assert!(passgo_core::config::history::restore(&fresh, id, Some("stale")).is_err());
    assert_eq!(std::fs::read(&fresh).unwrap(), before);
    assert!(passgo_core::config::history::restore(&fresh, "../escape", None).is_err());
    passgo_core::config::history::restore(&fresh, id, preview["revision"].as_str()).unwrap();
    assert_ne!(std::fs::read(&fresh).unwrap(), before);
    assert_ne!(std::fs::read(&fresh).unwrap(), first);
    let client =
        Client::from_file_with_credentials(&fresh, Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let owned = std::fs::read(&fresh).unwrap();
    let preview = passgo_core::config::history::restore(&fresh, id, None).unwrap();
    let current = preview["revision"].as_str().unwrap();
    assert_eq!(current, inspect(&fresh).revision);
    assert!(passgo_core::config::history::restore(&fresh, id, Some(current)).is_err());
    assert_eq!(std::fs::read(&fresh).unwrap(), owned);
    drop(client);
}

#[test]
fn large_lists_pages_sparse_save_and_chunked_backup_round_trip() {
    let (_dir, path) = fixture();
    let mut config = ClientConfig::load(&path).unwrap();
    config.control = Some(if cfg!(windows) {
        r"\\.\pipe\passgo-editor-pages".into()
    } else {
        path.with_extension("sock").to_string_lossy().into_owned()
    });
    let label = "a".repeat(60);
    config.dns.as_mut().unwrap().real_ip_domains = (0..400)
        .map(|i| format!("{i}.{label}.{label}.{label}.invalid"))
        .collect();
    std::fs::write(&path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let complete = |action| {
        passgo_control::profile::transfer::exchange(action, |a| Ok(call(&path, a))).unwrap()
    };
    let first = inspect(&path);
    assert_eq!(first.control, config.control);
    assert!(first.total > first.fields.len());
    let view = complete(Action::Inspect {}).profile.unwrap();
    assert_eq!(view.control, config.control);
    assert_eq!(view.total, view.fields.len());
    assert!(
        view.fields
            .iter()
            .filter(|f| f.input == "lines")
            .all(|f| f.value.len() <= 4096)
    );
    let overlay = BTreeMap::from([("dns.cache_capacity".into(), "42".into())]);
    let saved = complete(Action::Save {
        revision: view.revision.clone(),
        values: overlay,
        output: None,
        confirm_remove: vec![],
    });
    assert!(saved.error.is_none());
    let current = saved.profile.unwrap();
    assert_eq!(current.control, config.control);
    assert_ne!(current.revision, view.revision);
    let loaded = ClientConfig::load(&path).unwrap();
    assert_eq!(
        loaded.dns.as_ref().unwrap().real_ip_domains,
        config.dns.unwrap().real_ip_domains
    );
    assert_eq!(loaded.dns.as_ref().unwrap().cache_capacity, 42);
    // Whole-form requests exceeding the wire bound remain rejected; UIs submit overlays.
    let response = complete(Action::Save {
        revision: current.revision.clone(),
        values: values(&current),
        output: None,
        confirm_remove: vec![],
    });
    // A large whole-form request is deliberately rejected at the wire limit.
    assert!(response.error.is_some());
    let backup = export_backup(&path).explanation.unwrap();
    let bytes = backup["text"].as_str().unwrap().as_bytes();
    assert!(bytes.len() > 65536);
    use sha2::{Digest, Sha256};
    assert_eq!(backup["sha256"], hex::encode(Sha256::digest(bytes)));
    assert!(passgo_core::config::import::preview(&path, bytes).is_ok());
    assert_eq!(
        call(
            &path,
            Action::InspectPage {
                revision: view.revision,
                offset: first.fields.len()
            }
        )
        .error
        .as_deref(),
        Some("PROFILE_CONFLICT")
    );
    assert_eq!(
        call(
            &path,
            Action::ExportChunk {
                revision: Some("stale".into()),
                offset: 8192
            }
        )
        .error
        .as_deref(),
        Some("PROFILE_CONFLICT")
    );
}

#[test]
fn save_response_is_bounded_before_mutating_large_node_forms() {
    let (_dir, path) = fixture();
    let mut config = ClientConfig::load(&path).unwrap();
    let template = config.nodes[0].clone();
    config.nodes = (0..14)
        .map(|i| {
            let mut n = template.clone();
            n.name = format!("node{i}");
            n.ca_file = Some(format!("{}.pem", "trust".repeat(580)).into());
            n
        })
        .collect();
    std::fs::write(&path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let view =
        passgo_control::profile::transfer::exchange(Action::Inspect {}, |a| Ok(call(&path, a)))
            .unwrap()
            .profile
            .unwrap();
    let values = BTreeMap::from([
        ("nodes.14.name".into(), "added".into()),
        ("nodes.14.host".into(), "127.0.0.3".into()),
        ("nodes.14.server_name".into(), "localhost".into()),
        ("nodes.14.token_env".into(), "ADDED_TOKEN".into()),
    ]);
    for output in [Some(path.with_file_name("copy.toml")), None] {
        let response = call(
            &path,
            Action::Save {
                revision: view.revision.clone(),
                values: values.clone(),
                output: output.as_ref().map(|p| p.to_string_lossy().into_owned()),
                confirm_remove: vec![],
            },
        );
        assert!(response.error.is_none(), "{:?}", response.error);
        let saved = response.profile.unwrap();
        let target = output.as_deref().unwrap_or(&path);
        assert_eq!(saved.revision, inspect(target).revision);
        assert_eq!(ClientConfig::load(target).unwrap().nodes.len(), 15);
        assert!(saved.total > saved.fields.len());
    }
}

#[test]
fn node_removal_and_reordering_validate_references_transactionally() {
    let (_dir, path) = fixture();
    let move_node = call(
        &path,
        Action::Save {
            revision: inspect(&path).revision,
            values: BTreeMap::from([("nodes.1.move_to".into(), "1".into())]),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(move_node.error.is_none());
    assert_eq!(ClientConfig::load(&path).unwrap().nodes[0].name, "two");
    let rule = call(
        &path,
        Action::PutRule {
            revision: inspect(&path).revision,
            kind: passgo_control::profile::rules::Kind::Route,
            index: None,
            document: serde_json::json!({"name":"pin","action":"proxy","node":"two","domains":["example.invalid"]}),
            output: None,
        },
    );
    assert!(rule.error.is_none());
    let before = std::fs::read(&path).unwrap();
    let removal = |index| {
        call(
            &path,
            Action::Save {
                revision: inspect(&path).revision,
                values: BTreeMap::from([(format!("nodes.{index}.remove"), "true".into())]),
                output: None,
                confirm_remove: vec![],
            },
        )
    };
    assert!(removal(0).error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(removal(1).error.is_none());
    assert_eq!(ClientConfig::load(&path).unwrap().nodes.len(), 1);
}

#[test]
fn oversized_readback_rejects_save_without_changing_source_or_creating_copy() {
    let (_dir, path) = fixture();
    let mut config = ClientConfig::load(&path).unwrap();
    config.nodes[0].ca_file = Some(format!("{}.pem", "a".repeat(50000)).into());
    let bytes = toml::to_string_pretty(&config).unwrap().into_bytes();
    std::fs::write(&path, &bytes).unwrap();
    use sha2::{Digest, Sha256};
    let revision = hex::encode(Sha256::digest(&bytes));
    let copy = path.with_file_name("copy.toml");
    for output in [None, Some(copy.to_string_lossy().into_owned())] {
        let response = call(
            &path,
            Action::Save {
                revision: revision.clone(),
                values: BTreeMap::from([("dns.cache_capacity".into(), "42".into())]),
                output,
                confirm_remove: vec![],
            },
        );
        assert_eq!(response.error.as_deref(), Some("PROFILE_TOO_LARGE"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(!copy.exists());
    }
}

#[test]
fn four_hundred_domains_can_be_saved_without_changes() {
    let (_dir, path) = fixture();
    let mut config = ClientConfig::load(&path).unwrap();
    let domains: Vec<_> = (0..400)
        .map(|i| format!("host-{i:04}.example.invalid"))
        .collect();
    config.dns.as_mut().unwrap().real_ip_domains = domains.clone();
    std::fs::write(&path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let view = inspect(&path);
    let response = call(
        &path,
        Action::Save {
            revision: view.revision.clone(),
            values: values(&view),
            output: None,
            confirm_remove: vec![],
        },
    );
    assert!(response.error.is_none());
    assert_eq!(
        ClientConfig::load(&path)
            .unwrap()
            .dns
            .unwrap()
            .real_ip_domains,
        domains
    );
}

#[test]
fn invalid_field_points_to_schema_key_without_echoing_input_or_mutating_file() {
    let (_dir, path) = fixture();
    let before = std::fs::read(&path).unwrap();
    let revision = call(&path, Action::Inspect {}).profile.unwrap().revision;
    for key in [
        "nodes.1.port",
        "dns.direct_resolver",
        "tun.mtu",
        "tun.enabled",
    ] {
        let response = call(
            &path,
            Action::Save {
                revision: revision.clone(),
                values: BTreeMap::from([(key.into(), "SECRET-INVALID-INPUT".into())]),
                output: None,
                confirm_remove: vec![],
            },
        );
        let error = response.error.unwrap();
        assert!(error.contains(key), "{error}");
        assert!(!error.contains("SECRET-INVALID-INPUT"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn node_impact_precedes_validation_and_outcomes_support_read_only_verification() {
    let (_dir, path) = fixture();
    let mut config = ClientConfig::load(&path).unwrap();
    config.rules = toml::from_str::<ClientConfig>(&format!(
        "{}\n[[rules]]\nname='reference'\naction='proxy'\nnode='one'\n",
        std::fs::read_to_string(&path).unwrap()
    ))
    .unwrap()
    .rules;
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let view = inspect(&path);
    let original = std::fs::read(&path).unwrap();
    let response = call(
        &path,
        Action::Preview {
            revision: view.revision.clone(),
            values: BTreeMap::from([("nodes.0.remove".into(), "true".into())]),
            confirm_remove: vec![],
        },
    );
    assert_eq!(response.outcome, "validation_failed");
    let p = response.explanation.unwrap();
    assert_eq!(p["valid"], false);
    assert!(p["impact"].as_str().unwrap().contains("规则引用 1 条"));
    let result = call(
        &path,
        Action::Save {
            revision: view.revision.clone(),
            values: BTreeMap::from([("tun.mtu".into(), "100".into())]),
            confirm_remove: vec![],
            output: None,
        },
    );
    assert_eq!(result.outcome, "not_committed");
    assert_eq!(result.error_field.as_deref(), Some("tun.mtu"));
    assert_eq!(
        call(
            &path,
            Action::Verify {
                revision: view.revision
            }
        )
        .explanation
        .unwrap()["unchanged"],
        true
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
}
#[test]
fn private_drafts_are_bounded_revision_bound_expiring_and_never_apply() {
    let (_dir, path) = fixture();
    let view = inspect(&path);
    let original = std::fs::read(&path).unwrap();
    let changes = BTreeMap::from([("tun.mtu".into(), "invalid-but-recoverable".into())]);
    let response = call(
        &path,
        Action::SaveDraft {
            revision: view.revision.clone(),
            values: changes.clone(),
        },
    );
    assert_eq!(response.outcome, "draft_saved");
    let read = call(&path, Action::ReadDraft {}).explanation.unwrap();
    assert_eq!(read["values"]["tun.mtu"], "invalid-but-recoverable");
    assert_eq!(read["stale"], false);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let bad = call(
        &path,
        Action::SaveDraft {
            revision: view.revision.clone(),
            values: BTreeMap::from([("secret-token".into(), "never-persist".into())]),
        },
    );
    assert!(bad.error.is_some());
    std::fs::write(
        &path,
        format!(
            "{}\n# external edit",
            String::from_utf8(original.clone()).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(
        call(&path, Action::ReadDraft {}).explanation.unwrap()["stale"],
        true
    );
    let draft = path.with_file_name("client.toml.draft");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&draft).unwrap()).unwrap();
    value["saved_at"] = 0.into();
    std::fs::write(&draft, serde_json::to_vec(&value).unwrap()).unwrap();
    let expired = call(&path, Action::ReadDraft {}).explanation.unwrap();
    assert_eq!(expired["state"], "expired");
    assert!(expired.get("values").is_none());
    assert_eq!(call(&path, Action::ClearDraft {}).outcome, "draft_cleared");
    assert!(!draft.exists());
    let rule = passgo_control::profile::RuleDraft {
        kind: passgo_control::profile::rules::Kind::Route,
        index: None,
        document: serde_json::json!({"name":"draft","action":"reject"}),
        selection: vec![],
    };
    assert!(
        call(
            &path,
            Action::SaveRuleDraft {
                revision: view.revision,
                rule,
                values: BTreeMap::from([("name".into(), "uncommitted-rule-input".into())])
            }
        )
        .error
        .is_none()
    );
    assert_eq!(
        call(&path, Action::ReadRuleDraft {}).explanation.unwrap()["rule"]["document"]["name"],
        "draft"
    );
    assert_eq!(
        call(&path, Action::ReadRuleDraft {}).explanation.unwrap()["values"]["name"],
        "uncommitted-rule-input"
    );
    assert_eq!(
        call(&path, Action::ReadDraft {}).explanation.unwrap()["state"],
        "absent"
    );
}
