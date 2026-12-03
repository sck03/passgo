use super::update::{download, head, http, raw};
use crate::{Error, Result};
use passgo_rules::{
    Document, Format, Metadata, Origin,
    catalog::{self, Group, Kind},
    import, upstream,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
#[derive(Deserialize)]
struct Source {
    repo: String,
    branch: String,
    revision: String,
    license: String,
    license_sha256: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    files: Vec<FileHash>,
}
#[derive(Deserialize)]
struct FileHash {
    #[serde(default)]
    path: String,
    #[serde(default)]
    asn: Option<u32>,
    sha256: String,
}
#[derive(Deserialize)]
struct Lock {
    sites: Source,
    countries: Source,
    asn: Source,
    cn: Source,
}
struct Input {
    data: Vec<u8>,
    origin: Origin,
}
impl Source {
    async fn revision(&self, http: &reqwest::Client, pinned: bool) -> Result<String> {
        let revision = if pinned {
            self.revision.clone()
        } else {
            head(http, &self.repo, &self.branch).await?
        };
        let license = download(http, &raw(&self.repo, &revision, "LICENSE"), 32_768).await?;
        if hex::encode(Sha256::digest(&license)) != self.license_sha256 {
            return Err(Error::Config("upstream license changed; review required"));
        }
        Ok(revision)
    }
    async fn fetch(
        &self,
        http: &reqwest::Client,
        revision: &str,
        path: Option<&str>,
        pinned: bool,
    ) -> Result<Input> {
        let url = path
            .map(|p| raw(&self.repo, revision, p))
            .unwrap_or_else(|| {
                format!(
                    "https://codeload.github.com/{}/tar.gz/{revision}",
                    self.repo
                )
            });
        let data = download(
            http,
            &url,
            if path.is_none() {
                catalog::MAX_CATALOG
            } else {
                passgo_rules::MAX_BYTES
            },
        )
        .await?;
        let sha256 = hex::encode(Sha256::digest(&data));
        if pinned {
            let expected = if let Some(path) = path {
                &self
                    .files
                    .iter()
                    .find(|f| {
                        f.path == path
                            || f.asn
                                .is_some_and(|n| format!("as/{n}/aggregated.json") == path)
                    })
                    .ok_or(Error::Config("source file not pinned"))?
                    .sha256
            } else {
                &self.sha256
            };
            if sha256 != *expected {
                return Err(Error::Config("upstream checksum mismatch"));
            }
        }
        Ok(Input {
            data,
            origin: Origin {
                url,
                revision: revision.into(),
                sha256,
                license: self.license.clone(),
            },
        })
    }
}
/// Fetch, verify and convert both catalogs. No subprocesses or downloaded code run.
pub async fn fetch_packs(pinned: bool, proxy: Option<&str>) -> Result<(Vec<u8>, Vec<u8>)> {
    tokio::time::timeout(Duration::from_secs(120), fetch(pinned, proxy))
        .await
        .map_err(|_| Error::Config("rule update timed out"))?
}
async fn fetch(pinned: bool, proxy: Option<&str>) -> Result<(Vec<u8>, Vec<u8>)> {
    let sources: Lock = serde_json::from_str(include_str!(
        "../../../../assets/rules/catalog-sources.lock.json"
    ))
    .map_err(|_| Error::Config("source lock"))?;
    let http = http(proxy)?;
    let sites_rev = sources.sites.revision(&http, pinned).await?;
    let ip_rev = sources.countries.revision(&http, pinned).await?;
    let asn_rev = sources.asn.revision(&http, pinned).await?;
    let cn_rev = sources.cn.revision(&http, pinned).await?;
    let sites = sources.sites.fetch(&http, &sites_rev, None, pinned).await?;
    let ip = sources
        .countries
        .fetch(&http, &ip_rev, None, pinned)
        .await?;
    let cn = sources
        .cn
        .fetch(
            &http,
            &cn_rev,
            Some("accelerated-domains.china.conf"),
            pinned,
        )
        .await?;
    let mut asns = Vec::new();
    for (name, asn) in [("apple", 714), ("microsoft", 8075), ("tencent", 45090)] {
        let input = sources
            .asn
            .fetch(
                &http,
                &asn_rev,
                Some(&format!("as/{asn}/aggregated.json")),
                pinned,
            )
            .await?;
        asns.push((name, asn, input));
    }
    tokio::task::spawn_blocking(move || -> Result<_> {
        let site_bytes = upstream::sites(
            &upstream::archive(&sites.data, "data/")?,
            import(&cn.data, Format::Dnsmasq)?,
            Metadata {
                name: "sites".into(),
                sources: vec![sites.origin, cn.origin],
            },
        )?;
        let mut groups = upstream::countries(&upstream::archive(&ip.data, "country/")?)?;
        let mut metadata = Metadata {
            name: "ip".into(),
            sources: vec![ip.origin],
        };
        for (name, asn, input) in asns {
            metadata.sources.push(input.origin);
            groups.insert(
                format!("asn-{asn}"),
                Group {
                    document: upstream::asn(&input.data, asn)?,
                    includes: vec![],
                },
            );
            groups.insert(
                name.into(),
                Group {
                    document: Document::default(),
                    includes: vec![format!("asn-{asn}")],
                },
            );
        }
        Ok((site_bytes, catalog::compile(Kind::Ip, metadata, groups)?))
    })
    .await
    .map_err(|_| Error::Cancelled)?
}
