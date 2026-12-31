use super::*;

/// Immutable presentation data shared by all pages of a configuration.
pub(super) struct Catalog {
    protocols: passgo_control::ProtocolCatalog,
    groups: Arc<[passgo_control::NodeGroupView]>,
    nodes: Arc<[String]>,
    order: Arc<[String]>,
    indices: HashMap<String, u8>,
}

impl Catalog {
    pub(super) fn new(config: &ClientConfig) -> Arc<Self> {
        let indices: HashMap<_, _> = config
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.name.clone(), index as u8))
            .collect();
        let groups = config
            .proxy_groups
            .iter()
            .map(|group| {
                let index = |name: &String| indices.get(name.as_str()).copied();
                passgo_control::NodeGroupView {
                    name: group.name.clone(),
                    strategy: group.strategy.key().into(),
                    member_indices: group.proxies.iter().filter_map(index).collect(),
                    selected_index: group
                        .selected_member()
                        .and_then(|name| indices.get(name).copied()),
                }
            })
            .collect();
        let mut protocols = passgo_control::protocol_catalog();
        for view in Arc::make_mut(&mut protocols) {
            let Some(protocol) = Protocol::parse(&view.key) else {
                continue;
            };
            let selectable = config.can_enable(protocol);
            view.selection = Some(passgo_control::ProtocolSelection {
                enabled: config.protocols.contains(&protocol),
                selectable,
                reason: (!selectable).then(|| "PROTOCOL_PORTS_REQUIRED".into()),
            });
        }
        Arc::new(Self {
            indices,
            protocols,
            groups,
            nodes: config.nodes.iter().map(|n| n.name.clone()).collect(),
            order: config.protocols.iter().map(|p| p.key().into()).collect(),
        })
    }

    pub(super) fn index(&self, name: &str) -> Option<u8> {
        self.indices.get(name).copied()
    }

    pub(super) fn members(&self, group: usize) -> &[u8] {
        let group = &self.groups[group];
        group
            .selected_index
            .as_ref()
            .map_or(group.member_indices.as_slice(), std::slice::from_ref)
    }
}

