//! Optional management traffic. Forwarding and rule matching never download data.
use crate::{Error, Result};
use passgo_rules::RuleSet;
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) const RULE_UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default = "cache_dir")]
    pub cache_dir: PathBuf,
    /// Zero disables periodic fetching; manual updates remain available.
    #[serde(default)]
    pub interval_hours: u32,
    /// Optional custom manifest. Without custom URLs the official release is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sites_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_url: Option<String>,
    #[serde(default)]
    pub verify_sha256: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sites_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_sha256: Option<String>,
}
fn cache_dir() -> PathBuf {
    PathBuf::from(".local/rules")
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            cache_dir: cache_dir(),
            interval_hours: 0,
            source_url: None,
            sites_url: None,
            ip_url: None,
            verify_sha256: false,
            sites_sha256: None,
            ip_sha256: None,
        }
    }
}
impl Settings {
    pub fn resolve(&mut self, root: &Path) -> Result<()> {
        for url in [&self.source_url, &self.sites_url, &self.ip_url]
            .into_iter()
            .flatten()
        {
            crate::subscription::source_without_pin(url)?;
        }
        if self.source_url.is_some() && (self.sites_url.is_some() || self.ip_url.is_some()) {
            return Err(Error::Config(
                "choose direct data URLs or a manifest source",
            ));
        }
        if self.verify_sha256 && self.source_url.is_none() {
            for (url, hash) in [
                (&self.sites_url, &self.sites_sha256),
                (&self.ip_url, &self.ip_sha256),
            ] {
                if url.is_some()
                    && !hash.as_ref().is_some_and(|h| {
                        h.len() == 64
                            && h.bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
                {
                    return Err(Error::Config(
                        "custom SHA-256 verification requires a 64-digit checksum",
                    ));
                }
            }
        }
        if self.interval_hours != 0 && !(6..=8760).contains(&self.interval_hours) {
            return Err(Error::Config(
                "rule update interval must be 0 or 6..8760 hours",
            ));
        }
        if self.cache_dir.as_os_str().is_empty() {
            return Err(Error::Config("rule cache directory is empty"));
        }
        if self.cache_dir.is_relative() {
            self.cache_dir = std::path::absolute(root.join(&self.cache_dir))?;
        }
        Ok(())
    }
}
pub(crate) fn http(proxy: Option<&str>) -> Result<reqwest::Client> {
    client(proxy, Redirects::None)
}
pub(crate) fn release_http(proxy: Option<&str>) -> Result<reqwest::Client> {
    client(proxy, Redirects::Release)
}
pub(crate) fn custom_http(proxy: Option<&str>) -> Result<reqwest::Client> {
    client(proxy, Redirects::Custom)
}
enum Redirects {
    None,
    Release,
    Custom,
}
fn client(proxy: Option<&str>, redirects: Redirects) -> Result<reqwest::Client> {
    if passgo_socket::managed() && proxy.is_none() {
        return Err(Error::Config(
            "managed host requires a socks5h proxy for rule updates",
        ));
    }
    let mut builder = crate::subscription::public_http_builder()?
        .https_only(true)
        .no_proxy()
        .redirect(if matches!(redirects, Redirects::Custom) {
            reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 3
                    || crate::subscription::source_without_pin(attempt.url().as_str()).is_err()
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            })
        } else if matches!(redirects, Redirects::Release) {
            reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 3
                    || attempt.url().scheme() != "https"
                    || attempt.url().host_str() != Some("release-assets.githubusercontent.com")
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            })
        } else {
            reqwest::redirect::Policy::none()
        })
        .connect_timeout(Duration::from_secs(8))
        .user_agent("PassGo-rule-updater/0.1");
    if let Some(url) = proxy {
        if !url.starts_with("socks5h://") {
            return Err(Error::Config("rule proxy requires socks5h remote DNS"));
        }
        builder = builder
            .proxy(reqwest::Proxy::all(url).map_err(|_| Error::Config("invalid rule proxy"))?);
    }
    download_timeouts(builder)
        .build()
        .map_err(|_| Error::Config("cannot initialize rule downloader"))
}
pub(super) fn download_timeouts(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    // Large packs may take longer than 20 seconds while making steady progress.
    // Keep a read-stall bound and a whole-update deadline for the complete pair.
    builder
        .read_timeout(Duration::from_secs(20))
        .timeout(RULE_UPDATE_TIMEOUT)
}
pub(crate) fn raw(repo: &str, rev: &str, path: &str) -> String {
    format!("https://raw.githubusercontent.com/{repo}/{rev}/{path}")
}
pub(crate) async fn head(http: &reqwest::Client, repo: &str, branch: &str) -> Result<String> {
    let bytes = download(
        http,
        &format!("https://api.github.com/repos/{repo}/commits/{branch}"),
        262_144,
    )
    .await?;
    #[derive(Deserialize)]
    struct Commit {
        sha: String,
    }
    let commit: Commit =
        serde_json::from_slice(&bytes).map_err(|_| Error::Config("invalid upstream revision"))?;
    if commit.sha.len() != 40 || !commit.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Config("invalid upstream revision"));
    }
    Ok(commit.sha)
}
pub(crate) async fn download(http: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    download_with_progress(http, url, limit, None).await
}
pub(super) async fn download_with_progress(
    http: &reqwest::Client,
    url: &str,
    limit: usize,
    observer: Option<crate::download::Observer>,
) -> Result<Vec<u8>> {
    let url = crate::subscription::source_without_pin(url)?;
    let resource = match url.path().rsplit('/').next() {
        Some("sites.pgr") => "sites",
        Some("ip.pgr") => "ip",
        Some("manifest.json") => "manifest",
        _ => "metadata",
    };
    crate::download::get(
        http,
        url,
        limit,
        RULE_UPDATE_TIMEOUT,
        false,
        observer,
        resource,
    )
    .await
    .map_err(|failure| {
        Error::Config(match failure {
            crate::download::Failure::Timeout => "rule download timed out",
            crate::download::Failure::Interrupted => "rule download interrupted",
            crate::download::Failure::TooLarge => "rule download too large",
            crate::download::Failure::Incomplete => {
                "rule source did not return a complete response"
            }
            _ => "rule source unavailable; retained previous rules",
        })
    })
}
/// Validate before touching the destination, then replace it with one filesystem rename.
pub fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    prepare(path, bytes)?.commit()
}
pub(crate) struct Prepared {
    tmp: PathBuf,
    destination: PathBuf,
}
impl Prepared {
    pub fn commit(self) -> Result<()> {
        std::fs::rename(&self.tmp, &self.destination)?;
        Ok(())
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}
pub(crate) fn prepare(path: &Path, bytes: &[u8]) -> Result<Prepared> {
    RuleSet::decode(bytes)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".pgr-{}.tmp",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result?;
    Ok(Prepared {
        tmp,
        destination: path.to_path_buf(),
    })
}
