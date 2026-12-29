//! Read-only exports on the existing TLS listener. A separate secret authorizes downloads.
use crate::{Error, Result};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;

pub const TEMPLATES: [&str; 6] = [
    "desktop.yaml",
    "mobile.yaml",
    "openwrt.yaml",
    "nodes.yaml",
    "desktop-linux.yaml",
    "desktop-macos.yaml",
];
pub const MAX_PROFILE: usize = 16 * 1024;

pub(super) fn export_path(path: &str) -> Option<(&str, &str)> {
    let (token, template) = path.strip_prefix("/subscription/")?.split_once('/')?;
    (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())).then_some((token, template))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Published {
    pub device_id: String,
    pub token_sha256: String,
    pub profiles: BTreeMap<String, String>,
}
impl Published {
    /// Older managed servers stored four exports. Derive only the two missing
    /// desktop variants in memory, preserving the original files for rollback.
    pub(crate) fn upgrade_legacy_desktops(&mut self) -> Result<()> {
        let [windows, mobile, router, nodes, linux, macos] = TEMPLATES;
        let legacy = [windows, mobile, router, nodes];
        if self.profiles.len() != legacy.len()
            || !legacy.iter().all(|name| self.profiles.contains_key(*name))
        {
            return Ok(()); // validate() still requires the exact current set.
        }
        let original = &self.profiles[windows];
        if original.len() > MAX_PROFILE {
            return Err(Error::Config("invalid published subscription"));
        }
        let mut desktop = crate::config::document::decode(original.as_bytes())?;
        desktop.control = Some(passgo_control::DESKTOP_UNIX_SOCKET.into());
        let source = desktop.profile_source.take();
        for name in [linux, macos] {
            if let Some(profile) = &source {
                let mut url = super::source(&profile.url)?;
                if !url.path().ends_with("/desktop.yaml") {
                    return Err(Error::Config("invalid legacy desktop subscription source"));
                }
                url.path_segments_mut()
                    .map_err(|_| Error::Config("invalid desktop subscription path"))?
                    .pop()
                    .push(name);
                desktop.profile_source = Some(crate::config::ProfileSource { url: url.into() });
            }
            desktop.validate_fields()?;
            self.profiles
                .insert(name.into(), crate::config::document::encode(&desktop)?);
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.device_id.is_empty()
            || self.device_id.len() > 64
            || hex::decode(&self.token_sha256).map_or(true, |hash| hash.len() != 32)
            || self.profiles.len() != TEMPLATES.len()
            || TEMPLATES.iter().any(|name| {
                self.profiles
                    .get(*name)
                    .is_none_or(|body| body.is_empty() || body.len() > MAX_PROFILE)
            })
        {
            return Err(Error::Config("invalid published subscription"));
        }
        Ok(())
    }
    pub(crate) fn download(&self, path: &str) -> Option<Bytes> {
        let (token, template) = export_path(path)?;
        let token = hex::decode(token).ok()?;
        let expected = hex::decode(&self.token_sha256).ok()?;
        if !bool::from(Sha256::digest(token).as_slice().ct_eq(&expected)) {
            return None;
        }
        self.profiles
            .get(template)
            .map(|body| Bytes::copy_from_slice(body.as_bytes()))
    }
}