impl Client {
    pub(super) fn flow_page(&self, after: Option<u64>) -> passgo_control::FlowPage {
        let state = self.state.read().expect("state lock");
        let records = self.flows.read().expect("flows");
        let mut page = records.range((
            std::ops::Bound::Excluded(after.unwrap_or(0)),
            std::ops::Bound::Unbounded,
        ));
        let flows: Vec<_> = page
            .by_ref()
            .take(passgo_control::FLOW_ENDPOINT_PAGE_SIZE)
            .map(|(_, flow)| flow.endpoint_snapshot())
            .collect();
        let next = page.next().and_then(|_| flows.last().map(|flow| flow.id));
        passgo_control::FlowPage {
            health: passgo_control::HealthView {
                active_flows: records.len(),
                application_upload_bytes: self.traffic.upload.load(Ordering::Relaxed),
                application_download_bytes: self.traffic.download.load(Ordering::Relaxed),
                instance: self.instance.clone(),
                generation: state.generation,
                running: state.running,
                sequence: *self.sequence.borrow(),
                network_generation: state.network_generation,
                saved_file_matches: None,
            },
            flows,
            after,
            next,
        }
    }
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_page(None, false)
    }
    pub(super) fn snapshot_page(&self, after: Option<u64>, endpoints: bool) -> Snapshot {
        // Keep the configuration read lock until its sequence is sampled. An old
        // configuration must never consume the sequence of a newer publication.
        let state = self.state.read().expect("state lock");
        let config = &state.config;
        let capacity = self.slots.view(None);
        let (flows, flows_total, flows_next) = {
            let records = self.flows.read().expect("flows");
            let mut page = records.range((
                std::ops::Bound::Excluded(after.unwrap_or(0)),
                std::ops::Bound::Unbounded,
            ));
            let flows: Vec<_> = page
                .by_ref()
                .take(if endpoints {
                    passgo_control::FLOW_ENDPOINT_PAGE_SIZE
                } else {
                    passgo_control::FLOW_PAGE_SIZE
                })
                .map(|(_, flow)| {
                    if endpoints {
                        flow.endpoint_snapshot()
                    } else {
                        flow.snapshot()
                    }
                })
                .collect();
            let next = page.next().and_then(|_| flows.last().map(|flow| flow.id));
            (flows, records.len(), next)
        };
        let upload = self.traffic.upload.load(Ordering::Relaxed);
        let download = self.traffic.download.load(Ordering::Relaxed);
        let rates = self.rates.lock().expect("rate meter").sample(
            Instant::now(),
            [upload, download],
            state.running,
        );
        Snapshot {
            profile_id: self.profile_id.clone(),
            active_revision: state.active_revision.to_string(),
            pending_revision: state.pending_revision.as_deref().map(str::to_owned),
            process_id: std::process::id(),
            protocol_catalog: state.catalog.protocols.clone(),
            backpressure: None,
            proxy_groups: state.catalog.groups.clone(),
            resources: passgo_control::ResourceView {
                memory: self.budget.memory_view(),
                capabilities: passgo_control::ingress_capabilities(),
                limits: format!(
                    "身份配额默认不另设上限，共享服务端资源；实际以认证节点采样为准。承载建连 30 分钟后不再分配新请求，存量连接继续完成；明确引导 DNS 的 60 秒边界保持。普通原生 UDP 按路径容量协商，业务上界 {} B；Mosaic 可分片承载，可靠载包上界 {} B。逐流协商值与交付模式见连接详情。",
                    crate::session::NATIVE_PACKET,
                    crate::session::STREAM_PACKET
                ),
                udp_ingress: self.ingress.snapshot(),
                flows_used: capacity.global_used,
                flows_limit: capacity.global_limit,
                flow_buffer_used: capacity.buffer_used,
                connection_buffer_used: capacity.connection_buffer_used,
                flow_buffer_limit: capacity.buffer_limit,
                pending_used: capacity.pending_used,
                pending_limit: capacity.pending_limit,
                connections_used: self.connection_count.load(Ordering::Relaxed),
                streams_per_connection: (config.resources.streams != 0)
                    .then_some(config.resources.streams),
                remote: None,
                measurements_used: PROBE_SLOTS.saturating_sub(self.probe_slots.available_permits()),
                measurements_limit: PROBE_SLOTS,
                commands_used: CONTROL_SLOTS.saturating_sub(self.control_slots.available_permits()),
                commands_limit: CONTROL_SLOTS,
            },
            strategy_catalog: passgo_control::strategy_catalog(config.url_test.is_some()),
            url_test: config
                .url_test
                .as_ref()
                .map(|c| state.url_tests.snapshot(c)),
            system_proxy: None,
            application_upload_rate: rates.map(|r| r[0]),
            application_download_rate: rates.map(|r| r[1]),
            fake_ip: config
                .dns
                .as_ref()
                .filter(|d| d.fake_ip)
                .map(|_| self.fake_ip.status()),
            instance: self.instance.clone(),
            paths: self.capability_snapshot(&state),
            cooldowns: self.cooldown_snapshot(),
            budget: self.budget.metrics(),
            egress_managed: passgo_socket::managed(),
            generation: state.generation,
            sequence: *self.sequence.borrow(),
            running: state.running,
            status: if state.running {
                "运行中"
            } else {
                "已断开"
            }
            .into(),
            nodes: state.catalog.nodes.clone(),
            protocol_order: state.catalog.order.clone(),
            node_strategy: config.node_strategy.key().into(),
            selection_reasons: passgo_control::selection_reasons(),
            selection_policy: passgo_control::selection_policy(
                config.node_strategy,
                config.protocol_strategy,
            ),
            protocol_strategy: config.protocol_strategy.key().into(),
            node_family: match config.family {
                Family::Auto => "auto",
                Family::Ipv4Only => "ipv4-only",
                Family::Ipv6Only => "ipv6-only",
            }
            .into(),
            upload_bytes: self.budget.charged.load(Ordering::Relaxed),
            upload_bytes_per_second: config.upload_bytes_per_second,
            upload_rates: passgo_control::rate::catalog(config.upload_bytes_per_second),
            adaptive_upload: config.adaptive_upload,
            bulk_bytes_per_second: self.budget.bulk_bytes_per_second(),
            persistent_configuration: self.store.is_some(),
            network_monitor_active: self.network_monitor.load(Ordering::Acquire),
            network_generation: state.network_generation,
            application_upload_bytes: upload,
            application_download_bytes: download,
            events: self
                .diagnostics
                .read()
                .expect("diagnostics")
                .events
                .iter()
                .cloned()
                .collect(),
            flows,
            flows_total,
            flows_next,
            flows_after: after,
            reason: "节点/协议/地址族仅影响新连接；共享上限即时生效；到目标地址族未验证".into(),
            routing_profile: config.routing.profile.text().into(),
            outbound_mode: config.routing.mode.text().into(),
            tun_configured: config.tun.is_some(),
            dns_configured: config.dns.is_some(),
            rule_set_count: config.routing.count(),
            cn_rules_ready: config.routing.has("cn"),
            rule_update_status: self
                .rule_updates
                .status
                .read()
                .expect("rule status")
                .clone(),
            rule_update_running: self.rule_updates.running.load(Ordering::Acquire),
            subscription_configured: config.subscription.is_some(),
            subscription_update_running: self.subscription_updates.running.load(Ordering::Acquire),
            subscription_update_status: self
                .subscription_updates
                .status
                .read()
                .expect("subscription status")
                .clone(),
        }
    }
}
