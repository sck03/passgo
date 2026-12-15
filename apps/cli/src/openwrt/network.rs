//! Bounded, read-only host checks. Failure is handled by the independent supervisor.
use super::super::Result;
use crate::router::device;
use sha2::{Digest, Sha256};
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
    capture_digest: String,
    links: BTreeMap<String, u32>,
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
        let capture_digest = super::read(&state.join("capture.sha256"), 65)?
            .trim()
            .to_owned();
        if capture_digest.len() != 64
            || !capture_digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        let links = links(&super::read(&state.join("links"), 1024)?)?;
        if !device(&tun) || !links.contains_key(&tun) {
            return Err("INTERFACE_CHANGED".into());
        }
        Ok(Self {
            state: state.into(),
            sysfs: sysfs.into(),
            tag,
            tun,
            capture_digest,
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
        // Some OpenWrt nft builds cannot list a chain and a different table in one call.
        let forward = command("nft", &["-s", "list", "chain", "inet", "fw4", "forward"])
            .await
            .map_err(|_| "FW4_RULES_CHANGED")?;
        if !forward_intact(&forward, &self.tun, &self.tag) {
            return Err("FW4_RULES_CHANGED".into());
        }
        let capture = command("nft", &["-s", "list", "table", "inet", "passgo_capture"])
            .await
            .map_err(|_| "CAPTURE_OWNERSHIP_CHANGED")?;
        if !capture_intact(&capture, &self.tag, &self.capture_digest) {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        for family in ["-4", "-6"] {
            let routes = command("ip", &[family, "route", "show", "table", "20391"])
                .await
                .map_err(|_| "TUN_ROUTE_MISSING")?;
            if !only_owned_default_route(&routes, &self.tun, family == "-6") {
                return Err("TUN_ROUTE_MISSING".into());
            }
        }
        policy().await
    }
    pub(super) async fn direct_stats(&self) -> Option<serde_json::Value> {
        self.interfaces().ok()?;
        let table = command("nft", &["list", "table", "inet", "passgo_capture"])
            .await
            .ok()?;
        direct_stats(&table, &self.tag)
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
fn direct_stats(text: &str, owner: &str) -> Option<serde_json::Value> {
    let tag = format!("comment \"{owner}\"");
    let mut lines = text.lines().map(str::trim);
    if lines.next()? != "table inet passgo_capture {" || lines.next()? != tag {
        return None;
    }
    let mut families = serde_json::Map::new();
    while let Some(line) = lines.next() {
        let key = match line {
            "counter pg_direct4 {" => "IPv4",
            "counter pg_direct6 {" => "IPv6",
            _ => continue,
        };
        let mut fields = lines.next()?.split_whitespace();
        if fields.next()? != "packets" {
            return None;
        }
        let packets = fields.next()?.parse::<u64>().ok()?;
        if fields.next()? != "bytes" {
            return None;
        }
        let bytes = fields.next()?.parse::<u64>().ok()?;
        if fields.next().is_some() || lines.next()? != "}" || families.contains_key(key) {
            return None;
        }
        // Preserve u64 precision through rpcd and JavaScript.
        families.insert(
            key.into(),
            serde_json::json!({"packets":packets.to_string(),"bytes":bytes.to_string()}),
        );
    }
    Some(serde_json::Value::Object(families))
}
fn forward_intact(text: &str, tun: &str, owner: &str) -> bool {
    let expected = [
        format!(
            "meta mark & 0xff000000 == 0x39000000 oifname \"{tun}\" accept comment \"{owner}\""
        ),
        format!("iifname \"{tun}\" ct state established,related accept comment \"{owner}\""),
    ];
    let mut found = [false; 2];
    let mut owned_lines = 0;
    let tag = format!("comment \"{owner}\"");
    for line in text.lines() {
        let Some(rule) = without_handle(line) else {
            return false;
        };
        if !rule.contains(owner) {
            continue;
        }
        let normalized = rule.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized.contains(&tag) {
            continue;
        }
        owned_lines += 1;
        let Some(index) = expected.iter().position(|expected| *expected == normalized) else {
            return false;
        };
        if found[index] {
            return false;
        }
        found[index] = true;
    }
    owned_lines == 2 && found.into_iter().all(|present| present)
}
fn capture_intact(text: &str, owner: &str, expected_digest: &str) -> bool {
    let owner_comment = format!("comment \"{owner}\"");
    text.lines()
        .filter(|line| line.trim() == owner_comment)
        .count()
        == 1
        && hex::encode(Sha256::digest(text.as_bytes())) == expected_digest
}
fn without_handle(line: &str) -> Option<&str> {
    match line.split_once(" # handle ") {
        Some((rule, handle))
            if !handle.is_empty() && handle.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(rule)
        }
        Some(_) => None,
        None => Some(line),
    }
}
fn only_owned_default_route(text: &str, tun: &str, ipv6: bool) -> bool {
    let mut routes = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(route) = routes.next() else {
        return false;
    };
    if routes.next().is_some() {
        return false;
    }
    let mut fields = route.split_whitespace();
    if fields.next() != Some("default") {
        return false;
    }
    let mut seen = 0u8;
    while let Some(key) = fields.next() {
        let bit = match (key, fields.next()) {
            ("dev", Some(name)) if name == tun => 1,
            ("proto", Some("242")) => 2,
            ("scope", Some("link")) => 4,
            ("metric", Some("1024")) if ipv6 => 8,
            ("pref", Some("medium")) if ipv6 => 16,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen & 3 == 3
}
fn exact_policy(text: &str) -> bool {
    text.split_whitespace().eq(POLICY.split_whitespace())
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
