//! User-initiated, out-of-band profile bootstrap. Stage inert text for review.
use crate::Result;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
    time::Duration,
};
const MAX: usize = 1024 * 1024;
fn source(input: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(input.trim()).map_err(|_| "invalid subscription URL")?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("expected an HTTPS URL without user info or fragment".into());
    }
    Ok(url)
}
fn stage(output: &Path, data: &[u8]) -> Result<()> {
    if output
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("toml"))
    {
        return Err("choose a new TOML file".into());
    }
    if data.len() > MAX
        || std::str::from_utf8(data)
            .ok()
            .and_then(|s| toml::from_str::<passgo_core::config::ClientConfig>(s).ok())
            .is_none()
    {
        return Err("invalid PassGo subscription format".into());
    }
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
    let client = client_builder().build()?;
    download(&client, source(&input)?, output).await
}
fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
}
async fn download(http: &reqwest::Client, url: reqwest::Url, output: &Path) -> Result<()> {
    let mut response = http
        .get(url)
        .send()
        .await
        .map_err(|_| "subscription unavailable")?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > MAX as u64)
    {
        return Err("subscription refused or too large".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "subscription interrupted")?
    {
        if chunk.len() > MAX - bytes.len() {
            return Err("subscription too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    stage(output, &bytes)
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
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
        let tls = ServerConfig::builder()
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
        let data = include_bytes!("../../../examples/client.toml");
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
        let server = tokio::spawn(async move {
            for status in [0, 302, 200] {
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
        download(&client, url, &path).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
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
        let data = include_bytes!("../../../examples/client.toml");
        stage(&path, data).unwrap();
        assert!(stage(&path, data).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), data);
        std::fs::remove_file(path).unwrap();
    }
}
