use super::*;

impl Client {
    /// OS notifications share the writer lock with user edits without consuming a configuration revision.
    pub async fn network_changed(&self) -> Result<()> {
        let _serial = self.control_lock.lock().await;
        self.advance_network(false).await
    }
    pub fn set_network_monitor(&self, active: bool) {
        self.network_monitor.store(active, Ordering::Release);
        self.event(
            None,
            if active {
                "NETWORK_MONITOR_READY"
            } else {
                "NETWORK_MONITOR_UNAVAILABLE"
            },
        );
    }
    async fn advance_network(&self, ipc: bool) -> Result<()> {
        let mut next = self.state();
        next.network_generation = next
            .network_generation
            .checked_add(1)
            .ok_or(Reject::Limit)?;
        if ipc {
            next.generation = next.generation.checked_add(1).ok_or(Reject::Limit)?;
        }
        let old = std::mem::replace(&mut next.network_cancel, CancellationToken::new());
        next.url_tests = Default::default();
        self.tls_configs.lock().await.clear();
        self.clear_connections().await;
        self.clear_health().await;
        *self.dns_cache.lock().expect("DNS cache") = Default::default();
        *self.state.write().expect("state lock") = next;
        old.cancel();
        self.event(None, "NETWORK_CHANGED");
        Ok(())
    }
    pub(super) async fn clear_health(&self) {
        self.selector.lock().await.network_changed();
        self.node_selector.lock().await.network_changed();
        self.address_selector.lock().await.network_changed();
    }
    fn health(&self) -> passgo_control::HealthView {
        let state = self.state.read().expect("state lock");
        passgo_control::HealthView {
            active_flows: self.flows.read().ok().map(|flows| flows.len()),
            application_upload_bytes: Some(self.traffic.upload.load(Ordering::Relaxed)),
            application_download_bytes: Some(self.traffic.download.load(Ordering::Relaxed)),
            instance: self.instance.clone(),
            generation: state.generation,
            running: state.running,
            sequence: *self.sequence.borrow(),
            network_generation: state.network_generation,
            saved_file_matches: None,
        }
    }

