//! OpenWrt's capture policy is separate from core outbound policy. Pure, bounded planning.
use clap::ValueEnum;
use ipnet::IpNet;
use passgo_core::dns::FakeIp;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Read, net::IpAddr, path::Path};
mod destinations;
pub(crate) mod ingress;
use destinations::Destinations;

pub(crate) const LIST_LIMIT: usize = 128;
const MARK: &str = "0x39000000";
const MASK: &str = "0xff000000";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum GatewayDns {
    Hijack,
    Original,
}
impl GatewayDns {
    pub(crate) fn intercept(self) -> bool {
        self != Self::Original
    }
    fn preview(self, ipv6: &str) -> String {
        let family = match ipv6 {
            "bypass" => "IPv6 整族绕过，包括 DNS 和 FakeIP",
            "block" if self == Self::Hijack => "IPv6 先接管 DNS，再阻断非例外公网",
            "block" => "IPv6 阻断非例外公网，包括 TCP/UDP 53",
            _ => "IPv4 与 IPv6 均接管",
        };
        let handling = match self {
            Self::Hijack => "先接管所选地址族的 TCP/UDP 53，改写至隧道 DNS",
            Self::Original => "保留原解析器：不改写或接管 53，按普通流量匹配路由、例外和阻断策略",
        };
        format!("{family}；{handling}")
    }
}
const BYPASS4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/4",
    "240.0.0.0/4",
];
const BYPASS6: &[&str] = &["::/128", "::1/128", "fc00::/7", "fe80::/10", "ff00::/8"];

fn read(path: &Path) -> crate::Result<Value> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(65537)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err("router settings exceed 64 KiB".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}
pub async fn run(network: &Path, settings: &Path, owner: &str, resolve: bool) -> crate::Result<()> {
    let network = read(network)?;
    let settings = read(settings)?;
    let result = if resolve {
        let inventory = crate::openwrt::interfaces::discover().await?;
        let selection = inventory.resolve(
            settings
                .pointer("/values/main")
                .ok_or("missing passgo.main UCI section")?,
            text(&network, "name", "")?,
        )?;
        compose(&network, &settings, owner, Some(selection))?
    } else {
        plan(&network, &settings, owner)?
    };
    println!("{result}");
    Ok(())
}
fn text<'a>(data: &'a Value, key: &str, default: &'a str) -> crate::Result<&'a str> {
    match data.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().ok_or_else(|| "invalid setting type".into()),
    }
}
fn list(data: &Value, key: &str) -> crate::Result<Vec<String>> {
    let values = match data.get(key) {
        None => Vec::new(),
        Some(Value::Array(a)) if a.len() <= LIST_LIMIT => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or("invalid list item"))
            .collect::<Result<_, _>>()?,
        _ => return Err("invalid bounded list".into()),
    };
    if values.iter().any(|v| v.is_empty() || v.len() > 80) {
        return Err("invalid list item length".into());
    }
    Ok(values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}
