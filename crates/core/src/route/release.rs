//! Download one immutable published pair; compilation remains an offline tool.
use super::{
    catalogs::Packs,
    update::{download, release_http},
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};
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
    pub publication: Publication,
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
    tokio::time::timeout(Duration::from_secs(90), fetch(proxy))
        .await
        .map_err(|_| Error::Config("rule release timed out"))?
}
async fn fetch(proxy: Option<&str>) -> Result<PublishedPacks> {
    let http = release_http(proxy)?;
    let latest = download(
        &http,
        "https://api.github.com/repos/sck03/pgr/releases/latest",
        262_144,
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
        &download(&http, &(base.clone() + "manifest.json"), 1024 * 1024).await?,
    )
    .map_err(|_| Error::Config("invalid release manifest"))?;
    let sites = download(
        &http,
        &(base.clone() + "sites.pgr"),
        passgo_rules::catalog::MAX_CATALOG,
    )
    .await?;
    let ip = download(
        &http,
        &(base + "ip.pgr"),
        passgo_rules::catalog::MAX_CATALOG,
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
        publication,
    })
}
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
