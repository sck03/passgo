#![cfg(feature = "client")]
#![allow(clippy::unwrap_used)]
#[path = "../../../crates/core/tests/support/mod.rs"]
mod support;

use std::{collections::HashSet, time::Duration};
use tokio::{net::UdpSocket, process::Command};

async fn measure(carrier: &str, drop_middle: bool) {
    let fixture = support::Fixture::new(false).await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = socket.local_addr().unwrap();
    let root = fixture.ca.parent().unwrap();
    let config = root.join("bench.yaml");
    let output = root.join("series.json");
    let settings = serde_json::json!({
        "listen": ["127.0.0.1:0"], "routing": { "mode": "global", "profile": "proxy-all" },
        "nodes": [{ "name": "fixture", "host": "127.0.0.1", "server_name": "localhost",
                    "port": fixture.server.addresses[0].port(), "ca_file": fixture.ca,
                    "token_env": "PASSGO_SERIES_TEST_TOKEN" }],
        "rules": [{ "name": "test echo", "action": "proxy", "node": "fixture", "protocol": "anchor" }]
    });
    std::fs::write(&config, settings.to_string()).unwrap();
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
    let cmd = Command::new(env!("CARGO_BIN_EXE_passgo"))
        .kill_on_drop(true)
        .env_remove("PASSGO_EGRESS")
        .env("PASSGO_SERIES_TEST_TOKEN", &fixture.token)
        .arg("bench")
        .arg("--config")
        .arg(&config)
        .args([
            "--target",
            &target.to_string(),
            "--carrier",
            carrier,
            "--protocol",
            "anchor",
            "--udp",
            "--udp-interval-ms",
            "15",
            "--bytes",
            "4096",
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
    assert_eq!(sample["native_records"].is_object(), carrier == "h3");
    echo.await.unwrap();
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn real_series_preserves_gaps_without_replaying_or_failing_complete_flows() {
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(measure("h3", true), measure("h2", false));
    })
    .await
    .unwrap();
}
