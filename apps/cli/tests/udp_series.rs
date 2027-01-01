#![cfg(feature = "client")]
#![allow(clippy::unwrap_used)]
#[path = "../../../crates/core/tests/support/mod.rs"]
mod support;

use std::{collections::HashSet, path::Path, time::Duration};
use tokio::{net::UdpSocket, process::Command};

fn benchmark(
    fixture: &support::Fixture,
    config: &Path,
    target: &str,
    protocol: &str,
    requirements: serde_json::Value,
    congestion: Option<&str>,
) -> Command {
    let mut settings = serde_json::json!({
        "listen": ["127.0.0.1:0"], "routing": { "mode": "global", "profile": "proxy-all" },
        "nodes": [{ "name": "fixture", "host": "127.0.0.1", "server_name": "localhost",
                    "port": fixture.server.addresses[0].port(), "ca_file": fixture.ca,
                    "token_env": "PASSGO_SERIES_TEST_TOKEN" }],
        "rules": [{ "name": "test echo", "action": "proxy", "node": "fixture",
                    "protocol": protocol, "requirements": requirements }]
    });
    if let Some(congestion) = congestion {
        settings["resources"] = serde_json::json!({ "congestion": congestion });
    }
    std::fs::write(config, settings.to_string()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_passgo"));
    command
        .kill_on_drop(true)
        .env_remove("PASSGO_EGRESS")
        .env("PASSGO_SERIES_TEST_TOKEN", &fixture.token)
        .args(["bench", "--config"])
        .arg(config)
        .args([
            "--target",
            target,
            "--protocol",
            protocol,
            "--bytes",
            "4096",
        ]);
    command
}

async fn measure(carrier: &str, mode: Option<&str>, drop_middle: bool) {
    let fixture = support::Fixture::new(false).await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = socket.local_addr().unwrap();
    let root = fixture.ca.parent().unwrap();
    let config = root.join("bench.yaml");
    let output = root.join("series.json");
    let echo = tokio::spawn(async move {
        let mut seen = HashSet::new();
        let mut owner = None;
        let mut packet = [0; 1024];
        loop {
            let (len, source) = socket.recv_from(&mut packet).await.unwrap();
            assert_eq!(len, 512);
            assert_eq!(source, *owner.get_or_insert(source));
            let id = u64::from_be_bytes(packet[8..16].try_into().unwrap());
            assert!(id < 8 && seen.insert(id), "duplicate or invalid request");
            if !drop_middle || id != 2 {
                socket.send_to(&packet[..len], source).await.unwrap();
            }
            if seen.len() == 8 {
                break;
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(250), socket.recv_from(&mut packet))
                .await
                .is_err()
        );
    });
    let mut command = benchmark(
        &fixture,
        &config,
        &target.to_string(),
        "anchor",
        serde_json::json!({}),
        mode.map(|_| "bbr"),
    );
    if let Some(mode) = mode {
        command.args(["--udp-mode", mode]);
    }
    let cmd = command
        .args([
            "--carrier",
            carrier,
            "--udp",
            "--udp-interval-ms",
            "15",
            "--output",
        ])
        .arg(&output)
        .output()
        .await
        .unwrap();
    std::fs::remove_file(config).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&cmd.stdout)
        .unwrap_or_else(|_| panic!("no CLI report: {}", String::from_utf8_lossy(&cmd.stderr)));
    assert_eq!(std::fs::read(&output).unwrap(), cmd.stdout.trim_ascii_end());
    std::fs::remove_file(output).unwrap();
    assert_eq!(cmd.status.success(), !drop_middle);
    assert_eq!(report["passed"], !drop_middle);
    assert_eq!(report["replayed"], false);
    let sample = &report["samples"][0];
    let counts = &sample["echoes"];
    assert_eq!(sample["series_id"].as_str().unwrap().len(), 16);
    let by_index = sample["rtt_ms_by_index_first_4096"].as_array().unwrap();
    assert_eq!(by_index.len(), 8);
    assert_eq!(by_index[2].is_null(), drop_middle);
    assert!(by_index[7].is_number());
    assert_eq!(counts["accepted"], 8);
    assert_eq!(counts["timely"], if drop_middle { 7 } else { 8 });
    assert_eq!(counts["missing_at_end"], usize::from(drop_middle));
    assert_eq!(
        counts["timely_after_first_gap"],
        if drop_middle { 5 } else { 0 }
    );
    assert_eq!(counts["duplicates"], 0);
    assert_eq!(sample["business_packets"]["sent"], 8);
    let requested = mode.unwrap_or(if carrier == "h3" {
        "native-dgram"
    } else {
        "stream-dgram"
    });
    assert_eq!(report["requested_udp_mode"], requested);
    assert_eq!(sample["path"]["mode"], requested);
    assert_eq!(sample["path_confirmed_at_end"], true);
    assert_eq!(
        sample["native_records"].is_object(),
        requested == "native-dgram"
    );
    assert_eq!(sample["h3_connection_records"].is_object(), carrier == "h3");
    if carrier == "h3" {
        assert_eq!(
            report["configured_client_h3_congestion"],
            if mode.is_some() { "bbr" } else { "cubic" }
        );
        let h3 = &sample["h3_connection_records"];
        assert!(h3["quic_congestion_window_bytes"].as_u64().unwrap() > 0);
        assert!(h3["quic_path_mtu"].as_u64().unwrap() > 0);
        assert!(h3["quic_congestion_events"].is_u64());
        assert!(
            h3["datagram_send_queued_bytes"].as_u64().unwrap()
                <= h3["datagram_send_capacity_bytes"].as_u64().unwrap()
        );
        assert_eq!(h3["udp_repair_congestion_denials"], 0);
        assert_eq!(h3["max_denied_repair_queue_bytes"], 0);
    } else {
        assert!(report.get("configured_client_h3_congestion").is_none());
    }
    echo.await.unwrap();
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn real_series_preserves_gaps_without_replaying_or_failing_complete_flows() {
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(
            measure("h3", None, true),
            measure("h2", None, false),
            measure("h3", Some("stream-dgram"), false)
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn strict_h3_udp_obeys_the_requested_mode_and_never_relaxes_the_rule() {
    let fixture = support::Fixture::new(false).await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = socket.local_addr().unwrap().to_string();
    let config = fixture.ca.parent().unwrap().join("bench.yaml");
    for (protocol, requirements, extra) in [
        (
            "anchor",
            serde_json::json!({}),
            &["--carrier", "h2", "--udp", "--udp-mode", "native-dgram"][..],
        ),
        (
            "anchor",
            serde_json::json!({}),
            &["--carrier", "h3", "--udp-mode", "stream-dgram"],
        ),
        (
            "anchor",
            serde_json::json!({"native_udp":true}),
            &["--carrier", "h3", "--udp", "--udp-mode", "stream-dgram"],
        ),
        (
            "anchor",
            serde_json::json!({"udp_mode":"stream-dgram"}),
            &["--carrier", "h3", "--udp", "--udp-mode", "native-dgram"],
        ),
        (
            "folio",
            serde_json::json!({"repair":true}),
            &["--carrier", "h3", "--udp", "--udp-mode", "stream-dgram"],
        ),
        (
            "mosaic",
            serde_json::json!({"repair":true}),
            &["--carrier", "h3", "--udp", "--udp-mode", "stream-dgram"],
        ),
    ] {
        let cmd = benchmark(&fixture, &config, &target, protocol, requirements, None)
            .args(extra)
            .output()
            .await
            .unwrap();
        assert!(!cmd.status.success(), "{protocol} {extra:?}");
    }
    let mut packet = [0; 1024];
    assert!(
        tokio::time::timeout(Duration::from_millis(200), socket.recv_from(&mut packet))
            .await
            .is_err()
    );
    for (protocol, mode) in passgo_protocol::Protocol::ALL
        .into_iter()
        .map(|protocol| (protocol, "stream-dgram"))
        .chain([(passgo_protocol::Protocol::Anchor, "native-dgram")])
    {
        let name = format!("{protocol:?}");
        let mut command = benchmark(
            &fixture,
            &config,
            &target,
            &name.to_ascii_lowercase(),
            serde_json::json!({}),
            Some("new-reno"),
        );
        command.args(["--udp", "--carrier", "h3", "--udp-mode", mode]);
        let echo = async {
            let mut owner = None;
            for _ in 0..8 {
                let (n, peer) = socket.recv_from(&mut packet).await.unwrap();
                assert_eq!(n, 512);
                assert_eq!(peer, *owner.get_or_insert(peer));
                socket.send_to(&packet[..n], peer).await.unwrap();
            }
        };
        let (cmd, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(command.output(), echo)
        })
        .await
        .unwrap();
        let cmd = cmd.unwrap();
        assert!(
            cmd.status.success(),
            "{}",
            String::from_utf8_lossy(&cmd.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&cmd.stdout).unwrap();
        let sample = &report["samples"][0];
        assert_eq!(report["kind"], "udp-echo");
        assert_eq!(report["configured_client_h3_congestion"], "new-reno");
        assert_eq!(report["requested_udp_mode"], mode);
        assert_eq!(sample["path"]["protocol"], name);
        assert_eq!(sample["path"]["carrier"], "H3");
        assert_eq!(sample["path"]["mode"], mode);
        assert_eq!(sample["local_udp"]["business_packets"]["received"], 8);
        assert_eq!(
            sample["local_datagrams"].as_array().unwrap().len(),
            usize::from(mode == "native-dgram")
        );
    }
    std::fs::remove_file(config).unwrap();
    fixture.server.shutdown().await;
}
