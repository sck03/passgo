//! Optional management traffic. Forwarding and rule matching never download data.
use crate::{Error, Result};
use passgo_rules::RuleSet;
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default = "cache_dir")]
    pub cache_dir: PathBuf,
    /// Zero disables periodic fetching; manual updates remain available.
    #[serde(default)]
    pub interval_hours: u32,
}
fn cache_dir() -> PathBuf {
    PathBuf::from(".local/rules")
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            cache_dir: cache_dir(),
            interval_hours: 0,
        }
    }
}
impl Settings {
    pub fn resolve(&mut self, root: &Path) -> Result<()> {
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
    client(proxy, false)
}
pub(crate) fn release_http(proxy: Option<&str>) -> Result<reqwest::Client> {
    client(proxy, true)
}
fn client(proxy: Option<&str>, releases: bool) -> Result<reqwest::Client> {
    if passgo_socket::managed() && proxy.is_none() {
        return Err(Error::Config(
            "managed host requires a socks5h proxy for rule updates",
        ));
    }
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(if releases {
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
        .timeout(Duration::from_secs(20))
        .user_agent("PassGo-rule-updater/0.1");
    if let Some(url) = proxy {
        if !url.starts_with("socks5h://") {
            return Err(Error::Config("rule proxy requires socks5h remote DNS"));
        }
        builder = builder
            .proxy(reqwest::Proxy::all(url).map_err(|_| Error::Config("invalid rule proxy"))?);
    }
    builder
        .build()
        .map_err(|_| Error::Config("cannot initialize rule downloader"))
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
    let mut response = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Error::Config("rule source unavailable; retained previous rules"))?;
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(Error::Config("rule download too large"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Error::Config("rule download interrupted"))?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(Error::Config("rule download too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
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
