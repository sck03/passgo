#![allow(clippy::unwrap_used)]
mod support;
use passgo_core::subscription::{Published, TEMPLATES};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
async fn subscription_uses_verified_https_and_rotation_revokes_old_urls() {
    let f = support::Fixture::new(false).await;
    let secret = rand::random::<[u8; 32]>();
    let profiles = TEMPLATES
        .into_iter()
        .map(|name| {
            (
                name.to_string(),
                format!("# {name}\n{}", "# bounded export\n".repeat(900)),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut config = f.server_config.clone();
    config.subscription = Some(Published {
        device_id: "integration".into(),
        token_sha256: hex::encode(Sha256::digest(secret)),
        profiles: profiles.clone(),
    });
    // Exercise the same file boundary as publishing and restarting a VPS.
    // A reload from memory alone cannot catch normalization of export names.
    for (file, content) in [
        ("server.toml", toml::to_string_pretty(&config).unwrap()),
        ("server.yaml", serde_yaml_ng::to_string(&config).unwrap()),
    ] {
        let path = f.ca.with_file_name(file);
        std::fs::write(&path, content).unwrap();
        let loaded = passgo_core::config::ServerConfig::load(&path);
        std::fs::remove_file(path).unwrap();
        config = loaded.unwrap();
        assert_eq!(config.subscription.as_ref().unwrap().profiles, profiles);
    }
    f.server.server.reload(config.clone()).unwrap();
    let address = f.server.addresses[0];
    let root = format!(
        "https://localhost:{}/subscription/{}",
        address.port(),
        hex::encode(secret)
    );
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .no_proxy()
        .https_only(true)
        .resolve("localhost", address)
        .add_root_certificate(
            reqwest::Certificate::from_pem(&std::fs::read(&f.ca).unwrap()).unwrap(),
        )
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for name in TEMPLATES {
        let response = http.get(format!("{root}/{name}")).send().await.unwrap();
        assert_eq!(response.version(), reqwest::Version::HTTP_2);
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["referrer-policy"], "no-referrer");
        assert_eq!(response.text().await.unwrap(), profiles[name]);
    }
    for path in [
        format!("{root}/missing.yaml"),
        format!("{root}/desktop.yaml?extra=1"),
        format!("{root}/../desktop.yaml"),
        format!(
            "https://localhost:{}/subscription/{}/desktop.yaml",
            address.port(),
            "0".repeat(64)
        ),
    ] {
        assert_eq!(
            http.get(path).send().await.unwrap().status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        http.post(format!("{root}/desktop.yaml"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.get(format!("{root}/desktop.yaml"))
            .body("unexpected")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    // A fresh client cannot bootstrap trust from the very document it is downloading.
    assert!(
        passgo_core::subscription::bootstrap(&format!("{root}/desktop.yaml"))
            .await
            .is_err()
    );
    let pem = std::fs::read(&f.ca).unwrap();
    let pin = passgo_transport::tls::certificate_pin(&pem).unwrap();
    let pinned_url = format!("{root}/desktop.yaml#pin-sha256={pin}");
    assert_eq!(
        passgo_core::subscription::bootstrap(&pinned_url)
            .await
            .unwrap(),
        profiles["desktop.yaml"].as_bytes()
    );
    assert!(
        passgo_core::subscription::bootstrap(&format!(
            "{root}/desktop.yaml#pin-sha256={}",
            "0".repeat(64)
        ))
        .await
        .is_err()
    );
    assert!(
        passgo_transport::tls::verify_public_certificate(
            &std::fs::read(&f.ca).unwrap(),
            "localhost"
        )
        .is_err()
    );
    config.subscription.as_mut().unwrap().token_sha256 = hex::encode(Sha256::digest([7u8; 32]));
    f.server.server.reload(config.clone()).unwrap();
    assert_eq!(
        http.get(format!("{root}/desktop.yaml"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    config.subscription = None;
    config.devices.clear();
    f.server.server.reload(config).unwrap();
    let new_url = format!(
        "https://localhost:{}/subscription/{}/desktop.yaml",
        address.port(),
        hex::encode([7u8; 32])
    );
    assert_eq!(
        http.get(new_url).send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    f.server.shutdown().await;
}

#[test]
fn published_profiles_are_bounded_and_require_an_authorized_device() {
    let mut published = Published {
        device_id: "device".into(),
        token_sha256: hex::encode([0u8; 32]),
        profiles: TEMPLATES
            .into_iter()
            .map(|name| (name.into(), "proxies: []\n".into()))
            .collect(),
    };
    published.validate().unwrap();
    published
        .profiles
        .insert("desktop.yaml".into(), "x".repeat(16 * 1024 + 1));
    assert!(published.validate().is_err());
    published
        .profiles
        .insert("desktop.yaml".into(), "x".repeat(16 * 1024));
    published.validate().unwrap();
    published.profiles.insert("extra.yaml".into(), "x".into());
    assert!(published.validate().is_err());
    published.profiles.remove("extra.yaml");
    let config: passgo_core::config::ServerConfig = serde_json::from_value(serde_json::json!({
        "listen":["127.0.0.1:24443"], "certificate":"unused", "private_key":"unused", "devices":[], "subscription":published
    })).unwrap();
    assert!(config.validate().is_err());
}
