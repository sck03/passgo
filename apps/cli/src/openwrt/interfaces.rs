//! Read a bounded projection of netifd, firewall zones and kernel devices.
//! Discovery never edits UCI or writes a route. Only the supervisor activates a plan.
use super::{network, read};
use crate::{
    Result,
    router::{
        device,
        ingress::{Inventory, Link, Network, logical},
    },
};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

#[cfg(test)]
mod tests;

pub(super) const IFF_UP: u32 = 0x1;
pub(super) const IFF_LOOPBACK: u32 = 0x8;
const IFF_POINTOPOINT: u32 = 0x10;

async fn ubus(args: &[&str]) -> Result<Value> {
    const MAX: u64 = 1024 * 1024;
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut child = tokio::process::Command::new("ubus")
            .args(["-t", "2", "call"])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut data = Vec::new();
        child
            .stdout
            .take()
            .ok_or("missing ubus pipe")?
            .take(MAX + 1)
            .read_to_end(&mut data)
            .await?;
        if data.len() as u64 > MAX || !child.wait().await?.success() {
            return Err("network inventory unavailable".into());
        }
        Ok(serde_json::from_slice(&data)?)
    })
    .await?
}

fn netifd(snapshot: &Value, result: &mut Inventory) -> Result<()> {
    let rows = snapshot["interface"]
        .as_array()
        .ok_or("invalid netifd inventory")?;
    for row in rows {
        let Some(name) = row["interface"].as_str().filter(|s| logical(s)) else {
            continue;
        };
        let field = |key: &str| row[key].as_str().filter(|s| !s.is_empty());
        // For encapsulated networks the lower link can already be live while the
        // session itself has no L3 device. Never capture the parent in its place.
        let protocol = field("proto").filter(|s| logical(s)).unwrap_or("netifd");
        let target = field("l3_device").or_else(|| match protocol {
            "static" | "dhcp" | "dhcpv6" | "none" | "netifd" => field("device"),
            _ => None,
        });
        let network = Network {
            up: row["up"] == true && row["pending"] != true && row["available"] != false,
            device: target.map(str::to_owned),
            protocol: protocol.to_owned(),
        };
        if result.networks.insert(name.into(), network).is_some() {
            return Err("ambiguous netifd inventory".into());
        }
    }
    Ok(())
}

fn zone_list(value: &Value, set: &mut std::collections::BTreeSet<String>) {
    let mut add = |s: &str| set.extend(s.split_ascii_whitespace().map(str::to_owned));
    match value {
        Value::Array(a) => a.iter().filter_map(Value::as_str).for_each(add),
        Value::String(s) => add(s),
        _ => (),
    }
}

fn zones(snapshot: &Value, result: &mut Inventory) {
    let Some(zones) = snapshot["values"].as_object() else {
        result.missing_zones = true;
        return;
    };
    for zone in zones.values().filter(|z| z[".type"] == "zone") {
        match zone["name"].as_str() {
            Some("lan") => zone_list(&zone["network"], &mut result.lan),
            Some("wan") => {
                zone_list(&zone["network"], &mut result.wan);
                zone_list(&zone["device"], &mut result.wan_devices);
            }
            _ => (),
        }
    }
    for entry in &result.wan_devices {
        if let Some(prefix) = entry.strip_suffix(['+', '*']) {
            result.wan_prefixes.insert(prefix.to_owned());
        }
    }
}

fn kernel_link(dir: &Path) -> Option<Link> {
    let index = read(&dir.join("ifindex"), 16)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let raw = read(&dir.join("flags"), 32).ok()?;
    let flags = u32::from_str_radix(raw.trim().strip_prefix("0x")?, 16).ok()?;
    if index == 0 || flags & IFF_LOOPBACK != 0 {
        return None;
    }
    let kind = if dir.join("bridge").is_dir() {
        "bridge"
    } else if dir.join("brport").is_dir() {
        "bridge-port"
    } else if dir.join("wireless").is_dir() || dir.join("phy80211").exists() {
        "wifi"
    } else if dir.join("bonding").is_dir() {
        "bond"
    } else if dir.join("tun_flags").exists() {
        "tunnel"
    } else if flags & IFF_POINTOPOINT != 0 {
        "point-to-point"
    } else if read(&dir.join("uevent"), 4096).is_ok_and(|s| s.lines().any(|l| l == "DEVTYPE=vlan"))
        || dir.file_name().is_some_and(|name| {
            name != "config" && Path::new("/proc/net/vlan").join(name).is_file()
        })
    {
        "vlan"
    } else {
        "device"
    };
    Some(Link {
        index,
        up: flags & IFF_UP != 0,
        kind,
        bridge: None,
        carrier: None,
    })
}

