//! Bounded, read-only host checks. Failure is handled by the independent supervisor.
use super::super::Result;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::AsyncReadExt;
const POLICY: &str = "12010: from all fwmark 0x39000000/0xff000000 lookup 20391 proto 242";
const MAX_OUTPUT: u64 = 256 * 1024;
pub(super) struct Network {
    state: PathBuf,
    sysfs: PathBuf,
    tag: String,
    tun: String,
    links: BTreeMap<String, u32>,
}
fn device(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
fn links(text: &str) -> Result<BTreeMap<String, u32>> {
    let mut links = BTreeMap::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2 || !device(fields[0]) {
            return Err("INTERFACE_CHANGED".into());
        }
        let index = fields[1]
            .parse::<u32>()
            .ok()
            .filter(|n| *n != 0)
            .ok_or("INTERFACE_CHANGED")?;
        if links.len() >= 9 || links.insert(fields[0].into(), index).is_some() {
            return Err("INTERFACE_CHANGED".into());
        }
    }
    if links.is_empty() {
        return Err("INTERFACE_CHANGED".into());
    }
    Ok(links)
}
impl Network {
    pub(super) fn load(state: &Path, sysfs: &Path) -> Result<Self> {
        let tag = super::read(&state.join("owner"), 64)?.trim().to_owned();
        if tag.len() != 39
            || !tag.starts_with("passgo-")
            || !tag[7..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        let tun = super::read(&state.join("tun"), 32)?.trim().to_owned();
        let links = links(&super::read(&state.join("links"), 1024)?)?;
        if !device(&tun) || !links.contains_key(&tun) {
            return Err("INTERFACE_CHANGED".into());
        }
        Ok(Self {
            state: state.into(),
            sysfs: sysfs.into(),
            tag,
            tun,
            links,
        })
    }
    fn interfaces(&self) -> Result<()> {
        if super::read(&self.state.join("owner"), 64)?.trim() != self.tag {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        for (name, index) in &self.links {
            let current = super::read(&self.sysfs.join(name).join("ifindex"), 32)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
            if current != Some(*index) {
                return Err("INTERFACE_CHANGED".into());
            }
        }
        Ok(())
    }
    pub(super) async fn check(&self) -> Result<()> {
        self.interfaces()?;
        let comment = format!("comment \"{}\"", self.tag);
        let forward = command("nft", &["list", "chain", "inet", "fw4", "forward"])
            .await
            .map_err(|_| "FW4_RULES_CHANGED")?;
        if !forward_intact(&forward, &comment) {
            return Err("FW4_RULES_CHANGED".into());
        }
        let capture = command("nft", &["list", "table", "inet", "passgo_capture"])
            .await
            .map_err(|_| "CAPTURE_OWNERSHIP_CHANGED")?;
        if !capture.contains(&comment) {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        for family in ["-4", "-6"] {
            let routes = command(
                "ip",
                &[family, "route", "show", "table", "20391", "proto", "242"],
            )
            .await
            .map_err(|_| "TUN_ROUTE_MISSING")?;
            if !has_route(&routes, &self.tun) {
                return Err("TUN_ROUTE_MISSING".into());
            }
        }
        policy().await
    }
    pub(super) fn record_failure(&self, reason: &str) {
        if !matches!(
            reason,
            "INTERFACE_CHANGED"
                | "FW4_RULES_CHANGED"
                | "CAPTURE_OWNERSHIP_CHANGED"
                | "TUN_ROUTE_MISSING"
                | "POLICY_RULE_CHANGED"
                | "OWNERSHIP_CHECK_TIMEOUT"
        ) {
            return;
        }
        // Never truncate an unexpected file/link left by another owner.
        use std::io::Write;
        let temp = self.state.join("last_failure.new");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            if file.write_all(reason.as_bytes()).is_ok() {
                drop(file);
                let _ = std::fs::rename(&temp, self.state.join("last_failure"));
            }
            let _ = std::fs::remove_file(temp);
        }
    }
}
fn forward_intact(text: &str, comment: &str) -> bool {
    text.lines().filter(|line| line.contains(comment)).count() == 2
}
fn has_route(text: &str, tun: &str) -> bool {
    text.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("default") && words.next() == Some("dev") && words.next() == Some(tun)
    })
}
fn exact_policy(text: &str) -> bool {
    text.split_whitespace().collect::<Vec<_>>().join(" ") == POLICY
}
pub(super) async fn policy() -> Result<()> {
    for family in ["-4", "-6"] {
        let text = command(
            "ip",
            &[
                family, "-o", "-N", "-d", "rule", "show", "priority", "12010",
            ],
        )
        .await
        .map_err(|_| "POLICY_RULE_CHANGED")?;
        if !exact_policy(&text) {
            return Err("POLICY_RULE_CHANGED".into());
        }
    }
    Ok(())
}
async fn command(path: &str, args: &[&str]) -> Result<String> {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut child = tokio::process::Command::new(path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or("missing command output")?
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err("OpenWrt command output exceeds limit".into());
        }
        if !child.wait().await?.success() {
            return Err("OpenWrt read-only command failed".into());
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(String::from_utf8(bytes)?)
    })
    .await?
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
