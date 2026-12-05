//! Complete imports use the same lock, CAS and atomic replacement as the daemon.
use super::{ClientConfig, MAX_CONFIG, store};
use crate::{Error, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn destination(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or(Error::Config("PROFILE_IMPORT_PATH"))?
        .canonicalize()?;
    let name = path
        .file_name()
        .ok_or(Error::Config("PROFILE_IMPORT_PATH"))?;
    Ok(parent.join(name))
}
pub fn preview(path: &Path, data: &[u8]) -> Result<serde_json::Value> {
    let path = destination(path)?;
    let config = ClientConfig::parse(
        data,
        path.parent().ok_or(Error::Config("PROFILE_IMPORT_PATH"))?,
    )?;
    let revision = store::revision(&path)?
        .map(hex::encode)
        .unwrap_or_else(|| "absent".into());
    let old = ClientConfig::load(&path).ok();
    let impact = super::impact::compare(old.as_ref(), &config);
    Ok(
        json!({"version":1,"revision":revision,"candidate_sha256":hex::encode(Sha256::digest(data)),
        "nodes":config.nodes.iter().map(|n| &n.name).collect::<Vec<_>>(),"rules":config.rules.len(),
        "dns_rules":config.dns.as_ref().map_or(0, |d| d.rules.len()),"dns":config.dns.is_some(),"tun":config.tun.is_some(),
        "impact":impact,"note":"确认后替换配置；最多保留八份历史配置，凭据和信任文件须单独准备，导入不代表已连接"}),
    )
}
pub fn commit(
    path: &Path,
    data: &[u8],
    expected: &str,
    candidate: &str,
) -> Result<serde_json::Value> {
    if data.len() > MAX_CONFIG || hex::encode(Sha256::digest(data)) != candidate {
        return Err(Error::Config("PROFILE_IMPORT_CHANGED"));
    }
    let path = destination(path)?;
    let _owner = store::acquire_owner(&path)?;
    let current = store::revision(&path)?;
    if current.map(hex::encode).unwrap_or_else(|| "absent".into()) != expected {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let mut result = preview(&path, data)?;
    store::replace(&path, data, current)?;
    result["revision"] = json!(candidate);
    Ok(result)
}
