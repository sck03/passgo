//! User-initiated, out-of-band profile bootstrap. Stage inert text for review.
use crate::Result;
#[cfg(test)]
use std::time::Duration;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};
fn source(input: &str) -> Result<reqwest::Url> {
    Ok(passgo_core::subscription::source(input)?)
}
fn stage(output: &Path, data: &[u8]) -> Result<()> {
    if output.extension().is_none_or(|ext| {
        !["toml", "yaml", "yml"]
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    }) {
        return Err("choose a new YAML or TOML file".into());
    }
    let config = passgo_core::config::document::decode(data)?;
    let text = passgo_core::config::document::encode_for_path(output, &config)?;
    let data = text.as_bytes();
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(output)?;
    if let Err(e) = file.write_all(data).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(output);
        return Err(e.into());
    }
    Ok(())
}
pub async fn fetch(output: &Path) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().take(4097).read_to_string(&mut input)?;
    if input.len() > 4096 {
        return Err("subscription URL too long".into());
    }
    let url = source(&input)?;
    let log = super::daemon::event_log::DownloadLog::new();
    let bytes =
        passgo_core::subscription::bootstrap_with_progress(&input, Some(log.observer.clone()))
            .await;
    log.finish().await;
    let text = passgo_core::config::document::with_source(&bytes?, url.as_str())?;
    stage(output, text.as_bytes())
}
#[cfg(test)]
fn client_builder() -> reqwest::ClientBuilder {
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
}
#[cfg(test)]
async fn download(http: &reqwest::Client, url: reqwest::Url, output: &Path) -> Result<()> {
    let bytes = passgo_core::subscription::download(http, url.clone()).await?;
    let text = passgo_core::config::document::with_source(&bytes, url.as_str())?;
    stage(output, text.as_bytes())
}
pub async fn fetch_import(config: &Path) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().take(4097).read_to_string(&mut input)?;
    let log = super::daemon::event_log::DownloadLog::new();
    let data =
        passgo_core::subscription::bootstrap_with_progress(&input, Some(log.observer.clone()))
            .await;
    log.finish().await;
    let data = data?;
    let text = passgo_core::config::document::with_source(&data, &input)?;
    let response = passgo_core::config::editor::stage_import(config, &text)?;
    let encoded = serde_json::to_vec(&response)?;
    if encoded.len() > passgo_control::profile::MAX_MESSAGE {
        if let Some(upload) = response
            .explanation
            .as_ref()
            .and_then(|e| e["upload"].as_str())
        {
            let _ = passgo_core::config::editor::request(
                config,
                &serde_json::to_vec(&passgo_control::profile::Request {
                    version: 1,
                    action: passgo_control::profile::Action::AbortImport {
                        upload: upload.into(),
                    },
                })?,
            );
        }
        return Err("profile preview exceeds control message limit".into());
    }
    std::io::stdout().write_all(&encoded)?;
    Ok(())
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    const PROFILE: &[u8] = b"listen=['127.0.0.1:1080']\n[[nodes]]\nname='test'\nhost='node.invalid'\nport=443\nserver_name='node.invalid'\ntoken_env='TEST_TOKEN'\n";
    #[tokio::test]
    async fn trusted_loopback_subscription_stages_only_the_successful_response() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        use tokio_rustls::rustls::{
            ServerConfig,
            pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        };
        let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let cert = identity.cert.der().to_vec();
        let tls = ServerConfig::builder_with_provider(std::sync::Arc::new(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                identity.signing_key.serialize_der(),
            )),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = source(&format!(
            "https://{}/profile",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let data = PROFILE;
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
        let server = tokio::spawn(async move {
            for status in [0, 302, 206, 200] {
                let (tcp, _) = listener.accept().await.unwrap();
                let result = acceptor.accept(tcp).await;
                if status == 0 {
                    assert!(result.is_err());
                    continue;
                }
                let mut io = result.unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    header.push(io.read_u8().await.unwrap());
                    assert!(header.len() < 4096);
                }
                io.write_all(format!("HTTP/1.1 {status} Test\r\nLocation: /unexpected\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",data.len()).as_bytes()).await.unwrap();
                io.write_all(data).await.unwrap();
                let _ = io.shutdown().await;
            }
        });
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("tls-subscription-{}.toml", rand::random::<u64>()));
        assert!(
            download(&client_builder().build().unwrap(), url.clone(), &path)
                .await
                .is_err()
        );
        assert!(!path.exists());
        let client = client_builder()
            .add_root_certificate(reqwest::Certificate::from_der(&cert).unwrap())
            .build()
            .unwrap();
        assert!(download(&client, url.clone(), &path).await.is_err());
        assert!(!path.exists());
        assert!(download(&client, url.clone(), &path).await.is_err());
        assert!(!path.exists());
        download(&client, url.clone(), &path).await.unwrap();
        let mut saved =
            passgo_core::config::document::decode(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.profile_source.take().unwrap().url, url.as_str());
        let source = passgo_core::config::document::decode(data).unwrap();
        assert_eq!(
            serde_json::to_value(saved).unwrap(),
            serde_json::to_value(source).unwrap()
        );
        server.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn subscription_requires_https_and_never_edits_an_existing_file() {
        assert!(source("https://example.test/feed?token=example").is_ok());
        for bad in [
            "http://example.test/",
            "file:///example",
            "https://name:pass@example.test/",
            "https://example.test/a#b",
        ] {
            assert!(source(bad).is_err());
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("subscription-{}.toml", rand::random::<u64>()));
        assert!(stage(&path, b"invalid").is_err());
        assert!(!path.exists());
        let data = PROFILE;
        stage(&path, data).unwrap();
        assert!(stage(&path, data).is_err());
        let saved = passgo_core::config::document::decode(&std::fs::read(&path).unwrap()).unwrap();
        let source = passgo_core::config::document::decode(data).unwrap();
        assert_eq!(
            serde_json::to_value(saved).unwrap(),
            serde_json::to_value(source).unwrap()
        );
        std::fs::remove_file(path).unwrap();
    }
}
