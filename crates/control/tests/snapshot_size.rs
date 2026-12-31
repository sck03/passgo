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
            flows_used: 1024,
            flows_limit: 1024,
            flow_buffer_used: 128 * 1024 * 1024,
            connection_buffer_used: usize::MAX,
            flow_buffer_limit: 128 * 1024 * 1024,
            pending_used: 16,
            pending_limit: 16,
            connections_used: 108,
            streams_per_connection: Some(128),
            remote: Some(RemoteResourceView {
                node: node.clone(),
                carrier: "H3".into(),
                age_ms: u64::MAX,
                capacity: FlowCapacity {
                    global_limit: 256,
                    global_used: 256,
                    buffer_used: 128 * 1024 * 1024,
                    buffer_limit: 128 * 1024 * 1024,
                    connection_buffer_used: 128 * 1024 * 1024,
                    pending_limit: 64,
                    pending_used: 64,
                    device_limit: Some(256),
                    device_used: 256,
                    device_pending_limit: 64,
                    device_pending_used: 64,
                    opening: 64,
                    tcp: 64,
                    udp: 64,
                    detached: 64,
                },
            }),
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
        nodes: vec![node.clone(); 16].into(),
        flows_total: 1024,
        flows_after: Some(u64::MAX - 100),
        flows_next: Some(u64::MAX - 50),
        generation: u64::MAX,
        sequence: u64::MAX,
        network_generation: u64::MAX,
        application_upload_bytes: u64::MAX,
        application_download_bytes: u64::MAX,
        application_upload_rate: Some(u64::MAX),
        application_download_rate: Some(u64::MAX),
        fake_ip: Some(FakeIpView {
            capacity: 32768,
            used: Some(32768),
            state: "S".repeat(32),
        }),
        budget: BudgetView {
            encoded_data_bytes: u64::MAX,
            control_bytes: u64::MAX,
            repair_bytes: u64::MAX,
            redundancy_bytes: u64::MAX,
            recovery_control_bytes: u64::MAX,
            udp_expired_before_send: u64::MAX,
            optional_send_unconfirmed: u64::MAX,
            pending_jobs: 256,
            wan_bytes: None,
        },
        reason: "R".repeat(128),
        rule_update_status: "R".repeat(128),
        subscription_update_status: "S".repeat(128),
        protocol_catalog: {
            let mut catalog = passgo_control::protocol_catalog();
            for item in std::sync::Arc::make_mut(&mut catalog) {
                item.selection = Some(ProtocolSelection {
                    enabled: false,
                    selectable: false,
                    reason: Some("PROTOCOL_PORTS_REQUIRED".into()),
                });
            }
            catalog
        },
        protocol_order: passgo_control::protocol_catalog()
            .iter()
            .map(|p| p.key.clone())
            .collect(),
        flows: (0..FLOW_PAGE_SIZE)
            .map(|_| FlowView {
                endpoints: None,
                node_port: Some(65535),
                download_port: Some(65535),
                profile: "split-download".into(),
                download_carrier: "H3".into(),
                download_family: "IPv6".into(),
                download_quality: Some(PathQualityView {
                    rtt_ms: u64::MAX,
                    sent_packets: u64::MAX,
                    lost_packets: u64::MAX,
                    datagram_mtu: u16::MAX,
                }),
                negotiated_window: Some(usize::MAX / 16),
                selection_reason: "A".repeat(64),
                udp: Some(UdpView {
                    sent: u64::MAX,
                    received: u64::MAX,
                    dropped: u64::MAX,
                    fair_share_dropped: u64::MAX,
                    stale_dropped: u64::MAX,
                    send_waits: u64::MAX,
                    send_queue_bytes: usize::MAX,
                    reply_queue_bytes: usize::MAX,
                    send_peak_bytes: usize::MAX,
                    reply_peak_bytes: usize::MAX,
                }),
                datagrams: Some(DatagramView {
                    detail: DatagramDetail {
                        enqueued: u64::MAX,
                        byte_dropped: u64::MAX,
                        fair_dropped: u64::MAX,
                        closed_dropped: u64::MAX,
                        repair_dropped: u64::MAX,
                        queued_bytes: usize::MAX,
                        peak_bytes: usize::MAX,
                        max_queue_micros: u64::MAX,
                        needs: u64::MAX,
                        need_bytes: u64::MAX,
                        repair_bytes: u64::MAX,
                        repair_peak_bytes: usize::MAX,
                    },
                    sent: u64::MAX,
                    received: u64::MAX,
                    inactive_dropped: u64::MAX,
                    queue_dropped: u64::MAX,
                    too_large: u64::MAX,
                    send_failed: u64::MAX,
                    send_wait_micros: u64::MAX,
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
                node_port: Some(65535),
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
                reason: "A".repeat(80),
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
    let remote = snapshot.resources.remote.take();
    let bytes = serde_json::to_vec(&Response::ok(snapshot.clone())).expect("valid telemetry");
    assert!(
        bytes.len() < 63 * 1024,
        "{} bytes must leave room below 64 KiB",
        bytes.len()
    );
    let mut endpoint_page = snapshot.clone();
    endpoint_page
        .flows
        .truncate(passgo_control::FLOW_ENDPOINT_PAGE_SIZE);
    for flow in &mut endpoint_page.flows {
        flow.endpoints = Some(FlowEndpointsView {
            target: FlowEndpointView {
                host: "a".repeat(253),
                port: u16::MAX,
            },
            source: Some(FlowEndpointView {
                host: "ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255".into(),
                port: u16::MAX,
            }),
            ingress: Some("\"".repeat(256)),
            network: "udp".into(),
            connected_peer: Some("[ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255]:65535".into()),
        });
    }
    let endpoint_bytes = serde_json::to_vec(&Response::ok(endpoint_page)).expect("endpoint page");
    assert!(
        endpoint_bytes.len() < 64 * 1024,
        "{} endpoint bytes exceed IPC limit",
        endpoint_bytes.len()
    );
    snapshot.resources.remote = remote;
    snapshot.backpressure = Some(BackpressureView {
        sampled_at: Some("2026-12-27 23:59:59.999999999 +00:00:00".into()),
        resident_bytes: Some(u64::MAX),
        budget_wait_micros: u64::MAX,
        transport_send_wait_micros: u64::MAX,
        tcp_window_blocked_micros: u64::MAX,
        tcp_write_pending_micros: u64::MAX,
        tcp_socket_written_bytes: u64::MAX,
        tcp_pending_peak_bytes: u64::MAX,
    });
    let diagnostic = serde_json::to_vec(&Response::ok(snapshot)).expect("diagnostic telemetry");
    println!(
        "snapshot={} endpoint_page={} diagnostics={} bytes",
        bytes.len(),
        endpoint_bytes.len(),
        diagnostic.len()
    );
    assert!(
        diagnostic.len() < 64 * 1024,
        "explicit diagnostics must remain within the message limit"
    );
}
