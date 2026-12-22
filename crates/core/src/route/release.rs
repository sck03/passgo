//! Download one immutable published pair; compilation remains an offline tool.
use super::{
    catalogs::Packs,
    update::{download_with_progress, release_http},
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    published_at: String,
    draft: bool,
    prerelease: bool,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub tag: String,
    pub published_at: u64,
}
impl Publication {
    pub fn validate(&self) -> Result<()> {
        self.validate_metadata()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Config("system clock"))?
            .as_secs();
        if self.published_at > now.saturating_add(86400)
            || now.saturating_sub(self.published_at) > 183 * 86400
        {
            return Err(Error::Config("rule publication expired or from the future"));
        }
        Ok(())
    }
    pub(super) fn validate_metadata(&self) -> Result<()> {
        if self.tag.is_empty()
            || self.tag.len() > 96
            || self.published_at == 0
            || !self
                .tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(Error::Config("invalid rule publication"));
        }
        Ok(())
    }
}
pub struct PublishedPacks {
    pub sites: Vec<u8>,
    pub ip: Vec<u8>,
    pub publication: Option<Publication>,
}
#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    format: String,
    packages: BTreeMap<String, Package>,
}
#[derive(Deserialize)]
struct Package {
    sha256: String,
    bytes: usize,
}
fn verify(manifest: &Manifest, name: &str, bytes: &[u8]) -> Result<()> {
    let package = manifest
        .packages
        .get(name)
        .ok_or(Error::Config("release package missing"))?;
    if manifest.schema != 1
        || manifest.format != "PGC1/PGR1"
        || manifest.packages.len() != 2
        || bytes.len() != package.bytes
        || hex::encode(Sha256::digest(bytes)) != package.sha256
    {
        return Err(Error::Config("release manifest/checksum mismatch"));
    }
    Ok(())
}
pub async fn fetch_packs(proxy: Option<&str>) -> Result<PublishedPacks> {
    fetch_packs_with_progress(proxy, None).await
}
pub async fn fetch_packs_with_progress(
    proxy: Option<&str>,
    observer: Option<crate::download::Observer>,
) -> Result<PublishedPacks> {
    tokio::time::timeout(super::update::RULE_UPDATE_TIMEOUT, fetch(proxy, observer))
        .await
        .map_err(|_| Error::Config("rule release timed out"))?
}
pub async fn fetch_configured_packs(
    proxy: Option<&str>,
    settings: &super::update::Settings,
    current: (&[u8], &[u8]),
    observer: Option<crate::download::Observer>,
) -> Result<PublishedPacks> {
    tokio::time::timeout(super::update::RULE_UPDATE_TIMEOUT, async {
        if let Some(url) = settings.source_url.as_deref() {
            let url = crate::subscription::source_without_pin(url)?;
            let http = super::update::custom_http(proxy)?;
            fetch_custom(&http, url.as_str(), settings.verify_sha256, observer).await
        } else if settings.sites_url.is_some() || settings.ip_url.is_some() {
            let http = super::update::custom_http(proxy)?;
            let sites = fetch_direct(
                &http,
                settings.sites_url.as_deref(),
                settings.sites_sha256.as_deref(),
                settings.verify_sha256,
                current.0,
                observer.clone(),
            )
            .await?;
            let ip = fetch_direct(
                &http,
                settings.ip_url.as_deref(),
                settings.ip_sha256.as_deref(),
                settings.verify_sha256,
                current.1,
                observer,
            )
            .await?;
            Packs::decode(sites.clone(), ip.clone())?;
            Ok(PublishedPacks {
                sites,
                ip,
                publication: None,
            })
        } else {
            fetch(proxy, observer).await
        }
    })
    .await
    .map_err(|_| Error::Config("rule release timed out"))?
}
#[derive(Deserialize)]
struct CustomManifest {
    packages: BTreeMap<String, CustomPackage>,
}
#[derive(Deserialize)]
struct CustomPackage {
    url: Option<String>,
    sha256: Option<String>,
}
fn custom_manifest(bytes: &[u8]) -> Result<CustomManifest> {
    let manifest: CustomManifest =
        serde_json::from_slice(bytes).map_err(|_| Error::Config("invalid custom rule manifest"))?;
    if manifest.packages.len() > 16
        || !["sites.pgr", "ip.pgr"]
            .iter()
            .all(|name| manifest.packages.contains_key(*name))
    {
        return Err(Error::Config(
            "custom source requires one PGC1/PGR1 package pair",
        ));
    }
    for package in manifest.packages.values() {
        if let Some(url) = &package.url {
            crate::subscription::source_without_pin(url)?;
        }
    }
    Ok(manifest)
}
async fn fetch_direct(
    http: &reqwest::Client,
    url: Option<&str>,
    hash: Option<&str>,
    strict: bool,
    current: &[u8],
    observer: Option<crate::download::Observer>,
) -> Result<Vec<u8>> {
    let Some(url) = url else {
        return Ok(current.to_vec());
    };
    crate::subscription::source_without_pin(url)?;
    if strict
        && !hash.is_some_and(|h| {
            h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(Error::Config("custom SHA-256 missing or malformed"));
    }
    let bytes =
        download_with_progress(http, url, passgo_rules::catalog::MAX_CATALOG, observer).await?;
    if strict && hash.is_none_or(|h| hex::encode(Sha256::digest(&bytes)) != h) {
        return Err(Error::Config("custom SHA-256 mismatch or missing"));
    }
    Ok(bytes)
}
async fn fetch_custom(
    http: &reqwest::Client,
    url: &str,
    strict: bool,
    observer: Option<crate::download::Observer>,
) -> Result<PublishedPacks> {
    let manifest =
        custom_manifest(&download_with_progress(http, url, 1024 * 1024, observer.clone()).await?)?;
    let site = &manifest.packages["sites.pgr"];
    let address = &manifest.packages["ip.pgr"];
    let base = crate::subscription::source_without_pin(url)?;
    let endpoint = |p: &CustomPackage, name: &str| -> Result<String> {
        let value = match &p.url {
            Some(url) => url.clone(),
            None => base
                .join(name)
                .map_err(|_| Error::Config("custom package URL invalid"))?
                .to_string(),
        };
        crate::subscription::source_without_pin(&value)?;
        Ok(value)
    };
    let sites = fetch_direct(
        http,
        Some(&endpoint(site, "sites.pgr")?),
        site.sha256.as_deref(),
        strict,
        &[],
        observer.clone(),
    )
    .await?;
    let ip = fetch_direct(
        http,
        Some(&endpoint(address, "ip.pgr")?),
        address.sha256.as_deref(),
        strict,
        &[],
        observer,
    )
    .await?;
    Packs::decode(sites.clone(), ip.clone())?;
    Ok(PublishedPacks {
        sites,
        ip,
        publication: None,
    })
}
async fn fetch(
    proxy: Option<&str>,
    observer: Option<crate::download::Observer>,
) -> Result<PublishedPacks> {
    let http = release_http(proxy)?;
    let latest = download_with_progress(
        &http,
        "https://api.github.com/repos/sck03/pgr/releases/latest",
        262_144,
        observer.clone(),
    )
    .await?;
    let release: Release =
        serde_json::from_slice(&latest).map_err(|_| Error::Config("invalid rule release"))?;
    if release.draft
        || release.prerelease
        || release.tag_name.is_empty()
        || release.tag_name.len() > 96
        || !release
            .tag_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Config("invalid rule release tag"));
    }
    let base = format!(
        "https://github.com/sck03/pgr/releases/download/{}/",
        release.tag_name
    );
    let manifest: Manifest = serde_json::from_slice(
        &download_with_progress(
            &http,
            &(base.clone() + "manifest.json"),
            1024 * 1024,
            observer.clone(),
        )
        .await?,
    )
    .map_err(|_| Error::Config("invalid release manifest"))?;
    let sites = download_with_progress(
        &http,
        &(base.clone() + "sites.pgr"),
        passgo_rules::catalog::MAX_CATALOG,
        observer.clone(),
    )
    .await?;
    let ip = download_with_progress(
        &http,
        &(base + "ip.pgr"),
        passgo_rules::catalog::MAX_CATALOG,
        observer,
    )
    .await?;
    verify(&manifest, "sites.pgr", &sites)?;
    verify(&manifest, "ip.pgr", &ip)?;
    Packs::decode(sites.clone(), ip.clone())?;
    let published_at = time::OffsetDateTime::parse(
        &release.published_at,
        &time::format_description::well_known::Rfc3339,
    )
    .ok()
    .and_then(|date| u64::try_from(date.unix_timestamp()).ok())
    .ok_or(Error::Config("invalid release publication time"))?;
    let publication = Publication {
        tag: release.tag_name,
        published_at,
    };
    publication.validate()?;
    Ok(PublishedPacks {
        sites,
        ip,
        publication: Some(publication),
    })
}
#[cfg(test)]
#[path = "release_tests.rs"]
mod custom_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_version_incomplete_and_mixed_pairs() {
        let mut manifest = Manifest {
            schema: 1,
            format: "PGC1/PGR1".into(),
            packages: BTreeMap::from([
                (
                    "sites.pgr".into(),
                    Package {
                        sha256: hex::encode(Sha256::digest(b"sites")),
                        bytes: 5,
                    },
                ),
                (
                    "ip.pgr".into(),
                    Package {
                        sha256: hex::encode(Sha256::digest(b"ip")),
                        bytes: 2,
                    },
                ),
            ]),
        };
        assert!(verify(&manifest, "sites.pgr", b"sites").is_ok());
        assert!(verify(&manifest, "ip.pgr", b"ip").is_ok());
        assert!(verify(&manifest, "ip.pgr", b"v2").is_err());
        manifest.schema = 2;
        assert!(verify(&manifest, "sites.pgr", b"sites").is_err());
        manifest.schema = 1;
        manifest.packages.remove("ip.pgr");
        assert!(verify(&manifest, "sites.pgr", b"sites").is_err());
    }
}
