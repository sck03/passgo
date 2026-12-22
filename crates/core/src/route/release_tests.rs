#![allow(clippy::unwrap_used)]
use super::super::update::download;
use super::*;
use passgo_rules::catalog::{self, Group, Kind};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn pair() -> (Vec<u8>, Vec<u8>) {
    let pack = |kind, text: &str| {
        catalog::compile(
            kind,
            passgo_rules::Metadata::default(),
            BTreeMap::from([(
                "sample".into(),
                Group {
                    document: passgo_rules::Document::parse(text.as_bytes()).unwrap(),
                    includes: vec![],
                },
            )]),
        )
        .unwrap()
    };
    (
        pack(Kind::Sites, "version=1\nsuffixes=['self-edited.invalid']"),
        pack(Kind::Ip, "version=1\ncidrs=['192.0.2.0/24']"),
    )
}

#[test]
fn custom_sources_allow_self_edited_data_without_publication_or_external_checksums() {
    let value = serde_json::json!({"publication":"user-defined","packages":{"sites.pgr":{"url":"https://source.invalid/sites.pgr","sha256":"old-user-checksum"},"ip.pgr":{}}});
    assert!(custom_manifest(&serde_json::to_vec(&value).unwrap()).is_ok());
    let mut bad = value.clone();
    bad["packages"]["sites.pgr"]["url"] = serde_json::json!("http://source.invalid/sites.pgr");
    assert!(custom_manifest(&serde_json::to_vec(&bad).unwrap()).is_err());
    bad = value;
    bad["packages"].as_object_mut().unwrap().remove("ip.pgr");
    assert!(custom_manifest(&serde_json::to_vec(&bad).unwrap()).is_err());
    let mut settings = super::super::update::Settings {
        sites_url: Some("https://source.invalid/sites.pgr".into()),
        ..Default::default()
    };
    assert!(settings.resolve(std::path::Path::new(".")).is_ok());
    settings.verify_sha256 = true;
    assert!(settings.resolve(std::path::Path::new(".")).is_err());
    settings.sites_sha256 = Some("0".repeat(64));
    assert!(settings.resolve(std::path::Path::new(".")).is_ok());
}

async fn peer(replies: Vec<Vec<u8>>) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
    peer_with_progress(replies, None).await
}
async fn peer_with_progress(
    replies: Vec<Vec<u8>>,
    delay: Option<Duration>,
) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let certificate = identity.cert.der().to_vec();
    let tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![rustls::pki_types::CertificateDer::from(certificate.clone())],
        rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
            identity.signing_key.serialize_der(),
        )),
    )
    .unwrap();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_der(&certificate).unwrap());
    let http = if delay.is_some() {
        super::super::update::download_timeouts(builder)
    } else {
        builder.timeout(Duration::from_secs(5))
    }
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
        for bytes in replies {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(stream.read_u8().await.unwrap());
                assert!(header.len() < 8192);
            }
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            if let Some(delay) = delay {
                for byte in bytes {
                    tokio::time::sleep(delay).await;
                    stream.write_all(&[byte]).await.unwrap();
                }
            } else {
                stream.write_all(&bytes).await.unwrap();
            }
            let _ = stream.shutdown().await;
        }
    });
    (base, http, task)
}

#[tokio::test]
async fn a_rule_download_with_progress_can_outlast_twenty_seconds() {
    let bytes = b"twenty-one-byte-body!".to_vec();
    assert_eq!(bytes.len(), 21);
    let (base, http, task) =
        peer_with_progress(vec![bytes.clone()], Some(Duration::from_secs(1))).await;
    let started = std::time::Instant::now();
    let result = download(&http, &format!("{base}/sites.pgr"), 1024)
        .await
        .unwrap();
    assert_eq!(result, bytes);
    assert!(started.elapsed() >= Duration::from_secs(20));
    task.await.unwrap();
}

#[tokio::test]
async fn custom_https_download_can_skip_external_pin_but_still_checks_format_and_selected_pins() {
    let (sites, ip) = pair();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("custom-rules-{:016x}", rand::random::<u64>()));
    let original = super::super::catalogs::prepare(&root, &sites, &ip)
        .unwrap()
        .commit()
        .unwrap();
    let original_id = original.id.clone();
    let (base, http, task) = peer(vec![sites.clone()]).await;
    let downloaded = fetch_direct(
        &http,
        Some(&format!("{base}/sites.pgr")),
        Some("outdated"),
        false,
        &[],
        None,
    )
    .await
    .unwrap();
    assert_eq!(downloaded, sites);
    let kept = fetch_direct(&http, None, None, false, &ip, None)
        .await
        .unwrap();
    assert_eq!(kept, ip);
    Packs::decode(downloaded, kept).unwrap();
    task.await.unwrap();
    let (base, http, task) = peer(vec![sites.clone()]).await;
    assert!(
        fetch_direct(
            &http,
            Some(&format!("{base}/sites.pgr")),
            Some(&"0".repeat(64)),
            true,
            &[],
            None,
        )
        .await
        .is_err()
    );
    task.await.unwrap();
    let (base, http, task) = peer(vec![b"<html>not a dataset</html>".to_vec()]).await;
    let bad = fetch_direct(
        &http,
        Some(&format!("{base}/sites.pgr")),
        None,
        false,
        &[],
        None,
    )
    .await
    .unwrap();
    assert!(Packs::decode(bad, ip.clone()).is_err());
    task.await.unwrap();
    assert_eq!(
        super::super::catalogs::Packs::load_current(&root)
            .unwrap()
            .id,
        original_id
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn custom_manifest_uses_relative_package_names_without_release_labels_or_dates() {
    let (sites, ip) = pair();
    let manifest =
        serde_json::to_vec(&serde_json::json!({"packages":{"sites.pgr":{},"ip.pgr":{}}})).unwrap();
    let (base, http, task) = peer(vec![manifest, sites.clone(), ip.clone()]).await;
    let result = fetch_custom(&http, &format!("{base}/manifest.json"), false, None)
        .await
        .unwrap();
    assert_eq!(result.sites, sites);
    assert_eq!(result.ip, ip);
    assert!(result.publication.is_none());
    task.await.unwrap();
}
