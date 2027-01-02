use super::*;
use serde_json::json;

fn inventory() -> Inventory {
    let mut state = Inventory::default();
    netifd(&json!({"interface":[
        {"interface":"loopback","up":true,"l3_device":"lo"},
        {"interface":"lan","up":true,"device":"br-lan","proto":"static"},
        {"interface":"visitors","up":true,"device":"eth0","l3_device":"br-lan.20","proto":"static"},
        {"interface":"guest_v6","up":true,"l3_device":"br-lan.20","proto":"dhcpv6"},
        {"interface":"dial","up":true,"device":"eth0","l3_device":"pppoe-dial","proto":"pppoe"},
        {"interface":"wifi","up":true,"l3_device":"phy0-ap0","proto":"static"},
        {"interface":"lan_vpn","up":true,"l3_device":"wg0","proto":"wireguard"},
        {"interface":"wan","up":true,"l3_device":"eth0"},
        {"interface":"owned","up":true,"l3_device":"passgo0"},
        {"interface":"bad","up":true,"l3_device":"lo"}
    ]}),&mut state).expect("dump");
    for (id, name) in [
        "eth0",
        "br-lan",
        "br-lan.20",
        "pppoe-dial",
        "phy0-ap0",
        "wg0",
        "passgo0",
    ]
    .iter()
    .enumerate()
    {
        state.links.insert(
            (*name).into(),
            Link {
                index: id as u32 + 1,
                up: true,
                kind: "device",
                bridge: None,
                carrier: None,
            },
        );
    }
    state
}

#[test]
fn ingress_resolves_logical_networks_at_l3_without_capturing_parents() {
    let state = inventory();
    let selected = state
        .resolve(
            &json!({"interfaces":["@visitors","@guest_v6","@dial","br-lan.20","@lan_vpn","@wifi"]}),
            "passgo0",
        )
        .expect("selected");
    assert_eq!(
        selected.devices.into_iter().collect::<Vec<_>>(),
        ["br-lan.20", "phy0-ap0", "pppoe-dial", "wg0"]
    );
    assert!(selected.waiting.is_empty());
    let choices = state.choices("passgo0");
    let options = choices["options"].as_array().expect("options");
    assert!(
        !options
            .iter()
            .any(|s| matches!(s["device"].as_str(), Some("lo" | "passgo0")))
    );
    assert!(
        options
            .iter()
            .any(|s| s["value"] == "@wan" && s["uplink"] == true)
    );
    assert!(
        options
            .iter()
            .any(|s| s["value"] == "@dial" && s["kind"] == "pppoe")
    );
    assert_eq!(
        state
            .resolve(&json!({}), "passgo0")
            .expect("auto")
            .devices
            .first()
            .map(String::as_str),
        Some("br-lan")
    );
}

#[test]
fn ingress_never_falls_back_to_another_available_interface() {
    let mut state = inventory();
    state.networks.get_mut("dial").expect("dial").up = false;
    state.links.get_mut("br-lan.20").expect("vlan").up = false;
    state.links.remove("br-lan");
    let request = json!({"interfaces":["@dial","@visitors","@lan","@future","later0"]});
    let pending = state.resolve(&request, "passgo0").expect("waiting");
    assert!(pending.devices.is_empty());
    assert_eq!(pending.waiting.len(), 5);
    assert!(
        !state
            .resolve(&json!({}), "passgo0")
            .expect("auto waiting")
            .waiting
            .is_empty()
    );
    state.networks.get_mut("lan").expect("lan").device = Some("wg0".into());
    assert_eq!(
        state
            .resolve(&json!({}), "passgo0")
            .expect("ready")
            .devices
            .first()
            .map(String::as_str),
        Some("wg0")
    );
    for name in [
        "lo",
        "@loopback",
        "passgo0",
        "@owned",
        "@bad",
        "@",
        "@@lan",
        "../device",
        "eth*",
        "eth0;fail",
        "@a b",
    ] {
        assert!(
            state
                .resolve(&json!({"interfaces":[name]}), "passgo0")
                .is_err(),
            "{name}"
        );
    }
}

#[test]
fn automatic_zone_requires_positive_unambiguous_membership() {
    let mut state = inventory();
    state.networks.remove("lan");
    zones(
        &json!({"values":{
            "fixed":{".type":"zone","name":"lan","network":["visitors"]},
            "other":{".type":"zone","name":"wan","network":"wan wan6"}
        }}),
        &mut state,
    );
    let auto = |s: &Inventory| s.resolve(&json!({}), "passgo0");
    assert_eq!(
        auto(&state)
            .expect("LAN zone")
            .devices
            .first()
            .map(String::as_str),
        Some("br-lan.20")
    );
    state.lan.insert("wifi".into());
    assert!(auto(&state).is_err());
    state.lan.remove("wifi");
    state.lan.insert("guest_v6".into());
    let same = auto(&state).expect("two logical networks on one bridge");
    assert_eq!(same.devices.len(), 1);
    assert!(same.summary.contains("@guest_v6") && same.summary.contains("@visitors"));
    state.wan.insert("guest_v6".into());
    state.lan.remove("guest_v6");
    assert!(auto(&state).is_err(), "a WAN alias uses the same device");
    state.lan = ["wan".to_owned()].into_iter().collect();
    assert!(auto(&state).is_err());
    assert!(netifd(&json!({"interface":[{"interface":"wan"}]}), &mut state).is_err());
}

