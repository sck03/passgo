//! Complete imports use the same lock, CAS and atomic replacement as the daemon.
use super::{ClientConfig, MAX_CONFIG, store};
use crate::{Error, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(super) fn destination(path: &Path) -> Result<PathBuf> {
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
    let current = store::revision(&path)?;
    let digest = hex::encode(Sha256::digest(data));
    prepare(&path, data, current, &digest).map(|(preview, _)| preview)
}
fn prepare(
    path: &Path,
    data: &[u8],
    current: Option<[u8; 32]>,
    digest: &str,
) -> Result<(serde_json::Value, Option<ClientConfig>)> {
    let root = path.parent().ok_or(Error::Config("PROFILE_IMPORT_PATH"))?;
    let mut raw = super::document::decode(data)?;
    if raw.nodes.len() > 16 || raw.routing.rule_sets.len() > 8 {
        return Err(Error::Config("PROFILE_IMPORT_LIMIT"));
    }
    let dependencies = super::dependencies::inspect(&raw, root);
    let revision = current.map(hex::encode).unwrap_or_else(|| "absent".into());
    let config = match raw.resolve(root) {
        Ok(()) => raw,
        Err(_)
            if dependencies["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["kind"] == "rule_set" && entry["state"] != "present_unverified"
                })
            }) =>
        {
            return Ok((
                json!({"version":1,"valid":false,"revision":revision,
                "candidate_sha256":digest,
                "nodes":raw.nodes.iter().map(|node| &node.name).collect::<Vec<_>>(),
                "rules":raw.rules.len(),"dns_rules":raw.dns.as_ref().map_or(0, |dns| dns.rules.len()),
                "dns":raw.dns.is_some(),"tun":raw.tun.is_some(),"dependencies":dependencies,
                "impact":{"note":format!("未通过校验，不能提交。{}", dependencies["note"].as_str().unwrap_or(""))},
                "validation_error":"PROFILE_DEPENDENCIES_MISSING"}),
                None,
            ));
        }
        Err(error) => return Err(error),
    };
    let old = ClientConfig::load(path).ok();
    let mut impact = super::impact::compare(old.as_ref(), &config);
    impact["note"] = json!(format!(
        "{}\n{}",
        impact["note"].as_str().unwrap_or(""),
        dependencies["note"].as_str().unwrap_or("")
    ));
    Ok((
        json!({"version":1,"valid":true,"revision":revision,"candidate_sha256":digest,
        "nodes":config.nodes.iter().map(|n| &n.name).collect::<Vec<_>>(),"rules":config.rules.len(),
        "dns_rules":config.dns.as_ref().map_or(0, |d| d.rules.len()),"dns":config.dns.is_some(),"tun":config.tun.is_some(),
        "impact":impact,"dependencies":dependencies,"note":"确认后替换配置；最多保留八份历史配置。完整配置可包含节点认证信息，外部文件依赖见检查结果。导入后启动生效"}),
        Some(config),
    ))
}
pub fn commit(
    path: &Path,
    data: &[u8],
    expected: &str,
    candidate: &str,
) -> Result<serde_json::Value> {
    let path = destination(path)?;
    let _owner = store::acquire_owner(&path)?;
    commit_owned(&path, data, expected, candidate)
}
/// Caller owns the destination's configuration lock.
pub(super) fn commit_owned(
    path: &Path,
    data: &[u8],
    expected: &str,
    candidate: &str,
) -> Result<serde_json::Value> {
    if data.len() > MAX_CONFIG || hex::encode(Sha256::digest(data)) != candidate {
        return Err(Error::Config("PROFILE_IMPORT_CHANGED"));
    }
    let current = store::revision(path)?;
    if current.map(hex::encode).unwrap_or_else(|| "absent".into()) != expected {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let (mut result, config) = prepare(path, data, current, candidate)?;
    let config = config.ok_or(Error::Config("PROFILE_DEPENDENCIES_MISSING"))?;
    let text = super::document::encode_for_path(path, &config)?;
    store::replace(path, text.as_bytes(), current)?;
    result["revision"] = json!(hex::encode(Sha256::digest(text.as_bytes())));
    Ok(result)
}
