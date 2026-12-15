#![allow(clippy::unwrap_used)]
use super::*;
struct Fixture {
    root: PathBuf,
    network: Network,
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("router-native-{:016x}", rand::random::<u64>()));
        let state = root.join("state");
        let sysfs = root.join("sysfs");
        std::fs::create_dir_all(&state).unwrap();
        for (name, index) in [("pgtest", 7), ("br-lan.20", 8)] {
            std::fs::create_dir_all(sysfs.join(name)).unwrap();
            std::fs::write(sysfs.join(name).join("ifindex"), index.to_string()).unwrap();
        }
        std::fs::write(
            state.join("owner"),
            "passgo-00000000000000000000000000000000",
        )
        .unwrap();
        std::fs::write(state.join("tun"), "pgtest").unwrap();
        let capture = "table inet passgo_capture {\n    comment \"passgo-00000000000000000000000000000000\"\n}\n";
        let digest = sha2::Sha256::digest(capture.as_bytes());
        std::fs::write(state.join("capture.sha256"), hex::encode(digest)).unwrap();
        std::fs::write(state.join("links"), "pgtest 7\nbr-lan.20 8\n").unwrap();
        let network = Network::load(&state, &sysfs).unwrap();
        Self { root, network }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
#[test]
fn stateless_ownership_is_separate_from_family_counters() {
    let capture = "table inet passgo_capture {\n comment \"owner\"\n counter pg_direct4 {\n }\n}\n";
    let live = capture.replace("\n }", "\n packets 5 bytes 18446744073709551615\n }");
    assert_eq!(
        direct_stats(&live, "owner").unwrap()["IPv4"]["bytes"],
        "18446744073709551615"
    );
    assert!(direct_stats(&live, "other").is_none());
    assert!(direct_stats(&live.replace("5 bytes", "-2 bytes"), "owner").is_none());
    assert!(direct_stats(&live.replace("5 bytes", "5 unknown bytes"), "owner").is_none());
    let digest = hex::encode(sha2::Sha256::digest(capture));
    assert!(capture_intact(capture, "owner", &digest));
    assert!(!capture_intact(
        &capture.replace("pg_direct4", "pg_direct6"),
        "owner",
        &digest
    ));
}
#[test]
fn recreated_interfaces_and_changed_owners_require_independent_recovery() {
    let f = Fixture::new();
    assert!(f.network.interfaces().is_ok());
    for (name, index) in [("pgtest", 7), ("br-lan.20", 8)] {
        let file = f.network.sysfs.join(name).join("ifindex");
        std::fs::write(&file, "91").unwrap();
        assert_eq!(
            f.network.interfaces().unwrap_err().to_string(),
            "INTERFACE_CHANGED"
        );
        std::fs::write(&file, index.to_string()).unwrap();
    }
    std::fs::write(
        f.network.state.join("owner"),
        "passgo-11111111111111111111111111111111",
    )
    .unwrap();
    assert_eq!(
        f.network.interfaces().unwrap_err().to_string(),
        "CAPTURE_OWNERSHIP_CHANGED"
    );
}
#[test]
fn missing_routes_duplicate_policies_and_firewall_reload_are_detected() {
    assert!(only_owned_default_route(
        "default dev pgtest proto 242 scope link\n",
        "pgtest",
        false
    ));
    assert!(only_owned_default_route(
        "default dev pgtest proto 242",
        "pgtest",
        true
    ));
    for route in [
        "",
        "default dev other proto 242 scope link",
        "default dev pgtest proto 241 scope link",
        "unreachable default",
        "192.0.2.0/24 dev pgtest proto 242",
        "default via 192.0.2.1 dev pgtest proto 242",
        "default dev pgtest proto 242 metric 10",
        "default dev pgtest proto 242 scope link\n192.0.2.0/24 dev pgtest proto 99",
        "default dev pgtest proto 242 scope link\nunreachable default proto 99",
    ] {
        for v6 in [false, true] {
            assert!(!only_owned_default_route(route, "pgtest", v6), "{route}");
        }
    }
    let base = "default dev pgtest proto 242";
    for extra in [
        "metric 1024 pref medium",
        "pref medium metric 1024",
        "metric 1024",
    ] {
        let text = format!("{base} {extra}");
        assert!(only_owned_default_route(&text, "pgtest", true));
        assert!(!only_owned_default_route(&text, "pgtest", false));
    }
    for extra in [
        "metric 1025",
        "pref high",
        "pref medium pref medium",
        "metric",
        "via ::1",
        "linkdown",
        "metric 1024\nother",
        "dev pgtest",
    ] {
        assert!(!only_owned_default_route(
            &format!("{base} {extra}"),
            "pgtest",
            true
        ));
    }
    assert!(exact_policy(&format!("  {POLICY}\n")));
    for policy in [
        String::new(),
        POLICY.replace("242", "241"),
        POLICY.replace("20391", "main"),
        format!("{POLICY}\n{POLICY}"),
    ] {
        assert!(!exact_policy(&policy));
    }
    let owner = "passgo-00000000000000000000000000000000";
    let expected_mark = format!(
        "meta mark & 0xff000000 == 0x39000000 oifname \"pgtest\" accept comment \"{owner}\""
    );
    let expected_tun =
        format!("iifname \"pgtest\" ct state established,related accept comment \"{owner}\"");
    assert!(forward_intact(
        &format!("{expected_tun} # handle 17\n{expected_mark} # handle 23\n"),
        "pgtest",
        owner
    ));
    for output in [
        String::new(),
        format!("{expected_mark}\n"),
        format!("{expected_mark}\n{expected_mark}\n"),
        format!("accept comment \"{owner}\"\n{expected_tun}"),
        format!(
            "{}\n{expected_tun}",
            expected_mark.replace("0xff000000", "0x00ffffff")
        ),
        format!(
            "{}\n{expected_mark}",
            expected_tun.replace("ct state established,related", "ct state established")
        ),
        format!(
            "{}\n{expected_mark}",
            expected_tun.replace("pgtest", "other-tun")
        ),
        format!("{expected_mark} # handle nope\n{expected_tun}"),
    ] {
        assert!(!forward_intact(&output, "pgtest", owner), "{output}");
    }

    let capture = format!("table inet passgo_capture {{\n    comment \"{owner}\"\n}}\n");
    let digest = hex::encode(sha2::Sha256::digest(capture.as_bytes()));
    assert!(capture_intact(&capture, owner, &digest));
    assert!(!capture_intact(
        &capture.replace("passgo_capture", "other_table"),
        owner,
        &digest
    ));
    assert!(!capture_intact(
        &capture.replace(owner, "passgo-11111111111111111111111111111111"),
        owner,
        &digest
    ));
}
#[test]
fn state_is_bounded_and_failure_records_never_truncate_foreign_files() {
    for input in [
        "",
        "../escape 7",
        ". 7",
        ".. 7",
        "br;lan 7",
        "too-long-interface 7",
        "pgtest 0",
        "pgtest 7\npgtest 8",
        "pgtest 7 extra",
    ] {
        assert!(links(input).is_err());
    }
    assert!(links("br_guest 7\nbr-lan.20 8").is_ok());
    let f = Fixture::new();
    let temp = f.network.state.join("last_failure.new");
    std::fs::write(&temp, "foreign").unwrap();
    f.network.record_failure("POLICY_RULE_CHANGED");
    assert_eq!(std::fs::read_to_string(&temp).unwrap(), "foreign");
    assert!(!f.network.state.join("last_failure").exists());
    std::fs::remove_file(temp).unwrap();
    f.network.record_failure("POLICY_RULE_CHANGED");
    assert_eq!(
        std::fs::read_to_string(f.network.state.join("last_failure")).unwrap(),
        "POLICY_RULE_CHANGED"
    );
    std::fs::write(f.network.state.join("owner"), "x".repeat(65)).unwrap();
    assert!(Network::load(&f.network.state, &f.network.sysfs).is_err());
}
#[cfg(unix)]
#[tokio::test]
async fn read_only_helpers_have_output_and_execution_limits() {
    assert_eq!(
        command("sh", &["-c", "printf checked"]).await.unwrap(),
        "checked"
    );
    assert!(command("sh", &["-c", "exec sleep 5"]).await.is_err());
    assert!(
        command("sh", &["-c", "head -c 262145 /dev/zero"])
            .await
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "explicit CI fixture: requires sudo, unshare, iproute2 and nft"]
fn linux_kernel_checks_gateway_plan_in_fresh_netns() {
    use serde_json::json;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let plan = crate::router::plan(
        &json!({"name":"pgtest", "control":"/var/run/passgo/control.sock", "dns4":"198.19.255.2", "dns6":"fd00::2"}),
        &json!({"values":{"main":{"interfaces":["pg-lan"],"scope":"all","failure":"block","bypass_destination":["198.18.0.0/16","fd00:7061:7373::/96","203.0.113.0/24"]}}}),
        "passgo-00000000000000000000000000000001",
    ).unwrap();
    // No host interface, policy, nft table, default route, or persistent namespace.
    // A failed unshare must never fall back to executing in the parent namespace.
    for key in ["nft", "blocked_nft"] {
        let mut child = Command::new("sudo")
            .args([
                "-n",
                "timeout",
                "15",
                "unshare",
                "--net",
                "--",
                "sh",
                "-ec",
                r#"
            ip link add pgtest type dummy
            ip link set pgtest up
            nft -f -
            nft -s list table inet passgo_capture | grep -q 'counter pg_direct4'
            nft list table inet passgo_capture | grep -q 'packets 0 bytes 0'
            for family in 4 6; do
                ip -"$family" route add table 20391 default dev pgtest proto 242
                ip -"$family" route show table 20391
            done
        "#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(plan[key].as_str().unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{key}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        let routes: Vec<_> = text.lines().collect();
        assert_eq!(routes.len(), 2, "{text}");
        for (route, v6) in routes.into_iter().zip([false, true]) {
            assert!(only_owned_default_route(route, "pgtest", v6), "{route}");
        }
    }
}
