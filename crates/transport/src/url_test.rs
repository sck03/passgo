//! A bounded HTTP latency check over a caller-supplied, already authorized tunnel.
use crate::{Error, Result};
use http::Uri;
use passgo_protocol::Target;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProbeUrl {
    uri: Uri,
    target: Target,
    tls: Option<tokio_rustls::TlsConnector>,
}

impl TryFrom<String> for ProbeUrl {
    type Error = Error;
    fn try_from(raw: String) -> Result<Self> {
        if raw.len() > 2048
            || raw.contains(['#', '\\'])
            || raw.bytes().any(|b| !b.is_ascii_graphic())
        {
            return Err(Error::Http);
        }
        let uri = Uri::from_str(&raw).map_err(|_| Error::Http)?;
        let port = match uri.scheme_str() {
            Some("http") => 80,
            Some("https") => 443,
            _ => return Err(Error::Http),
        };
        let authority = uri.authority().ok_or(Error::Http)?;
        let host = authority.host();
        if authority.as_str().contains('@')
            || authority.as_str() != host && authority.port_u16().is_none()
        {
            return Err(Error::Http);
        }
        let host = match host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            Some(ip) if ip.parse::<std::net::Ipv6Addr>().is_ok() => ip,
            Some(_) => return Err(Error::Http),
            None => host,
        };
        let target = Target::new(host, authority.port_u16().unwrap_or(port))?;
        let tls = if uri.scheme_str() == Some("https") {
            let mut tls = crate::tls::client(None, b"http/1.1")?;
            // Reuse roots, but do not share a TLS session ticket across candidate exits.
            std::sync::Arc::make_mut(&mut tls).resumption = rustls::client::Resumption::disabled();
            Some(tokio_rustls::TlsConnector::from(tls))
        } else {
            None
        };
        Ok(Self { uri, target, tls })
    }
}
impl From<ProbeUrl> for String {
    fn from(url: ProbeUrl) -> Self {
        url.uri.to_string()
    }
}
impl ProbeUrl {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub async fn head<S: AsyncRead + AsyncWrite + Unpin>(&self, io: S) -> Result<()> {
        let path = self.uri.path_and_query().map_or("/", |v| v.as_str());
        let authority = self.uri.authority().ok_or(Error::Http)?;
        let request =
            format!("HEAD {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
        if let Some(tls) = &self.tls {
            let name = rustls::pki_types::ServerName::try_from(self.target.host.clone())
                .map_err(|_| Error::Tls)?;
            let mut stream = tls.connect(name, io).await.map_err(|e| match e.kind() {
                std::io::ErrorKind::InvalidData => Error::Tls,
                _ => Error::Io(e),
            })?;
            head(&mut stream, &request).await?;
            // Send TLS close_notify before the caller shuts down the raw tunnel.
            stream.shutdown().await?;
            Ok(())
        } else {
            head(io, &request).await
        }
    }
}

async fn head(mut io: impl AsyncRead + AsyncWrite + Unpin, request: &str) -> Result<()> {
    io.write_all(request.as_bytes()).await?;
    io.flush().await?;
    let mut buffer = [0u8; 4096];
    let mut used: usize = 0;
    while used < buffer.len() {
        let n = io.read(&mut buffer[used..]).await?;
        if n == 0 {
            break;
        }
        let start = used.saturating_sub(3);
        used += n;
        if !buffer[start..used].windows(4).any(|end| end == b"\r\n\r\n") {
            continue;
        }
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut response = httparse::Response::new(&mut headers);
        if response
            .parse(&buffer[..used])
            .map_err(|_| Error::Http)?
            .is_complete()
        {
            return if matches!(response.code, Some(200..=299)) {
                Ok(())
            } else {
                Err(Error::Http)
            };
        }
    }
    Err(Error::Http)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn requires_an_absolute_bounded_url_without_credentials() {
        for raw in [
            "/relative",
            "ftp://host/x",
            "http://user@host/",
            "https://host/#x",
            "http://host:0/",
            "http://host:99999/",
            "http://host:bad/",
            "http://[name]/",
            "http://good/\r\nX: bad",
        ] {
            assert!(ProbeUrl::try_from(raw.to_owned()).is_err(), "{raw:?}");
        }
        assert!(ProbeUrl::try_from(format!("http://test/{}", "x".repeat(2040))).is_err());
        let ipv6 = ProbeUrl::try_from("https://[::1]:8443/x?q=1".to_owned()).unwrap();
        assert_eq!((&*ipv6.target.host, ipv6.target.port), ("::1", 8443));
        assert_eq!(String::from(ipv6), "https://[::1]:8443/x?q=1");
    }

    #[tokio::test]
    async fn checks_complete_bounded_headers_and_does_not_follow_redirects() {
        let url = ProbeUrl::try_from("http://fixture.example/check".to_owned()).unwrap();
        for (response, valid) in [
            ("HTTP/1.1 204 OK\r\n\r\n".to_owned(), true),
            (
                "HTTP/1.1 302 Found\r\nLocation: /other\r\n\r\n".to_owned(),
                false,
            ),
            ("HTTP/1.1 200 OK\r\n".to_owned(), false),
            (
                format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "x".repeat(4096)),
                false,
            ),
        ] {
            let (io, mut peer) = tokio::io::duplex(8192);
            let server = async {
                // Splitting the terminator across reads is a normal stream condition.
                for part in response.as_bytes().chunks(3) {
                    if peer.write_all(part).await.is_err() {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
                let _ = peer.shutdown().await;
            };
            let (result, ()) = tokio::join!(url.head(io), server);
            assert_eq!(result.is_ok(), valid);
        }
    }

    #[tokio::test]
    async fn https_rejects_an_untrusted_loopback_certificate() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let tls = crate::tls::server(
            cert.cert.pem().as_bytes(),
            cert.signing_key.serialize_pem().as_bytes(),
            b"http/1.1",
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = ProbeUrl::try_from(format!("https://localhost:{}/", addr.port())).unwrap();
        let peer = async {
            let (io, _) = listener.accept().await.unwrap();
            tokio_rustls::TlsAcceptor::from(tls).accept(io).await
        };
        let probe = async { client.head(TcpStream::connect(addr).await.unwrap()).await };
        let (result, accepted) = tokio::join!(probe, peer);
        assert!(matches!(result, Err(Error::Tls)));
        assert!(accepted.is_err());
    }

    #[tokio::test]
    async fn https_head_sends_close_notify_before_raw_shutdown() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let tls = crate::tls::server(
            cert.cert.pem().as_bytes(),
            cert.signing_key.serialize_pem().as_bytes(),
            b"http/1.1",
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client =
            ProbeUrl::try_from(format!("https://localhost:{}/check", addr.port())).unwrap();
        client.tls = Some(tokio_rustls::TlsConnector::from(
            crate::tls::client(Some(cert.cert.pem().as_bytes()), b"http/1.1").unwrap(),
        ));

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let peer = async {
                let (io, _) = listener.accept().await.unwrap();
                let mut io = tokio_rustls::TlsAcceptor::from(tls)
                    .accept(io)
                    .await
                    .unwrap();
                let mut request = [0u8; 512];
                let mut used = 0;
                while !request[..used].ends_with(b"\r\n\r\n") {
                    assert!(used < request.len(), "HEAD request exceeds fixture bound");
                    let read = io.read(&mut request[used..]).await.unwrap();
                    assert_ne!(read, 0, "TLS peer closed before complete HEAD request");
                    used += read;
                }
                assert!(request[..used].starts_with(b"HEAD /check HTTP/1.1\r\n"));
                io.write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
                io.flush().await.unwrap();
                io.read(&mut [0u8; 1]).await
            };
            let probe = async {
                let mut io = TcpStream::connect(addr).await.unwrap();
                client.head(&mut io).await.unwrap();
                // Match core's sequence: HEAD borrows the raw tunnel, then it is shut down.
                io.shutdown().await.unwrap();
                io
            };
            let (_io, closed) = tokio::join!(probe, peer);
            let closed = closed.map_err(|error| error.kind());
            assert!(
                matches!(closed, Ok(0)),
                "expected TLS close_notify before raw EOF, received {closed:?}"
            );
        })
        .await
        .expect("HTTPS HEAD and TLS shutdown complete within fixture timeout");
    }
}
