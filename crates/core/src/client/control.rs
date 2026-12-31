use super::*;
mod files;
mod health;
mod memory;

impl Client {
    pub async fn command(self: &Arc<Self>, command: Command) -> Response {
        if matches!(command, Command::Health | Command::VerifySavedConfig) {
            let health = if matches!(command, Command::Health) {
                Some(self.health())
            } else {
                self.saved_file_check().await
            };
            return Response {
                version: passgo_control::VERSION,
                flow_page: None,
                snapshot: None,
                error: health.is_none().then(|| "CONTROL_BUSY".into()),
                probe: None,
                health,
            };
        }
        if command
            .expected_instance()
            .is_some_and(|value| value != self.instance)
        {
            return Response::error("INSTANCE_CONFLICT");
        }
        if let Command::Diagnostics {
            expected_generation,
            ..
        } = command
        {
            let mut snapshot = self.snapshot();
            if snapshot.generation != expected_generation {
                return Response::error("CONFLICT");
            }
            snapshot.backpressure = Some(self.budget.backpressure());
            if let Some(backpressure) = &mut snapshot.backpressure {
                backpressure.sampled_at = Some(time::OffsetDateTime::now_utc().to_string());
                backpressure.resident_bytes = passgo_socket::memory::resident_bytes();
            }
            let state = self.state();
            if state.generation != snapshot.generation
                || state.network_generation != snapshot.network_generation
            {
                return Response::error("CONFLICT");
            }
            snapshot.resources.remote = self.remote_resources(&state);
            return Response::ok(snapshot);
        }
        if let Command::FlowPage {
            after,
            expected_generation,
            ..
        } = command
        {
            let page = self.flow_page(after);
            return if page.health.generation == expected_generation {
                Response::page(page)
            } else {
                Response::error("CONFLICT")
            };
        }
        if let Command::UpdateSubscription {
            expected_generation,
            ..
        } = command
        {
            return self.start_subscription_update(expected_generation).await;
        }
        if let Command::TestNode {
            expected_generation,
            name,
            protocol,
            ..
        } = command
        {
            return self.test_node(expected_generation, &name, &protocol).await;
        }
        if let Command::UpdateRules {
            expected_generation,
            ..
        } = command
        {
            return self.start_rule_update(expected_generation).await;
        }
        if matches!(command, Command::Snapshot) {
            return Response::ok(self.snapshot());
        }
        if let Command::Watch {
            after_instance,
            after_sequence,
        } = command
        {
            let mut receiver = self.sequence.subscribe();
            if after_instance == self.instance && *receiver.borrow() <= after_sequence {
                let _ = tokio::time::timeout(Duration::from_secs(30), receiver.changed()).await;
            }
            return Response::ok(self.snapshot());
        }
        let Ok(slot) = self.control_slots.clone().try_acquire_owned() else {
            return Response::error("CONTROL_BUSY");
        };
        let client = self.clone();
        // Once admitted, a mutation completes even if IPC disconnects or times out.
        // This keeps a successful disk replacement and its live publication together.
        tokio::spawn(async move {
            let _slot = slot;
            client.mutate(command).await
        })
        .await
        .unwrap_or_else(|_| Response::error("CONTROL_FAILED"))
    }
    /// Platform owner has confirmed a reversible OS operation. Publish its CAS
    /// revision without adding platform I/O or a second backend to the core.
    pub async fn confirm_platform_change(&self, instance: &str, generation: u64) -> Response {
        let _serial = self.control_lock.lock().await;
        if instance != self.instance {
            return Response::error("INSTANCE_CONFLICT");
        }
        let mut state = self.state();
        if generation != state.generation {
            return Response::error("CONFLICT");
        }
        let Some(next) = generation.checked_add(1) else {
            return Response::error("LIMIT");
        };
        state.generation = next;
        *self.state.write().expect("state") = state;
        self.event(None, "PLATFORM_CONFIRMED");
        Response::ok(self.snapshot())
    }
    async fn mutate(self: &Arc<Self>, command: Command) -> Response {
        let _serial = self.control_lock.lock().await;
        if let Command::ClearDnsCache {
            expected_generation,
            ..
        } = command
        {
            if self.state().generation != expected_generation {
                return Response::error("CONFLICT");
            }
            *self.dns_cache.lock().expect("DNS cache") = Default::default();
            self.event(None, "DNS_CACHE_CLEARED");
            return Response::ok(self.snapshot());
        }
        if let Command::ReleaseMemory {
            expected_generation,
            ..
        } = command
        {
            if self.state().generation != expected_generation {
                return Response::error("CONFLICT");
            }
            self.release_cached_memory().await;
            return Response::ok(self.snapshot());
        }
        if let Command::CloseFlow {
            expected_generation,
            flow_id,
            ..
        } = command
        {
            if self.state().generation != expected_generation {
                return Response::error("CONFLICT");
            }
            let cancel = self
                .flows
                .read()
                .expect("flows lock")
                .get(&flow_id)
                .map(|f| f.cancel.clone());
            let Some(cancel) = cancel else {
                return Response::error("FLOW_NOT_FOUND");
            };
            cancel.cancel();
            self.event(Some(flow_id), "CANCEL_REQUESTED");
            return Response::ok(self.snapshot());
        }
        let Some((_, expected)) = command.precondition() else {
            return Response::error("REQUEST");
        };
        let mut next = self.state();
        if expected != next.generation {
            return Response::error("CONFLICT");
        }
        if matches!(command, Command::NetworkChanged { .. }) {
            return match self.advance_network(true).await {
                Ok(()) => Response::ok(self.snapshot()),
                Err(_) => Response::error("GENERATION_EXHAUSTED"),
            };
        }
        if let Command::SaveProfile {
            active_revision,
            ticket,
            ..
        } = command
        {
            return self.save_profile(next, active_revision, ticket).await;
        }
        let mut imported = None;
        let persistent = !matches!(command, Command::Start { .. } | Command::Stop { .. });
        let validate_edit =
            persistent && !matches!(command, Command::Apply { .. } | Command::ApplyFile { .. });
        let validation_error = if matches!(command, Command::UploadLimit { .. }) {
            "UPLOAD_LIMIT"
        } else {
            "INVALID_CONFIG"
        };
        let preserve_paths = crate::config::impact::preserves_paths(&command);
        match command {
            Command::AdaptiveUpload { enabled, .. } => {
                if next.config.adaptive_upload == enabled {
                    return Response::ok(self.snapshot());
                }
                Arc::make_mut(&mut next.config).adaptive_upload = enabled;
            }
            Command::Start { .. } => {
                if next.running {
                    return Response::ok(self.snapshot());
                }
                next.cancel = CancellationToken::new();
                next.running = true;
            }
            Command::Stop { .. } => {
                if !next.running {
                    return Response::ok(self.snapshot());
                }
                next.running = false;
            }
            Command::Select {
                protocol, strategy, ..
            } => {
                let Some(p) = Protocol::parse(&protocol) else {
                    return Response::error("PROTOCOL");
                };
                if !next.config.can_enable(p) {
                    return Response::error("PROTOCOL_PORTS_REQUIRED");
                }
                let Ok(strategy) = strategy.parse() else {
                    return Response::error("STRATEGY");
                };
                if next.config.protocols.first() == Some(&p)
                    && next.config.protocol_strategy == strategy
                {
                    return Response::ok(self.snapshot());
                }
                let c = Arc::make_mut(&mut next.config);
                c.protocols.retain(|v| *v != p);
                c.protocols.insert(0, p);
                c.protocol_strategy = strategy;
            }
            Command::SelectGroup { group, member, .. } => {
                let config = Arc::make_mut(&mut next.config);
                let Some(group) = config.proxy_groups.iter_mut().find(|g| g.name == group) else {
                    return Response::error("GROUP");
                };
                if group.strategy != Strategy::Manual || !group.proxies.contains(&member) {
                    return Response::error("GROUP_MEMBER");
                }
                if group.selected.as_ref() == Some(&member) {
                    return Response::ok(self.snapshot());
                }
                group.selected = Some(member);
            }
            Command::SelectNode { name, strategy, .. } => {
                let Ok(strategy) = strategy.parse() else {
                    return Response::error("STRATEGY");
                };
                let config = Arc::make_mut(&mut next.config);
                let Some(index) = next.catalog.index(&name).map(usize::from) else {
                    return Response::error("NODE");
                };
                if index == 0 && config.node_strategy == strategy {
                    return Response::ok(self.snapshot());
                }
                let node = config.nodes.remove(index);
                config.nodes.insert(0, node);
                config.node_strategy = strategy;
            }
            Command::Family { family, .. } => {
                let family = match family.as_str() {
                    "auto" => Family::Auto,
                    "ipv4-only" => Family::Ipv4Only,
                    "ipv6-only" => Family::Ipv6Only,
                    _ => return Response::error("FAMILY"),
                };
                if next.config.family == family {
                    return Response::ok(self.snapshot());
                }
                Arc::make_mut(&mut next.config).family = family;
            }
            Command::OutboundMode { mode, .. } => {
                let mode = match mode.as_str() {
                    "rule" => route::OutboundMode::Rule,
                    "global" => route::OutboundMode::Global,
                    "direct" => route::OutboundMode::Direct,
                    _ => return Response::error("OUTBOUND_MODE"),
                };
                if next.config.routing.mode == mode {
                    return Response::ok(self.snapshot());
                }
                Arc::make_mut(&mut next.config).routing.mode = mode;
            }
            Command::Routing { profile, .. } => {
                let Ok(profile) = route::Profile::parse(&profile) else {
                    return Response::error("ROUTING_PROFILE");
                };
                let config = &next.config;
                if profile == route::Profile::BypassCn && !config.routing.has("cn") {
                    return Response::error("CN_RULE_SET_REQUIRED");
                }
                if config.routing.profile == profile {
                    return Response::ok(self.snapshot());
                }
                let mut routing = config.routing.clone();
                routing.profile = profile;
                if routing.prepare(&config.rules, config.dns.as_ref()).is_err() {
                    return Response::error("RULE_CATEGORY_INVALID");
                }
                Arc::make_mut(&mut next.config).routing = routing;
            }
            Command::UploadLimit {
                bytes_per_second, ..
            } => {
                if next.config.upload_bytes_per_second == bytes_per_second {
                    return Response::ok(self.snapshot());
                }
                Arc::make_mut(&mut next.config).upload_bytes_per_second = bytes_per_second;
            }
            Command::Apply { .. } | Command::ApplyFile { .. } => {
                let (config, reviewed) = match self.prepare_apply(command, &next).await {
                    Ok(result) => result,
                    Err(code) => return Response::error(code),
                };
                if crate::config::impact::restart_required(&next.config, &config) {
                    return Response::error("LISTENER_RESTART_REQUIRED");
                }
                imported = reviewed;
                next.process_identity = config_needs_process(&config);
                next.config = Arc::new(config);
            }
            _ => return Response::error("REQUEST"),
        }
        if next.config.uses_url_test() && next.config.url_test.is_none() {
            return Response::error("URLTEST_CONFIG_REQUIRED");
        }
        let Some(generation) = next.generation.checked_add(1) else {
            return Response::error("GENERATION_EXHAUSTED");
        };
        if persistent {
            let writer = self.store.clone();
            let config = next.config.clone();
            let previous = self.state();
            let credentials = self.credentials.clone();
            match tokio::task::spawn_blocking(move || {
                if validate_edit {
                    config
                        .validate()
                        .and_then(|()| config.validate_runtime(passgo_socket::managed()))
                        .map_err(|_| validation_error)?;
                }
                let transports =
                    credentials::validate(&config, &credentials, Some(&previous), generation)
                        .map_err(|_| "INVALID_CONFIG")?;
                let Some(writer) = writer else {
                    return Ok(transports);
                };
                match imported {
                    Some(digest) => writer.adopt(digest),
                    None => writer.save(&config),
                }
                .map_err(|error| match error {
                    Error::Config("configuration changed on disk") => "CONFIG_FILE_CONFLICT",
                    _ => "CONFIG_SAVE_FAILED",
                })?;
                Ok(transports)
            })
            .await
            {
                Ok(Ok(transports)) => next.transports = transports,
                Ok(Err(code)) => return Response::error(code),
                Err(_) => return Response::error("CONFIG_SAVE_FAILED"),
            }
            if let Some(store) = &self.store {
                next.active_revision = store.revision().into();
                next.pending_revision = None;
            }
            if !preserve_paths {
                next.catalog = snapshot::Catalog::new(&next.config);
            }
        }
        if !preserve_paths || next.transports != self.state().transports {
            self.clear_health().await;
            next.path_generation = generation;
            next.url_tests = Default::default();
        }
        next.generation = generation;
        let old = self.state();
        if !next.running {
            old.cancel.cancel();
        }
        self.budget.set_rate(next.config.upload_bytes_per_second);
        self.budget
            .set_adaptive(next.config.adaptive_upload, next.network_generation);
        self.budget.set_memory_active(next.running);
        let reschedule = periodic::settings(&old) != periodic::settings(&next);
        self.publish_config(next).await;
        if reschedule {
            self.schedule.send_replace(());
        }
        self.event(
            None,
            if persistent {
                "CONFIGURATION_APPLIED"
            } else {
                "LIFECYCLE_CHANGED"
            },
        );
        Response::ok(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn budget_edits_preserve_paths_but_imports_invalidate_external_trust() {
        let config: ClientConfig = toml::from_str(
            r#"
listen=["127.0.0.1:0"]
[[nodes]]
name="fixture"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
"#,
        )
        .expect("config");
        let client = Client::with_credentials(config.clone(), Arc::new(|_| Some("11".repeat(32))))
            .expect("client");
        let old = client.state();
        let response = client
            .command(Command::UploadLimit {
                expected_instance: client.instance.clone(),
                expected_generation: 1,
                bytes_per_second: 1_000_000,
            })
            .await;
        assert!(response.error.is_none());
        let changed = client.state();
        assert_eq!(changed.generation, 2);
        assert_eq!(changed.path_generation, old.path_generation);
        assert!(Arc::ptr_eq(&changed.url_tests, &old.url_tests));
        assert_eq!(
            connections::pool_key(&old, &config.nodes[0], Carrier::H2, Protocol::Anchor),
            connections::pool_key(&changed, &config.nodes[0], Carrier::H2, Protocol::Anchor)
        );
        assert!(
            client
                .command(Command::AdaptiveUpload {
                    expected_instance: client.instance.clone(),
                    expected_generation: 1,
                    enabled: true
                })
                .await
                .error
                .is_some()
        );
        let response = client
            .command(Command::Apply {
                expected_instance: client.instance.clone(),
                expected_generation: 2,
                configuration: toml::to_string(&*changed.config).expect("config"),
            })
            .await;
        assert!(response.error.is_none());
        let imported = client.state();
        assert_ne!(imported.path_generation, changed.path_generation);
        assert!(!Arc::ptr_eq(&imported.url_tests, &changed.url_tests));
    }

    #[tokio::test]
    async fn direct_udp_uses_accepted_dns_snapshot_after_configuration_change() {
        let resolver = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("resolver");
        let address = resolver.local_addr().expect("address");
        let echo = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("echo");
        let port = echo.local_addr().expect("port").port();
        let config: ClientConfig = toml::from_str(&format!(
            r#"listen=["127.0.0.1:0"]
[[nodes]]
name="fixture"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
[routing]
mode="direct"
[dns]
listen="127.0.0.1:5353"
direct_resolver="{address}"
proxy_resolver="{address}"
"#
        ))
        .expect("config");
        let client = Client::with_credentials(config.clone(), Arc::new(|_| Some("11".repeat(32))))
            .expect("client");
        let accepted = client.state();
        let mut next = config;
        next.dns.as_mut().expect("dns").direct_resolver = "192.0.2.1:53".parse().expect("IP");
        let snapshot = client.snapshot();
        let response = client
            .command(Command::Apply {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
                configuration: toml::to_string(&next).expect("TOML"),
            })
            .await;
        assert!(response.error.is_none());
        let observed = client.clone();
        let server = tokio::spawn(async move {
            let mut bytes = [0; 4096];
            for _ in 0..2 {
                let (n, peer) = resolver.recv_from(&mut bytes).await.expect("query");
                let snapshot = observed.snapshot();
                assert_eq!(
                    snapshot.resources.flows_used, 1,
                    "DNS holds the common slot"
                );
                assert!(
                    snapshot.flows.is_empty(),
                    "DNS is not a confirmed UDP socket"
                );
                let mut reply = bytes[..n].to_vec();
                reply[2] = 0x81;
                if bytes[n - 3] == 1 {
                    reply[7] = 1;
                    reply
                        .extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 0, 4, 127, 0, 0, 1]);
                }
                resolver.send_to(&reply, peer).await.expect("answer");
            }
        });
        let options = FlowOptions::udp(true);
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client.open_udp_routed(
                Target::new("snapshot.invalid", port).expect("target"),
                options,
                false,
                accepted,
            ),
        )
        .await;
        assert!(
            result
                .expect("old resolver responds without waiting for new DNS")
                .is_ok()
        );
        server.await.expect("resolver finished");
    }

    #[tokio::test]
    async fn staged_configuration_is_not_visible_before_its_generation_commits() {
        let config: ClientConfig = toml::from_str(
            r#"
            listen = ["127.0.0.1:0"]
            [[nodes]]
            name = "fixture"
            host = "127.0.0.1"
            port = 443
            server_name = "localhost"
            token_env = "FIXTURE_TOKEN"
        "#,
        )
        .expect("config");
        let client =
            Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).expect("client");
        let admitted = client.state();
        let pool = client.pool.lock().await;
        let command = client.command(Command::Family {
            expected_instance: client.snapshot().instance,
            expected_generation: 1,
            family: "ipv6-only".into(),
        });
        tokio::pin!(command);
        assert!(futures_util::poll!(command.as_mut()).is_pending());
        let during = client.snapshot();
        assert_eq!(during.generation, 1);
        assert_eq!(during.node_family, "auto");
        drop(pool);
        let response = command.await;
        assert!(response.error.is_none());
        let after = response.snapshot.expect("snapshot");
        assert_eq!(after.generation, 2);
        assert_eq!(after.node_family, "ipv6-only");
        assert_eq!(admitted.config.family, Family::Auto);
        assert_eq!(admitted.generation, 1);
        assert_eq!(
            client
                .command(Command::Family {
                    expected_instance: client.snapshot().instance,
                    expected_generation: 1,
                    family: "ipv4-only".into()
                })
                .await
                .error
                .as_deref(),
            Some("CONFLICT")
        );
    }
    #[tokio::test]
    async fn admitted_control_commit_finishes_after_caller_disconnects() {
        let config: ClientConfig = toml::from_str(
            r#"
            listen=["127.0.0.1:0"]
            [[nodes]]
            name="fixture"
            host="127.0.0.1"
            port=443
            server_name="localhost"
            token_env="TOKEN"
        "#,
        )
        .expect("config");
        let client =
            Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).expect("client");
        let lock = client.control_lock.lock().await;
        let busy = client.command(Command::VerifySavedConfig).await;
        assert_eq!(busy.error.as_deref(), Some("CONTROL_BUSY"));
        assert!(busy.health.is_none());
        let caller = tokio::spawn({
            let c = client.clone();
            async move {
                c.command(Command::Family {
                    expected_instance: c.snapshot().instance,
                    expected_generation: 1,
                    family: "ipv6-only".into(),
                })
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while client.control_slots.available_permits() == 16 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("command admitted");
        caller.abort();
        let _ = caller.await;
        drop(lock);
        tokio::time::timeout(Duration::from_secs(1), async {
            while client.snapshot().generation == 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("commit completed");
        assert_eq!(client.snapshot().node_family, "ipv6-only");
    }
}