pub(crate) fn device(name: &str) -> bool {
    !name.is_empty()
        && ![".", ".."].contains(&name)
        && name.len() <= 15
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
fn addresses(
    values: impl IntoIterator<Item = impl AsRef<str>>,
) -> crate::Result<(Vec<String>, Vec<String>)> {
    let mut networks = Vec::new();
    for value in values {
        let s = value.as_ref();
        let network: IpNet = s
            .parse()
            .or_else(|_| s.parse::<IpAddr>().map(IpNet::from))?;
        networks.push(network.trunc());
    }
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    // nft interval sets must not contain overlapping prefixes of the same family.
    for network in IpNet::aggregate(&networks) {
        let target = if network.addr().is_ipv4() {
            &mut v4
        } else {
            &mut v6
        };
        target.push(network.to_string());
    }
    Ok((v4, v6))
}
fn macs(values: &[String]) -> crate::Result<Vec<String>> {
    if values.iter().any(|s| {
        s.len() != 17
            || s.split(':').count() != 6
            || !s
                .split(':')
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    }) {
        return Err("invalid client MAC".into());
    }
    Ok(values.iter().map(|s| s.to_ascii_lowercase()).collect())
}
fn rule(field: &str, entries: &[String], action: &str) -> String {
    if entries.is_empty() {
        String::new()
    } else {
        format!("        {field} {{ {} }} {action}\n", entries.join(", "))
    }
}

pub(crate) fn plan(network: &Value, settings: &Value, owner: &str) -> crate::Result<Value> {
    compose(network, settings, owner, None)
}

fn compose(
    network: &Value,
    settings: &Value,
    owner: &str,
    selection: Option<ingress::Selection>,
) -> crate::Result<Value> {
    if owner.len() != 39
        || !owner.starts_with("passgo-")
        || !owner[7..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("invalid owner".into());
    }
    let main = settings
        .pointer("/values/main")
        .ok_or("missing passgo.main UCI section")?;
    let mode = text(main, "scope", "include")?;
    let dns = text(main, "dns", "hijack")?;
    let policy = GatewayDns::from_str(dns, false)?;
    if network
        .get("tun_dns_hijack")
        .is_some_and(|v| v.as_bool() != Some(policy.intercept()))
    {
        return Err("network plan and gateway DNS policy disagree".into());
    }
    let ipv6 = text(main, "ipv6", "capture")?;
    let failure = text(main, "failure", "bypass")?;
    if !["all", "include"].contains(&mode)
        || !["capture", "bypass", "block"].contains(&ipv6)
        || !["bypass", "block"].contains(&failure)
    {
        return Err("invalid gateway policy".into());
    }
    let (interfaces, entrance, waiting) = if let Some(selection) = selection {
        (
            selection.devices.into_iter().collect(),
            selection.summary,
            selection.waiting,
        )
    } else {
        let names = list(main, "interfaces")?;
        let summary = names.join(", ");
        (names, summary, Vec::new())
    };
    let tun = text(network, "name", "")?;
    if (interfaces.is_empty() && waiting.is_empty())
        || !device(tun)
        || tun == "lo"
        || interfaces
            .iter()
            .any(|v| !device(v) || v == tun || v == "lo")
    {
        return Err("invalid LAN selector".into());
    }
    if text(network, "control", "")? != "/var/run/passgo/control.sock" {
        return Err("OpenWrt requires its private control socket".into());
    }
    let dns4: IpAddr = text(network, "dns4", "")?.parse()?;
    let dns6: IpAddr = text(network, "dns6", "")?.parse()?;
    if !dns4.is_ipv4() || !dns6.is_ipv6() {
        return Err("invalid DNS peer families".into());
    }
    let (include4, include6) = addresses(list(main, "include_ip")?)?;
    let include_mac = macs(&list(main, "include_mac")?)?;
    let (exclude4, exclude6) = addresses(list(main, "exclude_ip")?)?;
    let exclude_mac = macs(&list(main, "exclude_mac")?)?;
    if mode == "include" && include4.is_empty() && include6.is_empty() && include_mac.is_empty() {
        return Err("selected-client mode requires at least one IP/CIDR or MAC".into());
    }
    let extra = list(main, "bypass_destination")?;
    let destinations = Destinations::parse(&extra)?;
    let selected_sources = if mode == "all" {
        "全部（排除项仍优先）".to_owned()
    } else {
        examples(&[&include4, &include6, &include_mac])
    };
    let dns_policy = policy.preview(ipv6);
    let on_failure = if failure == "block" {
        "故障时阻断已选流量；管理地址与静态例外仍保留"
    } else {
        "故障时恢复原网络路径"
    };
    let preview = format!(
        "入口：{}\n设备：{selected_sources}\n优先排除：{}；未选设备保持系统路径。\n地址族：{dns_policy}。\n显式内核直连目的例外：{}。接管族先处理 DNS 策略、本机和 FakeIP；内置保留范围与显式目的例外随后按系统路由，不计核心流量、流名额或上行预算。进入核心的 DIRECT 仍计数、占名额并受限速；不会把域名或进程规则转为内核例外。\n{on_failure}。此为候选计划，不是实际接管状态。",
        entrance,
        examples(&[&exclude4, &exclude6, &exclude_mac]),
        destinations.summary()
    );
    if !waiting.is_empty() {
        // Never give the supervisor a partial table, even for a preview.
        return Ok(
            json!({"waiting":waiting,"preview":format!("{preview}\n入口未全部就绪。可以只保存，暂不能应用。")}),
        );
    }
    let interfaces_nft = interfaces
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mark = format!("meta mark set (meta mark & 0x00ffffff) | {MARK}");
    let mut clients = rule("ip saddr", &exclude4, "return");
    clients += &rule("ip6 saddr", &exclude6, "return");
    clients += &rule("ether saddr", &exclude_mac, "return");
    if mode == "include" {
        clients += &rule("ip saddr", &include4, "goto selected");
        clients += &rule("ip6 saddr", &include6, "goto selected");
        clients += &rule("ether saddr", &include_mac, "goto selected");
    } else {
        clients += "        goto selected\n";
    }
    let prefix = format!(
        "table inet passgo_capture {{\n    comment \"{owner}\"\n{}    chain ingress {{\n        type filter hook prerouting priority -140; policy accept;\n        iifname {{ {interfaces_nft} }} jump clients\n    }}\n    chain clients {{\n{clients}",
        destinations.objects
    );
    let before_dest = match ipv6 {
        "bypass" => "        meta nfproto ipv6 return\n",
        _ => "",
    };
    // Preserve device management and LAN destinations. DNS interception is opt-in by source.
    let selected = |blocked: bool| {
        let dns_action = if blocked {
            "drop".to_owned()
        } else {
            format!("{mark} return")
        };
        let mut s = before_dest.to_owned();
        if policy == GatewayDns::Hijack {
            s += &format!("        meta l4proto {{ tcp, udp }} th dport 53 {dns_action}\n");
        }
        s += "        fib daddr type local return\n";
        // Synthetic destinations (even unmapped IDs) must never use a static
        // direct exception. The explicit whole-family IPv6 bypass stays first.
        let fake6 = if ipv6 == "block" { "drop" } else { &dns_action };
        s += &format!(
            "        ip daddr {} {dns_action}\n        ip6 daddr {} {fake6}\n",
            FakeIp::IPV4_POOL,
            FakeIp::IPV6_POOL
        );
        s += &destinations.rules;
        if ipv6 == "block" {
            s += "        meta nfproto ipv6 drop\n";
        }
        s += if blocked { "        drop\n" } else { "" };
        if !blocked {
            s += &format!("        {mark}\n");
        }
        s
    };
    let render = |blocked: bool| {
        let mut s = prefix.clone();
        s += &format!(
            "    }}\n    chain selected {{\n{}    }}\n",
            selected(blocked)
        );
        if !blocked && policy == GatewayDns::Hijack {
            s += &format!(
                "    chain dns {{\n        type nat hook prerouting priority -101; policy accept;\n        meta mark & {MASK} == {MARK} meta nfproto ipv4 meta l4proto {{ tcp, udp }} th dport 53 dnat ip to {dns4}\n        meta mark & {MASK} == {MARK} meta nfproto ipv6 meta l4proto {{ tcp, udp }} th dport 53 dnat ip6 to {dns6}\n    }}\n"
            );
        }
        if !blocked && failure == "block" {
            // A lost policy rule must not send marked clients through WAN while
            // the supervisor is waiting. Management and exclusions are unmarked.
            s += &format!(
                "    chain guard {{\n        type filter hook forward priority -1; policy accept;\n        iifname {{ {interfaces_nft} }} meta mark & {MASK} == {MARK} oifname != \"{tun}\" drop\n    }}\n"
            );
        }
        s + "}\n"
    };
    Ok(
        json!({"version":1,"owner":owner,"tun":tun,"interfaces":interfaces,"scope":mode,"dns":dns,"ipv6":ipv6,"failure":failure,"preview":preview,"nft":render(false),"blocked_nft":render(true),"mark":MARK,"mask":MASK,"table":20391,"priority":12010,"destination_set":destinations.metadata()}),
    )
}

fn examples(parts: &[&[String]]) -> String {
    let total: usize = parts.iter().map(|p| p.len()).sum();
    if total == 0 {
        return "无".into();
    }
    let sample = parts
        .iter()
        .flat_map(|p| p.iter())
        .take(6)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if total > 6 {
        format!("{sample} …（共 {total} 项）")
    } else {
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input() -> (Value, Value) {
        (
            json!({"name":"passgo-tun","control":"/var/run/passgo/control.sock","dns4":"198.19.255.2","dns6":"fd00::2"}),
            json!({"values":{"main":{"interfaces":["br-lan"],"scope":"include","include_ip":["192.0.2.1"],"exclude_mac":["aa:bb:cc:dd:ee:ff"]}}}),
        )
    }
    const OWNER: &str = "passgo-00000000000000000000000000000001";
    #[test]
    fn a_partly_resolved_entry_set_never_compiles_a_subset_of_the_requested_policy() {
        let (network, mut settings) = input();
        let mut inventory = ingress::Inventory::default();
        let mut selectors = Vec::new();
        for id in 10..26 {
            let name = format!("br-lan.{id}");
            inventory.links.insert(
                name.clone(),
                ingress::Link {
                    index: id,
                    up: true,
                    kind: "vlan",
                    bridge: None,
                    carrier: None,
                },
            );
            selectors.push(name);
        }
        selectors.push("@guest".into());
        settings["values"]["main"]["interfaces"] = json!(selectors);
        let plan = |inventory: &ingress::Inventory| {
            let selection = inventory
                .resolve(&settings["values"]["main"], "passgo-tun")
                .expect("selectors");
            compose(&network, &settings, OWNER, Some(selection)).expect("valid settings")
        };
        let pending = plan(&inventory);
        assert_eq!(pending["waiting"], json!(["@guest"]));
        assert!(pending.get("nft").is_none() && pending.get("blocked_nft").is_none());
        inventory.networks.insert(
            "guest".into(),
            ingress::Network {
                up: true,
                device: Some("br-lan.25".into()),
                protocol: "static".into(),
            },
        );
        let live = plan(&inventory);
        assert_eq!(live["interfaces"].as_array().expect("bridges").len(), 16);
        for key in ["nft", "blocked_nft"] {
            let table = live[key].as_str().expect("table");
            assert!(table.contains("br-lan.10") && table.contains("br-lan.25"));
            assert!(!table.contains("@guest"));
        }
        assert!(
            live["preview"]
                .as_str()
                .expect("summary")
                .contains("@guest → br-lan.25")
        );
    }
    #[test]
    fn fail_closed_guard_covers_both_families_and_preserves_selection() {
        let (n, mut s) = input();
        s["values"]["main"]["failure"] = json!("block");
        s["values"]["main"]["interfaces"] = json!(["br_guest", "br-lan.20"]);
        let p = plan(&n, &s, OWNER).expect("plan");
        let nft = p["nft"].as_str().expect("nft");
        assert!(nft.contains("hook forward priority -1"));
        assert!(
            nft.contains("meta mark & 0xff000000 == 0x39000000 oifname != \"passgo-tun\" drop")
        );
        assert!(nft.contains("iifname { \"br-lan.20\", \"br_guest\" }"));
        assert!(
            !p["blocked_nft"]
                .as_str()
                .expect("blocked")
                .contains("chain guard")
        );
        s["values"]["main"]["failure"] = json!("bypass");
        assert!(
            !plan(&n, &s, OWNER).expect("bypass")["nft"]
                .as_str()
                .expect("nft")
                .contains("chain guard")
        );
        for name in [".", "..", "br;lan", "../escape", "too-long-interface"] {
            s["values"]["main"]["interfaces"] = json!([name]);
            assert!(plan(&n, &s, OWNER).is_err());
        }
    }
    #[test]
    fn gateway_dns_distinguishes_redirect_tun_and_normal_routing() {
        let (mut n, mut s) = input();
        for dns in ["hijack", "original"] {
            for family in ["capture", "block", "bypass"] {
                s["values"]["main"]["dns"] = json!(dns);
                s["values"]["main"]["ipv6"] = json!(family);
                n["tun_dns_hijack"] = json!(dns != "original");
                let p = plan(&n, &s, OWNER).expect("consistent policy");
                for key in ["nft", "blocked_nft"] {
                    let rules = p[key].as_str().expect("rules");
                    assert_eq!(rules.contains("th dport 53"), dns == "hijack");
                    assert_eq!(rules.contains("dnat"), dns == "hijack" && key == "nft");
                    assert!(rules.contains("fib daddr type local return"));
                }
                if family == "block" && dns != "hijack" {
                    assert!(
                        p["preview"]
                            .as_str()
                            .expect("preview")
                            .contains("包括 TCP/UDP 53")
                    );
                }
                n["tun_dns_hijack"] = json!(dns == "original");
                assert!(plan(&n, &s, OWNER).is_err());
            }
        }
    }
    #[test]
    fn selected_clients_preserve_management_and_exclusions_precede_capture() {
        let (n, s) = input();
        let p = plan(&n, &s, OWNER).expect("plan");
        let nft = p["nft"].as_str().expect("nft");
        assert!(
            nft.find("ether saddr").expect("exclude") < nft.find("192.0.2.1/32").expect("include")
        );
        assert!(nft.contains("fib daddr type local return"));
        assert!(nft.contains("meta mark & 0x00ffffff"));
        assert!(!nft.contains("hook output"));
        assert!(!p["blocked_nft"].as_str().expect("blocked").contains("dnat"));
        assert!(
            nft.find("fd00:7061:7373::/96").expect("FakeIP")
                < nft.find("fc00::/7").expect("ULA bypass")
        );
        assert!(
            p["blocked_nft"]
                .as_str()
                .expect("blocked")
                .contains("ip6 daddr fd00:7061:7373::/96 drop")
        );
    }
    #[test]
    fn explicit_destination_bypasses_stay_in_the_kernel_path_before_tun_marking() {
        let (n, mut s) = input();
        s["values"]["main"]["bypass_destination"] = json!(["203.0.113.0/24", "2001:db8:1234::/48"]);
        let p = plan(&n, &s, OWNER).expect("plan");
        let nft = p["nft"].as_str().expect("nft");
        let dns = nft.find("th dport 53").expect("DNS intercept");
        assert!(nft.contains("203.0.113.0/24") && nft.contains("2001:db8:1234::/48"));
        let v4 = nft
            .find("ip daddr @direct4 counter name pg_direct4 return")
            .expect("IPv4 fast path");
        let v6 = nft
            .find("ip6 daddr @direct6 counter name pg_direct6 return")
            .expect("IPv6 fast path");
        let mark = nft.rfind("meta mark set").expect("TUN capture");
        assert!(dns < v4 && v4 < mark && dns < v6 && v6 < mark);

        let blocked = p["blocked_nft"].as_str().expect("blocked nft");
        assert!(
            blocked.find("ip daddr @direct4").expect("explicit bypass")
                < blocked.rfind("        drop\n").expect("fail-closed drop")
        );
    }
    #[test]
    fn both_fakeip_pools_precede_even_overlapping_exceptions_in_active_and_blocked_plans() {
        let (n, mut s) = input();
        s["values"]["main"]["bypass_destination"] =
            json!(["198.18.0.0/16", "fd00:7061:7373::/96", "203.0.113.0/24"]);
        for family_policy in ["capture", "block", "bypass"] {
            s["values"]["main"]["ipv6"] = json!(family_policy);
            let p = plan(&n, &s, OWNER).expect("plan");
            for (key, blocked) in [("nft", false), ("blocked_nft", true)] {
                let text = p[key].as_str().expect("rules");
                let position = |needle: &str| text.find(needle).expect(needle);
                let verdict = |drop| if drop { "drop" } else { "meta mark set" };
                let v4 = position(&format!(
                    "ip daddr {} {}",
                    FakeIp::IPV4_POOL,
                    verdict(blocked)
                ));
                let v6 = position(&format!(
                    "ip6 daddr {} {}",
                    FakeIp::IPV6_POOL,
                    verdict(blocked || family_policy == "block")
                ));
                assert!(position("th dport 53") < position("fib daddr type local return"));
                assert!(
                    position("fib daddr type local return") < v4
                        && v4 < position("ip daddr @direct4")
                );
                assert!(v6 < position("fc00::/7") && v6 < position("ip6 daddr @direct6"));
                if family_policy == "bypass" {
                    assert!(position("meta nfproto ipv6 return") < v6);
                }
            }
        }
    }
    #[test]
    fn rejects_injection_oversized_lists_empty_selection_and_invalid_families() {
        let (n, s) = input();
        for key in [
            "interfaces",
            "include_ip",
            "include_mac",
            "exclude_ip",
            "exclude_mac",
            "bypass_destination",
        ] {
            for value in [
                json!(["x; flush ruleset"]),
                json!(""),
                json!([""]),
                json!("br-lan"),
                json!(null),
                json!({"a":"br-lan"}),
            ] {
                let mut bad = s.clone();
                bad["values"]["main"][key] = value;
                assert!(plan(&n, &bad, OWNER).is_err(), "{key}");
            }
        }
        let mut bad = s.clone();
        bad["values"]["main"]["include_ip"] = json!([]);
        assert!(plan(&n, &bad, OWNER).is_err());
        bad["values"]["main"]["include_ip"] = json!(vec!["192.0.2.1"; 129]);
        assert!(plan(&n, &bad, OWNER).is_err());
        let mut bad = n.clone();
        bad["dns4"] = json!("::1");
        assert!(plan(&bad, &s, OWNER).is_err());
    }
}
