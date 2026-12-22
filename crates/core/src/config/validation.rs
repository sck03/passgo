//! Structural endpoint and identity validation shared by startup and all editors.
use super::{Device, Error, Result};
use std::collections::HashSet;

pub(super) fn path(path: &str) -> Result<()> {
    if !path.starts_with('/')
        || path.len() > 128
        || path.contains(['?', '#'])
        || path.parse::<http::uri::PathAndQuery>().is_err()
    {
        return Err(Error::ConfigField {
            key: "path".into(),
            reason: "协议端点须为最多 128 字节的有效绝对 HTTP 路径，不含查询或片段",
        });
    }
    Ok(())
}

impl Device {
    pub(crate) fn verifier(&self) -> Result<[u8; 32]> {
        let mut verifier = [0; 32];
        hex::decode_to_slice(&self.token_sha256, &mut verifier)
            .map_err(|_| Error::Config("invalid/duplicate device identity"))?;
        Ok(verifier)
    }
}

pub(super) fn devices(devices: &[Device]) -> Result<()> {
    let mut names = HashSet::with_capacity(devices.len());
    let mut verifiers = HashSet::with_capacity(devices.len());
    for device in devices {
        if device.id.is_empty()
            || device.id.len() > 64
            || device.id.chars().any(char::is_control)
            || !names.insert(device.id.as_str())
            || !verifiers.insert(device.verifier()?)
        {
            return Err(Error::Config("invalid/duplicate device identity"));
        }
    }
    Ok(())
}
