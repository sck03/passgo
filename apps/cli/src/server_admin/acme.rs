//! Pure Rust ACME with bounded HTTPS and an owned HTTP-01 challenge.
use super::{Manager, Result, files};
use bytes::Bytes;
use http_body_util::BodyExt;
use instant_acme::{
    Account, AuthorizationStatus, ChallengeType, Identifier, LetsEncrypt, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub email: String,
    pub webroot: Option<PathBuf>,
    #[serde(default)]
    pub dns: Option<super::acme_dns::Settings>,
}

pub(super) fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub(super) fn validate(domain: &str, email: &str) -> Result<()> {
    if domain.len() > 253
        || !domain.contains('.')
        || domain.parse::<std::net::IpAddr>().is_ok()
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || email.len() > 254
        || !email.contains('@')
        || email
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("ACME 需要有效域名和邮箱；不支持 IP/通配符证书".into());
    }
    Ok(())
}

struct Http(reqwest::Client);
impl instant_acme::HttpClient for Http {
    fn request(
        &self,
        request: http::Request<instant_acme::BodyWrapper<Bytes>>,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = std::result::Result<instant_acme::BytesResponse, instant_acme::Error>,
                > + Send,
        >,
    > {
        let client = self.0.clone();
        Box::pin(async move {
            let operation = async {
                let (parts, body) = request.into_parts();
                let url = reqwest::Url::parse(&parts.uri.to_string())
                    .map_err(|e| instant_acme::Error::Other(Box::new(e)))?;
                if url.scheme() != "https"
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || !url
                        .host_str()
                        .is_some_and(|h| h.ends_with(".api.letsencrypt.org"))
                {
                    return Err("untrusted ACME endpoint".into());
                }
                let body = body
                    .collect()
                    .await
                    .expect("infallible request body")
                    .to_bytes();
                if body.len() > 16384 {
                    return Err("ACME request limit".into());
                }
                let mut response = client
                    .request(parts.method, url)
                    .headers(parts.headers)
                    .body(body)
                    .send()
                    .await
                    .map_err(|e| instant_acme::Error::Other(Box::new(e)))?;
                if response.content_length().is_some_and(|n| n > 65536) {
                    return Err("ACME response limit".into());
                }
                let mut builder = http::Response::builder().status(response.status());
                *builder.headers_mut().ok_or("response headers")? = response.headers().clone();
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|e| instant_acme::Error::Other(Box::new(e)))?
                {
                    if chunk.len() > 65536 - bytes.len() {
                        return Err("ACME response limit".into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let (parts, _) = builder.body(())?.into_parts();
                Ok(instant_acme::BytesResponse {
                    parts,
                    body: Box::new(Bytes::from(bytes)),
                })
            };
            tokio::time::timeout(Duration::from_secs(20), operation)
                .await
                .map_err(|_| instant_acme::Error::from("ACME HTTP timeout"))?
        })
    }
}

/// Remove only the exact challenge file we created; cancellation drops this owner.
struct ChallengeFile {
    path: PathBuf,
    bytes: Vec<u8>,
}
impl Drop for ChallengeFile {
    fn drop(&mut self) {
        if files::read(&self.path, 1024).is_ok_and(|b| b == self.bytes) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
fn challenge_file(root: &Path, token: &str, value: &str) -> Result<ChallengeFile> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if !root.is_absolute() || !root.is_dir() || root.ancestors().any(Path::is_symlink) {
        return Err("webroot 必须是现有无符号链接的绝对目录".into());
    }
    let folder = root.join(".well-known/acme-challenge");
    if folder.ancestors().any(Path::is_symlink) {
        return Err("challenge symlink refused".into());
    }
    for directory in [root.join(".well-known"), folder.clone()] {
        match std::fs::create_dir(&directory) {
            Ok(()) => files::mode(&directory, 0o755)?,
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && directory.is_dir()
                    && !directory.is_symlink() => {}
            Err(error) => return Err(error.into()),
        }
    }
    let path = folder.join(token);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&path)?;
    file.write_all(value.as_bytes())?;
    file.sync_all()?;
    files::mode(&path, 0o644)?;
    Ok(ChallengeFile {
        path,
        bytes: value.as_bytes().to_vec(),
    })
}

async fn serve(mut socket: tokio::net::TcpStream, token: &str, value: &str) -> Result<()> {
    let mut request = [0u8; 4096];
    let mut count = 0;
    loop {
        if count == request.len() {
            return Err("challenge header limit".into());
        }
        let n = socket.read(&mut request[count..]).await?;
        if n == 0 {
            return Ok(());
        }
        count += n;
        if request[..count].windows(4).any(|b| b == b"\r\n\r\n") {
            break;
        }
    }
    let wanted = format!("GET /.well-known/acme-challenge/{token} HTTP/1.");
    let matched = request[..count].starts_with(wanted.as_bytes());
    let body = if matched { value } else { "not found" };
    let status = if matched { "200 OK" } else { "404 Not Found" };
    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await?;
    socket.shutdown().await?;
    Ok(())
}

fn listeners(port: u16) -> Result<Vec<tokio::net::TcpListener>> {
    let mut listeners = Vec::new();
    for address in [format!("0.0.0.0:{port}"), format!("[::]:{port}")] {
        let address: std::net::SocketAddr = address.parse()?;
        let socket = socket2::Socket::new(
            socket2::Domain::for_address(address),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        );
        let socket = match socket {
            Ok(socket) => socket,
            Err(error) if matches!(error.raw_os_error(), Some(97 | 99 | 93)) => continue,
            Err(error) => return Err(error.into()),
        };
        if address.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        if let Err(error) = socket.bind(&address.into()) {
            if matches!(error.raw_os_error(), Some(97 | 99 | 93)) {
                continue;
            }
            return Err(error.into());
        }
        socket.listen(16)?;
        socket.set_nonblocking(true)?;
        listeners.push(tokio::net::TcpListener::from_std(socket.into())?);
    }
    if listeners.is_empty() {
        return Err("HTTP challenge listener unavailable".into());
    }
    Ok(listeners)
}
async fn accept(
    listeners: &[tokio::net::TcpListener],
) -> std::io::Result<(tokio::net::TcpStream, std::net::SocketAddr)> {
    if listeners.len() == 2 {
        tokio::select! { result = listeners[0].accept() => result, result = listeners[1].accept() => result }
    } else {
        listeners[0].accept().await
    }
}

pub(super) async fn issue(
    manager: &Manager,
    domain: &str,
    settings: &Settings,
) -> Result<(String, String)> {
    validate(domain, &settings.email)?;
    if settings.webroot.is_some() && settings.dns.is_some() {
        return Err("只选择一种 ACME 验证方式".into());
    }
    if let Some(dns) = &settings.dns {
        super::acme_dns::validate(dns)?;
        super::acme_dns::cleanup(manager).await?;
    }
    // Reserve before creating an account/order. Never stop an existing listener.
    let listeners = if settings.webroot.is_none() && settings.dns.is_none() {
        listeners(80).map_err(
            |_| "80 端口不可用；请选择 DNS API 或已提供 HTTP 验证路径的 webroot。既有网站保持运行",
        )?
    } else {
        Vec::new()
    };
    tokio::time::timeout(Duration::from_secs(300), async {
        let directory = manager.config.join("acme");
        if directory.is_symlink() { return Err("ACME account symlink refused".into()); }
        std::fs::create_dir_all(&directory)?;
        files::mode(&directory, 0o700)?;
        let path = directory.join("account.json");
        let http = Http(passgo_core::subscription::public_http_builder()?.redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(20)).build()?);
        let builder = Account::builder_with_http(Box::new(http));
        let account = if path.try_exists()? {
            builder.from_credentials(serde_json::from_slice(&files::read(&path, 16384)?)?).await?
        } else {
            let contact = format!("mailto:{}", settings.email);
            let (account, credentials) = builder.create(&NewAccount { contact: &[contact.as_str()], terms_of_service_agreed: true, only_return_existing: false }, LetsEncrypt::Production.url().to_owned(), None).await?;
            files::atomic(&path, &serde_json::to_vec(&credentials)?, 0o600)?;
            account
        };
        let ids = [Identifier::Dns(domain.to_owned())];
        let mut order = account.new_order(&NewOrder::new(&ids)).await?;
        let policy = RetryPolicy::new().timeout(Duration::from_secs(120));
        let mut response = None;
        let mut challenge_owner = None;
        {
            let mut authorizations = order.authorizations();
            let mut count = 0;
            while let Some(result) = authorizations.next().await {
                count += 1;
                if count > 1 { return Err("ACME single-identifier order limit".into()); }
                let mut authorization = result?;
                if authorization.status == AuthorizationStatus::Valid { continue; }
                if authorization.status != AuthorizationStatus::Pending { return Err("ACME authorization failed".into()); }
                let mut challenge = authorization.challenge(if settings.dns.is_some() { ChallengeType::Dns01 } else { ChallengeType::Http01 }).ok_or("requested ACME challenge unavailable")?;
                let token = challenge.token.clone();
                let value = challenge.key_authorization().as_str().to_owned();
                if token.len() > 256 || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) || value.len() > 1024 { return Err("ACME challenge limit".into()); }
                challenge_owner = settings.webroot.as_ref().map(|root| challenge_file(root, &token, &value)).transpose()?;
                if let Some(dns) = &settings.dns {
                    super::acme_dns::present(manager, dns, domain, challenge.key_authorization().dns_value()).await?;
                    if matches!(dns, super::acme_dns::Settings::Cloudflare { .. }) { tokio::time::sleep(Duration::from_secs(30)).await; }
                }
                challenge.set_ready().await?;
                response = Some((token, value));
            }
        }
        let ready = {
            let verification = order.poll_ready(&policy);
            tokio::pin!(verification);
            let mut tasks = tokio::task::JoinSet::new();
            let result = loop {
                tokio::select! {
                    result = &mut verification => break result,
                    accepted = accept(&listeners), if !listeners.is_empty() && response.is_some() && tasks.len() < 8 => {
                        let (socket, _) = accepted?;
                        let (token, value) = response.as_ref().expect("guarded response").clone();
                        tasks.spawn(async move { let _ = tokio::time::timeout(Duration::from_secs(3), serve(socket, &token, &value)).await; });
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            };
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            result
        };
        drop(challenge_owner);
        if settings.dns.is_some() { super::acme_dns::cleanup(manager).await?; }
        if ready? != OrderStatus::Ready { return Err("ACME order failed".into()); }
        let key = order.finalize().await?;
        let certificate = order.poll_certificate(&policy).await?;
        if key.len() > 16384 || certificate.len() > 8192 { return Err("ACME certificate limit".into()); }
        passgo_transport::tls::server(certificate.as_bytes(), key.as_bytes(), b"h2")?;
        Ok((certificate, key))
    }).await.map_err(|_| "ACME 超时；未改变已保存证书")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn fragmented_http_challenge_is_bounded_and_checks_the_exact_token() {
        for (path, expected) in [
            ("/.well-known/acme-challenge/known", "200 OK"),
            ("/.well-known/acme-challenge/wrong", "404 Not Found"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listener");
            let address = listener.local_addr().expect("address");
            let task = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.expect("accept");
                serve(socket, "known", "proof").await.expect("serve");
            });
            let mut socket = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect");
            let request = format!("GET {path} HTTP/1.1\r\nHost: test.invalid\r\n\r\n");
            for bytes in request.as_bytes().chunks(3) {
                socket.write_all(bytes).await.expect("short chunk");
            }
            let mut response = String::new();
            socket
                .read_to_string(&mut response)
                .await
                .expect("response");
            assert!(response.contains(expected));
            task.await.expect("join");
        }
    }
    #[test]
    fn reject_invalid_domain_and_email_before_any_order() {
        for domain in [
            "127.0.0.1",
            "*.test.invalid",
            "-test.invalid",
            "test..invalid",
            "bad/invalid",
        ] {
            assert!(validate(domain, "test@example.invalid").is_err());
        }
        assert!(validate("test.invalid", "test@example.invalid\n").is_err());
        assert!(validate("test.invalid", "test@example.invalid").is_ok());
    }
    #[test]
    fn webroot_preserves_foreign_files_and_cleans_only_its_challenge() {
        const CHILD: &str = "PASSGO_WEBROOT_UMASK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", "umask 077; exec \"$1\" --exact server_admin::acme::tests::webroot_preserves_foreign_files_and_cleans_only_its_challenge --nocapture", "passgo-webroot-test"])
                .arg(std::env::current_exe().expect("current test executable"))
                .env(CHILD, "1").status().expect("umask child");
            assert!(status.success());
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("passgo-acme-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).expect("root");
        let owner = challenge_file(&root, "token", "proof").expect("challenge");
        for directory in [
            root.join(".well-known"),
            root.join(".well-known/acme-challenge"),
        ] {
            assert_eq!(
                std::fs::metadata(directory)
                    .expect("public challenge directory")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }
        assert!(challenge_file(&root, "token", "replacement").is_err());
        let path = owner.path.clone();
        drop(owner);
        assert!(!path.exists());
        let owner = challenge_file(&root, "token", "proof").expect("challenge");
        std::fs::write(&owner.path, "foreign").expect("external change");
        drop(owner);
        assert_eq!(
            std::fs::read_to_string(&path).expect("foreign file"),
            "foreign"
        );
        std::fs::remove_dir_all(root).expect("test cleanup");
    }
}
