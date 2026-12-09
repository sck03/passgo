//! Flat, bounded selection policies; all groups use the same runtime and pools.
use super::{ClientConfig, Strategy};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub const MAX_GROUPS: usize = 8;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeGroup {
    pub name: String,
    #[serde(rename = "type")]
    pub strategy: Strategy,
    pub proxies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}
impl NodeGroup {
    pub fn members<'a>(&'a self, config: &'a ClientConfig) -> Vec<&'a super::Node> {
        let selected = self.selected.as_ref().or_else(|| self.proxies.first());
        self.proxies
            .iter()
            .filter(|name| self.strategy != Strategy::Manual || Some(*name) == selected)
            .filter_map(|name| config.nodes.iter().find(|node| node.name == *name))
            .collect()
    }
}
pub fn reserved(name: &str) -> bool {
    matches!(name, "DIRECT" | "REJECT" | "PROXY") || name.contains([',', '/', '\n', '\r'])
}
pub(super) fn validate(config: &ClientConfig) -> Result<()> {
    if config.proxy_groups.len() > MAX_GROUPS {
        return Err(Error::Config("too many proxy groups"));
    }
    for (index, group) in config.proxy_groups.iter().enumerate() {
        if group.name.trim() != group.name
            || group.name.is_empty()
            || group.name.len() > 64
            || group.name.chars().any(char::is_control)
            || reserved(&group.name)
            || group.proxies.is_empty()
            || group.proxies.len() > 16
            || config.nodes.iter().any(|node| node.name == group.name)
            || config.proxy_groups[..index]
                .iter()
                .any(|old| old.name == group.name)
        {
            return Err(Error::Config("invalid/duplicate proxy group"));
        }
        for (index, name) in group.proxies.iter().enumerate() {
            if group.proxies[..index].contains(name)
                || !config.nodes.iter().any(|node| &node.name == name)
            {
                return Err(Error::Config(
                    "proxy groups require unique, existing node names; nested groups are unsupported",
                ));
            }
        }
        if (group.strategy != Strategy::Manual && group.selected.is_some())
            || group
                .selected
                .as_ref()
                .is_some_and(|name| !group.proxies.contains(name))
        {
            return Err(Error::Config("selected member is not in proxy group"));
        }
    }
    Ok(())
}