    async fn saved_file_check(&self) -> Option<passgo_control::HealthView> {
        // Sample both sides of the read. A writer may be between saving the file
        // and publishing its generation, in which case no match is certified.
        let before = {
            let _writer = self.control_lock.try_lock().ok()?;
            self.health()
        };
        let Some(store) = self.store.clone().filter(|_| before.running) else {
            return Some(before);
        };
        let permit = self.control_slots.clone().try_acquire_owned().ok()?;
        let same = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            store.changed().ok().map(|changed| !changed)
        })
        .await
        .ok()?;
        let _writer = self.control_lock.try_lock().ok()?;
        let mut after = self.health();
        if before.generation == after.generation && after.running {
            after.saved_file_matches = same;
        }
        Some(after)
    }

    pub async fn command(self: &Arc<Self>, command: Command) -> Response {
        if matches!(command, Command::Health | Command::VerifySavedConfig) {
            let health = if matches!(command, Command::Health) {
                Some(self.health())
            } else {
                self.saved_file_check().await
            };
            return Response {
                version: passgo_control::VERSION,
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
        let expected = match &command {
            Command::Start {
                expected_generation,
                ..
            }
            | Command::Stop {
                expected_generation,
                ..
            }
            | Command::Select {
                expected_generation,
                ..
            }
            | Command::Apply {
                expected_generation,
                ..
            }
            | Command::ApplyFile {
                expected_generation,
                ..
            }
            | Command::SelectGroup {
                expected_generation,
                ..
            }
            | Command::SelectNode {
                expected_generation,
                ..
            }
            | Command::Family {
                expected_generation,
                ..
            }
            | Command::UploadLimit {
                expected_generation,
                ..
            }
            | Command::Routing {
                expected_generation,
                ..
            }
            | Command::OutboundMode {
                expected_generation,
                ..
            }
            | Command::AdaptiveUpload {
                expected_generation,
                ..
            }
            | Command::NetworkChanged {
                expected_generation,
                ..
            } => *expected_generation,
            _ => 0,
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
        let mut imported = None;
        let command = if let Command::ApplyFile {
            expected_instance,
            expected_generation,
            path,
        } = command
        {
            let loaded = tokio::task::spawn_blocking(move || -> Result<_> {
                use sha2::Digest;
                let path = std::path::Path::new(&path).canonicalize()?;
                let bytes = crate::config::read_bytes(&path)?;
                let digest: [u8; 32] = sha2::Sha256::digest(&bytes).into();
                let c = ClientConfig::parse(
                    &bytes,
                    path.parent().unwrap_or(std::path::Path::new(".")),
                )?;
                let text = crate::config::document::encode(&c)
                    .map_err(|_| Error::Config("invalid configuration"))?;
                Ok((path, digest, text))
            })
            .await;
            match loaded {
                Ok(Ok((path, digest, configuration))) => {
                    if self.store.as_ref().is_some_and(|s| s.path() == path) {
                        imported = Some(digest);
                    }
                    Command::Apply {
                        expected_instance,
                        expected_generation,
                        configuration,
                    }
                }
                _ => return Response::error("INVALID_CONFIG_FILE"),
            }
        } else {
            command
        };
        let persistent = !matches!(command, Command::Start { .. } | Command::Stop { .. });
        let preserve_paths = crate::config::impact::preserves_paths(&command);
        let mut clear_pool = false;
        match command {
            Command::AdaptiveUpload { enabled, .. } => {
                Arc::make_mut(&mut next.config).adaptive_upload = enabled;
            }
            Command::Start { .. } => {
                if !next.running {
                    next.cancel = CancellationToken::new();
                    next.running = true;
                }
            }
            Command::Stop { .. } => {
                next.running = false;
                clear_pool = true;
            }
            Command::Select {
                protocol, strategy, ..
            } => {
                let p = match protocol.to_ascii_lowercase().as_str() {
                    "anchor" => Protocol::Anchor,
                    "quota" => Protocol::Quota,
                    "folio" => Protocol::Folio,
                    _ => return Response::error("PROTOCOL"),
                };
                let Ok(strategy) = strategy.parse() else {
                    return Response::error("STRATEGY");
                };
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
                group.selected = Some(member);
            }
            Command::SelectNode { name, strategy, .. } => {
                let Ok(strategy) = strategy.parse() else {
                    return Response::error("STRATEGY");
                };
                let config = Arc::make_mut(&mut next.config);
                let Some(index) = config.nodes.iter().position(|n| n.name == name) else {
                    return Response::error("NODE");
                };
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
                Arc::make_mut(&mut next.config).family = family;
                clear_pool = true;
            }
            Command::OutboundMode { mode, .. } => {
                Arc::make_mut(&mut next.config).routing.mode = match mode.as_str() {
                    "rule" => route::OutboundMode::Rule,
                    "global" => route::OutboundMode::Global,
                    "direct" => route::OutboundMode::Direct,
                    _ => return Response::error("OUTBOUND_MODE"),
                };
            }
            Command::Routing { profile, .. } => {
                let Ok(profile) = route::Profile::parse(&profile) else {
                    return Response::error("ROUTING_PROFILE");
                };
                let config = &next.config;
                if profile == route::Profile::BypassCn && !config.routing.has("cn") {
                    return Response::error("CN_RULE_SET_REQUIRED");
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
                let config = Arc::make_mut(&mut next.config);
                config.upload_bytes_per_second = bytes_per_second;
                if config.validate().is_err() {
                    return Response::error("UPLOAD_LIMIT");
                }
            }
            Command::Apply { configuration, .. } => {
                let credentials = self.credentials.clone();
                let root = self
                    .store
                    .as_ref()
                    .and_then(|s| s.path().parent())
                    .unwrap_or(std::path::Path::new("."))
                    .to_path_buf();
                let prepared = tokio::task::spawn_blocking(move || -> Result<_> {
                    let config = ClientConfig::parse(configuration.as_bytes(), &root)?;
                    config.validate_runtime(passgo_socket::managed())?;
                    validate_secrets(&config, &credentials)?;
                    Ok(config)
                })
                .await;
                let config = match prepared {
                    Ok(Ok(c)) => c,
                    _ => return Response::error("INVALID_CONFIG"),
                };
                let old = &next.config;
                if config.listen != old.listen
                    || config.dns.as_ref().map(|d| d.fake_ip_range)
                        != old.dns.as_ref().map(|d| d.fake_ip_range)
                    || config.tun != old.tun
                    || config.control != old.control
                    || config.dns.as_ref().map(|d| d.listen) != old.dns.as_ref().map(|d| d.listen)
                    || config.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
                        != old.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
                {
                    return Response::error("LISTENER_RESTART_REQUIRED");
                };
                next.config = Arc::new(config);
                clear_pool = true;
            }
            _ => return Response::error("REQUEST"),
        }
        if next.config.uses_url_test() && next.config.url_test.is_none() {
            return Response::error("URLTEST_CONFIG_REQUIRED");
        }
        let Some(generation) = next.generation.checked_add(1) else {
            return Response::error("GENERATION_EXHAUSTED");
        };
        if persistent && let Some(store) = &self.store {
            let store = store.clone();
            let config = next.config.clone();
            match tokio::task::spawn_blocking(move || store.save(&config, imported)).await {
                Ok(Ok(())) => {}
                Ok(Err(Error::Config("configuration changed on disk"))) => {
                    return Response::error("CONFIG_FILE_CONFLICT");
                }
                _ => return Response::error("CONFIG_SAVE_FAILED"),
            }
        }
        if clear_pool && !preserve_paths {
            self.clear_connections().await;
        }
        if !preserve_paths {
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
        self.budget.set_adaptive(next.config.adaptive_upload);
        *self.state.write().expect("state lock") = next;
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
            connections::pool_key(&old, &config.nodes[0], Carrier::H2),
            connections::pool_key(&changed, &config.nodes[0], Carrier::H2)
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
