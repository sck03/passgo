use passgo_control::*;
#[test]
fn maximum_bounded_telemetry_fits_one_control_message() {
    // Configured node names are <=64 UTF-8 bytes without control characters.
    // Quotes exercise the worst permitted JSON escaping overhead.
    let node = "\"".repeat(64);
    let mut snapshot = Snapshot {
        proxy_groups: (0..8)
            .map(|_| NodeGroupView {
                name: node.clone(),
                strategy: "fallback".into(),
                member_indices: (0..16).collect(),
                selected_index: Some(15),
            })
            .collect(),
        instance: "f".repeat(32),
        selection_policy: selection_policy(Strategy::Auto, Strategy::Auto),
        selection_reasons: selection_reasons(),
        resources: ResourceView {
            memory: MemoryView {
                cached_bytes: Some(8 * 16384),
                in_use_bytes: 64 * 16384,
                cache_limit_bytes: 8 * 16384,
                retention_suppressed: Some(false),
            },
            capabilities: ingress_capabilities(),
            limits: "L".repeat(512),
            udp_ingress: IngressView {
                packets: u64::MAX,
                bytes: u64::MAX,
                queue_full: u64::MAX,
                queue_closed: u64::MAX,
                flow_limit: u64::MAX,
                dns_limit: u64::MAX,
                packet_rejections: [
                    "MALFORMED",
                    "CHECKSUM",
                    "FRAGMENT_UNSUPPORTED",
                    "EXTENSION_UNSUPPORTED",
                    "PROTOCOL_UNSUPPORTED",
                    "MTU_EXCEEDED",
                    "CONTROL_UNSUPPORTED",
                    "UDP_PAYLOAD_EXCEEDED",
                    "FRAGMENT_LIMIT",
                    "FRAGMENT_TIMEOUT",
                ]
                .into_iter()
                .map(|s| (s.into(), u64::MAX))
                .collect(),
            },
            ..Default::default()
        },
        nodes: vec![node.clone(); 16],
        flows: (0..32)
            .map(|_| FlowView {
                selection_reason: "A".repeat(64),
                datagrams: Some(DatagramView {
                    sent: u64::MAX,
                    received: u64::MAX,
                    inactive_dropped: Some(u64::MAX),
                    queue_dropped: u64::MAX,
                    too_large: u64::MAX,
                    send_failed: u64::MAX,
                    send_wait_micros: u64::MAX,
                    application_dropped: u64::MAX,
                }),
                negotiated_payload: Some(16000),
                id: u64::MAX,
                node: node.clone(),
                protocol: "Anchor".into(),
                carrier: "H3".into(),
                mode: "stream-dgram".into(),
                node_family: "IPv6".into(),
                target_family: "unverified".into(),
                application_upload_bytes: u64::MAX,
                application_download_bytes: u64::MAX,
                configuration_generation: u64::MAX,
                network_generation: u64::MAX,
            })
            .collect(),
        paths: (0..32)
            .map(|index| PathView {
                node: node.clone(),
                protocols: vec!["Anchor".into(), "Quota".into(), "Folio".into()],
                reason: "A".repeat(64),
                carrier: "H3".into(),
                node_family: "IPv6".into(),
                verified_seconds_ago: Some(u64::MAX),
                native_udp: Some(false),
                native_payload: Some(1000),
                reliable_payload: Some(16000),
                udp_reason: "PATH_MTU_AND_ENVELOPE_LIMIT".into(),
                folio_repair: Some(false),
                anchor_resume: Some(false),
                quality: (index < PATH_QUALITY_VIEW_LIMIT).then_some(PathQualityView {
                    rtt_ms: u64::MAX,
                    sent_packets: u64::MAX,
                    lost_packets: u64::MAX,
                    datagram_mtu: u16::MAX,
                }),
            })
            .collect(),
        events: (0..64)
            .map(|_| EventView {
                id: u64::MAX,
                flow_id: Some(u64::MAX),
                reason: "A".repeat(64),
            })
            .collect(),
        cooldowns: (0..3)
            .map(|_| CooldownView {
                layer: "protocol".into(),
                reason: "SCOPED_REPEATED_FAILURES".into(),
                cooling_scopes: 512,
                awaiting_confirmation_scopes: 512,
                max_retry_after_ms: u64::MAX,
            })
            .collect(),
        url_test: Some(UrlTestView {
            samples: (0..URL_TEST_VIEW_LIMIT)
                .map(|_| ProbeSampleView {
                    source: "新业务按需测量".into(),
                    node: node.clone(),
                    protocol: "Anchor".into(),
                    carrier: "H3".into(),
                    age_ms: Some(u64::MAX),
                    delay_ms: Some(u64::MAX),
                    fresh: false,
                    reason: "TERMINAL_MODE_UNAVAILABLE".into(),
                })
                .collect(),
            total: 96,
            ..Default::default()
        }),
        ..Default::default()
    };
    let bytes = serde_json::to_vec(&Response::ok(snapshot.clone())).expect("valid telemetry");
    assert!(
        bytes.len() < 63 * 1024,
        "{} bytes must leave room below 64 KiB",
        bytes.len()
    );
    snapshot.backpressure = Some(BackpressureView {
        budget_wait_micros: u64::MAX,
        transport_send_wait_micros: u64::MAX,
        tcp_window_blocked_micros: u64::MAX,
        tcp_write_pending_micros: u64::MAX,
        tcp_socket_written_bytes: u64::MAX,
        tcp_pending_peak_bytes: u64::MAX,
    });
    let diagnostic = serde_json::to_vec(&Response::ok(snapshot)).expect("diagnostic telemetry");
    assert!(
        diagnostic.len() < 64 * 1024,
        "explicit diagnostics must remain within the message limit"
    );
}
