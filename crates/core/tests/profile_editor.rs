#![allow(clippy::unwrap_used)]
use passgo_control::profile::{Action, Request, Response, View};
use passgo_core::{
    client::Client,
    config::{ClientConfig, editor},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

fn fixture() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("editor-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("client.toml");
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
    path
}
fn call(path: &Path, action: Action) -> Response {
    serde_json::from_slice(&editor::request(
        path,
        &serde_json::to_vec(&Request { version: 1, action }).unwrap(),
    ))
    .unwrap()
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
fn editor_validates_complete_groups_and_preserves_unedited_configuration() {
    let path = fixture();
    let before = ClientConfig::load(&path).unwrap();
    let view = inspect(&path);
    let json = serde_json::to_string(&view).unwrap();
    assert!(!json.contains("PRIVATE_NAME"));
    assert!(!json.contains("token_env"));
    let mut fields = values(&view);
    fields.insert("dns.cache_capacity".into(), "42".into());
    fields.insert("tun.mtu".into(), "1400".into());
    assert!(
        call(
            &path,
            Action::Save {
                revision: view.revision.clone(),
                values: fields.clone(),
                output: None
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
                output: None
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
                    output: None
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
    let path = fixture();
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
                output: None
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
    };
    assert!(call(&path, save()).error.is_none());
    assert!(call(&path, save()).error.is_some());
    assert_eq!(original, std::fs::read(&path).unwrap());
    assert!(!client.configuration_changed().unwrap());
}

#[test]
fn private_trust_import_is_bounded_validated_and_scoped_to_one_node() {
    let path = fixture();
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
    let path = fixture();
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
                output: None
            }
        )
        .error
        .is_some()
    );
    assert_eq!(before, std::fs::read(&path).unwrap());
}
