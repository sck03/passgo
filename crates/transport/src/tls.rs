use crate::{Error, Result};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use std::{io::BufReader, sync::Arc};
/// Import only bounded public X.509 certificates. Never accept a private key,
/// an empty trust store, or ignored text surrounding PEM objects.
pub fn import_certificate(bytes: &[u8]) -> Result<Vec<u8>> {
    use base64::Engine;
    if bytes.is_empty() || bytes.len() > 16384 {
        return Err(Error::Tls);
    }
    let certs = if bytes.starts_with(b"-----") || bytes.first().is_some_and(u8::is_ascii_whitespace)
    {
        let mut text = std::str::from_utf8(bytes).map_err(|_| Error::Tls)?.trim();
        let mut result = Vec::new();
        const END: &str = "-----END CERTIFICATE-----";
        while !text.is_empty() {
            if !text.starts_with("-----BEGIN CERTIFICATE-----") || result.len() == 16 {
                return Err(Error::Tls);
            }
            let end = text.find(END).ok_or(Error::Tls)? + END.len();
            let mut parsed = certificates(&text.as_bytes()[..end])?;
            if parsed.len() != 1 {
                return Err(Error::Tls);
            }
            result.push(parsed.remove(0));
            text = text[end..].trim();
        }
        result
    } else {
        vec![CertificateDer::from(bytes.to_vec())]
    };
    let mut roots = RootCertStore::empty();
    let mut pem = String::new();
    for cert in certs {
        roots.add(cert.clone()).map_err(|_| Error::Tls)?;
        pem.push_str("-----BEGIN CERTIFICATE-----\n");
        let encoded = base64::engine::general_purpose::STANDARD.encode(cert.as_ref());
        for line in encoded.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).map_err(|_| Error::Tls)?);
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
    }
    if roots.is_empty() {
        return Err(Error::Tls);
    }
    Ok(pem.into_bytes())
}
pub fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    rustls_pemfile::certs(&mut BufReader::new(pem))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|_| Error::Tls)
}
pub fn private_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>> {
    rustls_pemfile::private_key(&mut BufReader::new(pem))
        .map_err(|_| Error::Tls)?
        .ok_or(Error::Tls)
}
pub fn client(ca: Option<&[u8]>, alpn: &[u8]) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    if let Some(ca) = ca {
        for cert in certificates(ca)? {
            roots.add(cert).map_err(|_| Error::Tls)?;
        }
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Tls)?
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.enable_early_data = false;
    config.alpn_protocols = vec![alpn.to_vec()];
    Ok(Arc::new(config))
}
pub fn server(cert: &[u8], key: &[u8], alpn: &[u8]) -> Result<Arc<ServerConfig>> {
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Tls)?
            .with_no_client_auth()
            .with_single_cert(certificates(cert)?, private_key(key)?)
            .map_err(|_| Error::Tls)?;
    config.max_early_data_size = 0;
    config.alpn_protocols = vec![alpn.to_vec()];
    Ok(Arc::new(config))
}