#[test]
fn firewall_prefixes_only_exclude_and_device_metadata_only_describes() {
    let mut state = inventory();
    zones(
        &json!({"values":{
            "wan":{".type":"zone","name":"wan","device":["br-l+","pppoe-*"]}
        }}),
        &mut state,
    );
    assert!(state.resolve(&json!({}), "passgo0").is_err());
    let explicit = json!({"interfaces":["@lan","@dial"]});
    let before = state.resolve(&explicit, "passgo0").expect("explicit");
    assert_eq!(before.summary.matches("上联").count(), 2);
    describe_links(
        &json!({
            "br-lan":{"type":"bridge","carrier":false,"bridge-members":["phy0-ap0","missing"]},
            "br-lan.20":{"type":"8021q","carrier":true},
            "ghost":{"type":"bridge","up":true},
            "phy0-ap0":{"type":"Network device","carrier":false}
        }),
        &mut state,
    );
    let choices = state.choices("passgo0");
    let options = choices["options"].as_array().expect("options");
    assert!(options.iter().any(|row| row["value"] == "@wifi"
        && row["bridge"] == "br-lan"
        && row["carrier"] == false));
    assert!(
        options.iter().any(|row| row["value"] == "br-lan.20"
            && row["kind"] == "vlan"
            && row["uplink"] == true)
    );
    assert!(!options.iter().any(|row| row["value"] == "ghost"));
    let after = state.resolve(&explicit, "passgo0").expect("manual");
    assert_eq!(before.summary, after.summary);
    assert_eq!(before.devices, after.devices);
}

#[test]
fn discovery_gaps_never_choose_an_unverified_uplink_or_an_incomplete_tunnel() {
    let mut state = inventory();
    let auto = |s: &Inventory| s.resolve(&json!({}), "passgo0");
    for (net, fw) in [(true, false), (false, true), (true, true)] {
        state.missing_netifd = net;
        state.missing_zones = fw;
        assert!(!auto(&state).expect("incomplete").waiting.is_empty());
        assert_eq!(state.choices("passgo0")["netifd"], !net);
        assert_eq!(state.choices("passgo0")["zones"], !fw);
    }
    state.missing_netifd = false;
    state.missing_zones = false;
    zones(
        &json!({"values":{"uplink":{".type":"zone","name":"wan","device":["br-lan"]}}}),
        &mut state,
    );
    assert!(auto(&state).is_err());
    let selected = |s: &Inventory| {
        s.resolve(&json!({"interfaces":["br-lan"]}), "passgo0")
            .expect("explicit")
            .summary
    };
    let before = selected(&state);
    assert!(before.contains("上联"));
    state.links.get_mut("br-lan").expect("bridge").index += 1;
    assert_ne!(before, selected(&state));
    netifd(
        &json!({"interface":[
            {"interface":"starting","up":true,"device":"eth0","proto":"pppoe"},
            {"interface":"pending","up":true,"pending":true,"l3_device":"pppoe-dial"},
            {"interface":"unavailable","up":true,"available":false,"l3_device":"eth0"}
        ]}),
        &mut state,
    )
    .expect("snapshot");
    let pending = state
        .resolve(
            &json!({"interfaces":["@starting","@pending","@unavailable"]}),
            "passgo0",
        )
        .expect("preview");
    assert!(pending.devices.is_empty());
    assert_eq!(pending.waiting.len(), 3);
}

#[test]
fn kernel_identity_and_monitor_records_cover_the_full_control_list() {
    let scratch = crate::scratch::Scratch::new();
    let dir = scratch.path();
    std::fs::write(dir.join("flags"), "0x9\n").expect("loopback");
    std::fs::write(dir.join("ifindex"), "123\n").expect("index");
    assert!(kernel_link(dir).is_none());
    std::fs::write(dir.join("flags"), "0x11\n").expect("point-to-point");
    let link = kernel_link(dir).expect("valid");
    assert!(link.up && link.kind == "point-to-point" && link.index == 123);
    let mut text = "passgo0 1\n".to_owned();
    for i in 0..crate::router::LIST_LIMIT {
        text.push_str(&format!("vlan{i:011} {}\n", i + 2));
    }
    assert!(text.len() > 1024 && text.len() as u64 <= network::LINK_RECORD_BYTES);
    assert_eq!(
        network::links(&text).expect("all links").len(),
        crate::router::LIST_LIMIT + 1
    );
    assert!(network::links(&(text + "extra 999\n")).is_err());
    assert!(network::links("a 1\nb 1\n").is_err());
    assert!(network::links("a 1\na 2\n").is_err());
}
