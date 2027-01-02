//! Resolve *requested* netifd networks or exact device names, never a wildcard.
//! Only validated kernel names enter nft. An incomplete binding is not a plan.
use super::{LIST_LIMIT, device, list};
use crate::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(crate) struct Inventory {
    pub links: BTreeMap<String, Link>,
    pub networks: BTreeMap<String, Network>,
    pub lan: BTreeSet<String>,
    pub wan: BTreeSet<String>,
    pub wan_devices: BTreeSet<String>,
    pub wan_prefixes: BTreeSet<String>,
    pub missing_netifd: bool,
    pub missing_zones: bool,
}

pub(crate) struct Link {
    pub index: u32,
    pub up: bool,
    pub kind: &'static str,
    pub bridge: Option<String>,
    pub carrier: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Network {
    pub device: Option<String>,
    pub up: bool,
    pub protocol: String,
}

#[derive(Default)]
pub(crate) struct Selection {
    pub devices: BTreeSet<String>,
    pub waiting: Vec<String>,
    pub summary: String,
}

pub(crate) fn logical(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 80
        && name != "loopback"
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn usable(name: &str, tun: &str) -> bool {
    device(name) && name != tun && name != "lo"
}

impl Inventory {
    fn automatic(&self) -> Result<Vec<String>> {
        // Never substitute a fallback for a configured, but temporarily down, LAN.
        if self.networks.contains_key("lan") || self.lan.is_empty() {
            return Ok(vec!["@lan".into()]);
        }
        if self.lan.len() > LIST_LIMIT || self.lan.iter().any(|name| !logical(name)) {
            return Err("LAN selection ambiguous".into());
        }
        // IPv4 and IPv6 networks may both designate the same bridge. Resolve
        // all of them before deciding whether there is exactly one ingress.
        Ok(self.lan.iter().map(|name| format!("@{name}")).collect())
    }

    fn uplink(&self, name: &str) -> bool {
        matches!(name, "wan" | "wan6" | "wwan" | "wwan6") || self.wan.contains(name)
    }

    fn binding<'a>(&'a self, selector: &'a str, tun: &str) -> Result<Option<&'a str>> {
        let name = match selector.strip_prefix('@') {
            None => selector,
            Some(net) if logical(net) => {
                let Some(network) = self.networks.get(net) else {
                    return Ok(None);
                };
                let Some(name) = network.device.as_deref() else {
                    return Ok(None);
                };
                if !usable(name, tun) {
                    return Err("invalid LAN selector".into());
                }
                if !network.up {
                    return Ok(None);
                }
                name
            }
            _ => return Err("invalid LAN selector".into()),
        };
        if !usable(name, tun) {
            return Err("invalid LAN selector".into());
        }
        Ok(self.links.get(name).is_some_and(|l| l.up).then_some(name))
    }

    fn uplink_devices(&self) -> BTreeSet<&str> {
        self.networks
            .iter()
            .filter(|(name, _)| self.uplink(name))
            .filter_map(|(_, net)| net.device.as_deref())
            .chain(self.wan_devices.iter().map(String::as_str))
            .chain(self.links.keys().filter_map(|name| {
                // Firewall device patterns can mark an uplink family. They
                // never become selectors in the forwarding plan.
                (!self.wan_prefixes.is_empty()
                    && name.is_ascii()
                    && (0..=name.len()).any(|i| self.wan_prefixes.contains(&name[..i])))
                .then_some(name.as_str())
            }))
            .collect()
    }

    pub fn resolve(&self, main: &Value, tun: &str) -> Result<Selection> {
        let mut selectors = list(main, "interfaces")?;
        let automatic = selectors.is_empty();
        if automatic {
            if self.missing_netifd || self.missing_zones {
                return Ok(Selection {
                    waiting: vec!["LAN".into()],
                    summary: "自动识别等待网络和防火墙信息就绪。".into(),
                    ..Selection::default()
                });
            }
            selectors = self.automatic()?;
        }
        let mut selection = Selection::default();
        let uplinks = self.uplink_devices();
        let mut labels = Vec::new();
        for selector in selectors {
            if automatic
                && selector
                    .strip_prefix('@')
                    .is_some_and(|net| self.uplink(net))
            {
                return Err("LAN selection ambiguous".into());
            }
            if let Some(name) = self.binding(&selector, tun)? {
                selection.devices.insert(name.into());
                let uplink = uplinks.contains(name);
                if automatic && (uplink || selection.devices.len() > 1) {
                    return Err("LAN selection ambiguous".into());
                }
                // The preview receipt also covers recreation under the same name.
                let index = self.links[name].index;
                let label = if selector == name {
                    selector
                } else {
                    format!("{selector} → {name}")
                };
                let warning = if uplink {
                    "（上联设备，请确认接管方向）"
                } else if self.missing_netifd || self.missing_zones {
                    "（上联信息不完整，请手动核对）"
                } else {
                    ""
                };
                labels.push(format!("{label} [#{index}]{warning}"));
            } else {
                labels.push(format!("{selector}（未就绪）"));
                selection.waiting.push(selector);
            }
        }
        selection.summary = format!(
            "{}{}",
            if automatic { "自动 " } else { "" },
            labels.join("，")
        );
        Ok(selection)
    }

    pub fn choices(&self, tun: &str) -> Value {
        let uplinks = self.uplink_devices();
        let networks = self.networks.iter().filter_map(|(name, net)| {
            if !logical(name) {
                return None;
            }
            let selector = format!("@{name}");
            let ready = self.binding(&selector, tun).ok()?.is_some();
            let link = net.device.as_ref().and_then(|name| self.links.get(name));
            Some(
                json!({"value":selector, "device":net.device, "kind":net.protocol,
                "bridge":link.and_then(|l| l.bridge.as_deref()), "carrier":link.and_then(|l| l.carrier),
                "ready":ready, "uplink":self.uplink(name) || net.device.as_deref().is_some_and(|d|uplinks.contains(d))}),
            )
        });
        let links = self
            .links
            .iter()
            .filter(|(name, _)| usable(name, tun))
            .map(|(name, link)| {
                json!({"value":name, "device":name, "kind":link.kind, "ready":link.up,
                "bridge":link.bridge, "carrier":link.carrier,
                "uplink":uplinks.contains(name.as_str())})
            });
        let mut all = networks.chain(links);
        let rows: Vec<_> = all.by_ref().take(2 * LIST_LIMIT).collect();
        let auto = self
            .resolve(&json!({}), tun)
            .map(|s| s.summary)
            .unwrap_or_else(|_| "未找到唯一、可确认的 LAN，请手动选择入口。".into());
        json!({"options":rows, "automatic":auto, "netifd":!self.missing_netifd,
            "zones":!self.missing_zones,"truncated":all.next().is_some(),"limit":LIST_LIMIT})
    }
}