// Optional display metadata, requested once for the whole list. A netifd
// device record alone cannot make an interface eligible for capture.
fn describe_links(snapshot: &Value, result: &mut Inventory) {
    let Some(rows) = snapshot.as_object() else {
        return;
    };
    for (name, row) in rows {
        let Some(link) = result.links.get_mut(name) else {
            continue;
        };
        link.carrier = row["carrier"].as_bool();
        link.kind = match row["type"].as_str() {
            Some("bridge") => "bridge",
            Some("8021q" | "8021ad" | "vlan") => "vlan",
            Some("bonding") => "bond",
            Some("macvlan") => "macvlan",
            Some("ipvlan") => "ipvlan",
            Some("veth") => "veth",
            Some("tunnel" | "vxlan") => "tunnel",
            _ => link.kind,
        };
        if link.kind == "bridge"
            && let Some(members) = row["bridge-members"].as_array()
        {
            for member in members.iter().filter_map(Value::as_str) {
                if member != name
                    && let Some(port) = result.links.get_mut(member)
                {
                    port.bridge = Some(name.clone());
                }
            }
        }
    }
}

pub(crate) async fn discover() -> Result<Inventory> {
    let mut result = Inventory::default();
    let (net, fw) = tokio::join!(
        ubus(&["network.interface", "dump"]),
        ubus(&["uci", "get", r#"{"config":"firewall","type":"zone"}"#])
    );
    match net {
        Ok(net) => netifd(&net, &mut result)?,
        Err(_) => result.missing_netifd = true,
    }
    match fw {
        Ok(fw) => zones(&fw, &mut result),
        Err(_) => result.missing_zones = true,
    }
    for dir in std::fs::read_dir("/sys/class/net")? {
        let dir = dir?;
        if let Some(name) = dir.file_name().to_str().filter(|s| device(s) && *s != "lo")
            && let Some(link) = kernel_link(&dir.path())
        {
            result.links.insert(name.to_owned(), link);
        }
    }
    Ok(result)
}

pub(super) async fn print() -> Result<()> {
    let tun = read(Path::new("/etc/passgo/client.toml"), 1024 * 1024)
        .ok()
        .and_then(|s| passgo_core::config::document::decode(s.as_bytes()).ok())
        .and_then(|profile| profile.tun)
        .map(|t| t.name)
        .unwrap_or_default();
    let (inventory, devices) = tokio::join!(discover(), ubus(&["network.device", "status"]));
    let mut inventory = inventory?;
    if let Ok(snapshot) = devices {
        describe_links(&snapshot, &mut inventory);
    }
    println!("{}", inventory.choices(&tun));
    Ok(())
}

pub(super) async fn check(state: &Path) -> Result<()> {
    // Use the settings bound to this activation. A save-only draft on disk is
    // not permission to retarget live traffic.
    let settings: Value = serde_json::from_str(&read(&state.join("settings.json"), 65536)?)?;
    let main = settings
        .pointer("/values/main")
        .ok_or("missing active settings")?;
    let tun = read(&state.join("tun"), 32)?;
    let mut expected = network::links(&read(&state.join("links"), network::LINK_RECORD_BYTES)?)?;
    let current = discover().await?;
    let tun_entry = expected
        .remove_entry(tun.trim())
        .ok_or("INTERFACE_CHANGED")?;
    let selection = current.resolve(main, tun.trim())?;
    if current
        .links
        .get(&tun_entry.0)
        .is_none_or(|l| !l.up || l.index != tun_entry.1)
        || !selection.waiting.is_empty()
        || !expected.keys().eq(selection.devices.iter())
        || expected
            .iter()
            .any(|(name, index)| current.links.get(name).is_none_or(|d| d.index != *index))
    {
        return Err("INTERFACE_CHANGED".into());
    }
    Ok(())
}
