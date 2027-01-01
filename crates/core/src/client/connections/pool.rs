use super::setup::Setup;
use super::*;

impl Client {
    pub(super) async fn prepared_tls(
        &self,
        key: &PoolKey,
        node: &Node,
        carrier: Carrier,
    ) -> Result<passgo_transport::ClientTls> {
        let generation = self.tls_configs.generation();
        let mut tls_key = key.at_port(0);
        tls_key.protocol = None;
        let bytes = self.slots.buffer_limit();
        let window = if key.window == 0 {
            bytes / 8
        } else {
            key.window.min(bytes / 8)
        };
        let parameters =
            passgo_transport::Parameters::new(window.max(passgo_protocol::WINDOW), key.congestion)
                .with_budget(bytes);
        if let Some(tls) = self.tls_configs.get(&tls_key) {
            return Ok(tls.with_parameters(parameters));
        }
        // Disk I/O and parsing never hold the cache lock. The key includes
        // configuration/network revisions; old flows retain their own trust.
        let ca = if let Some(path) = &node.ca_file {
            Some(passgo_transport::tls::load_ca_async(path).await?)
        } else {
            node.ca_pem.as_ref().map(|pem| pem.as_bytes().to_vec())
        };
        let tls = passgo_transport::ClientTls::new(ca.as_deref(), carrier)?;
        if self.budget.under_memory_pressure() {
            return Ok(tls.with_parameters(parameters));
        }
        self.tls_configs.insert(tls_key, tls.clone(), 1, generation);
        Ok(tls.with_parameters(parameters))
    }
    pub(in crate::client) async fn connection(
        &self,
        key: &PoolKey,
        node: &Node,
        token: &str,
        carrier: Carrier,
        family: Family,
        mode: ConnectionMode<'_>,
    ) -> Result<(Arc<ClientConnection>, Capabilities)> {
        self.connection_logged(key, node, token, carrier, family, mode, None)
            .await
    }

    // The optional context belongs to this caller, including a bounded pool
    // wait. It never enters the shared pool or changes connection ownership.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::client) async fn connection_logged(
        &self,
        key: &PoolKey,
        node: &Node,
        token: &str,
        carrier: Carrier,
        family: Family,
        mode: ConnectionMode<'_>,
        log: Option<super::super::telemetry::LogContext>,
    ) -> Result<(Arc<ClientConnection>, Capabilities)> {
        let setup = &Setup::new(self, carrier, mode).context(log);
        let epoch = self.pool_epoch.load(Ordering::Acquire);
        let creation = {
            let mut pending = self.connecting.lock().await;
            pending.retain(|_, lock| lock.strong_count() > 0);
            let creation_key = match node.port_strategy {
                crate::config::PortStrategy::Random => key.clone(),
                crate::config::PortStrategy::Ordered => key.at_port(0),
            };
            if let Some(lock) = pending.get(&creation_key).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                pending.insert(creation_key, Arc::downgrade(&lock));
                lock
            }
        };
        let _creating = setup.wait("pool-wait", creation.lock()).await?;
        let cached = {
            let mut pool = self.pool.lock().await;
            // A new flow chooses its endpoint before reuse. Looking across all
            // ports here would pin random selection to the first live carrier.
            let preferred = if key.port == 0 { node.port } else { key.port };
            let lookup = match node.port_strategy {
                crate::config::PortStrategy::Random => vec![preferred],
                crate::config::PortStrategy::Ordered => {
                    node.protocol_endpoint_ports(key.protocol, preferred)
                }
            };
            for port in &lookup {
                let cache_key = key.at_port(*port);
                if let Some(entries) = pool.get_mut(&cache_key) {
                    entries.retain(|(c, ..)| c.strong_count() > 0);
                    if entries.is_empty() {
                        pool.remove(&cache_key);
                    }
                }
            }
            let mut candidates: Vec<_> = lookup
                .iter()
                .flat_map(|port| pool.get(&key.at_port(*port)))
                .flatten()
                .filter_map(|(connection, caps, at, created)| {
                    connection
                        .upgrade()
                        .map(|connection| (connection, caps.clone(), *at, *created))
                })
                .collect();
            candidates.sort_by_key(|(connection, ..)| {
                let port = lookup
                    .iter()
                    .position(|port| *port == connection.peer.port())
                    .unwrap_or(usize::MAX);
                match node.port_strategy {
                    crate::config::PortStrategy::Ordered => (port, connection.active_streams()),
                    crate::config::PortStrategy::Random => (connection.active_streams(), port),
                }
            });
            candidates
        };
        for (conn, caps, at, created) in cached {
            if matches!(mode, ConnectionMode::Avoid(blocked) if blocked.iter().any(|old| Arc::ptr_eq(old, &conn)))
                || !super::reuse::eligible(created.elapsed(), node.bootstrap_resolver.is_some())
            // H2 readiness may be contending for the request handle. It must
            // not extend the per-key creation lease past the dial deadline.
                || setup.wait("reuse", conn.is_closed()).await?
                || !setup.wait("reuse", conn.has_capacity(key.streams)).await?
            {
                continue;
            }
            let caps = if !matches!(mode, ConnectionMode::FreshCapabilities)
                && at.elapsed() < Duration::from_secs(5)
            {
                caps
            } else {
                let refresh = match setup
                    .refresh_capabilities(
                        conn.try_capabilities(&authority_at(node, conn.peer.port()), token),
                    )
                    .await
                {
                    Ok(Err(passgo_transport::Error::Busy)) => continue,
                    Ok(Ok(body)) => Capabilities::decode(&body),
                    Ok(Err(error)) => Err(error.into()),
                    Err(error) => Err(error.into()),
                };
                let fresh = match refresh {
                    Ok(caps) => caps,
                    Err(error) => {
                        self.retire_connection(&key.at_port(conn.peer.port()), &conn)
                            .await;
                        return Err(error);
                    }
                };
                self.remember_connection(
                    &key.at_port(conn.peer.port()),
                    &conn,
                    &fresh,
                    created,
                    epoch,
                )
                .await;
                fresh
            };
            self.retain_connection(&key.at_port(conn.peer.port()), &conn, epoch)
                .await;
            return Ok((conn, caps));
        }
        let tls = setup
            .wait("tls-config", self.prepared_tls(key, node, carrier))
            .await??;
        let addresses = setup
            .wait("resolve", async {
                if let Ok(ip) = node.host.parse::<std::net::IpAddr>() {
                    Ok(vec![std::net::SocketAddr::new(ip, node.port)])
                } else if let Some(peer) = node.bootstrap_resolver {
                    let target =
                        Target::new(node.host.clone(), node.port).map_err(std::io::Error::other)?;
                    crate::dns::direct::resolve_at(&target, peer).await
                } else if passgo_socket::managed() {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(tokio::net::lookup_host((node.host.as_str(), node.port))
                        .await?
                        .take(8)
                        .collect())
                }
            })
            .await
            .map_err(|_| Reject::Dns)??;
        let mut addresses: Vec<_> = addresses
            .into_iter()
            .filter(|a| match family {
                Family::Auto => true,
                Family::Ipv4Only => a.is_ipv4(),
                Family::Ipv6Only => a.is_ipv6(),
            })
            .take(8)
            .collect();
        if addresses.is_empty() {
            return Err(Reject::Dns.into());
        }
        let ips: Vec<_> = addresses.iter().map(|address| address.ip()).collect();
        addresses = node
            .protocol_endpoint_ports(key.protocol, key.port)
            .into_iter()
            .flat_map(|port| {
                ips.iter()
                    .map(move |ip| std::net::SocketAddr::new(*ip, port))
            })
            .collect();
        let path_key =
            |address: &std::net::SocketAddr| format!("{}:{address}", key.at_port(address.port()));
        let keys: Vec<_> = addresses.iter().map(path_key).collect();
        let order =
            self.address_selector
                .lock()
                .await
                .order(&keys, Strategy::Fallback, Instant::now());
        addresses.retain(|a| order.contains(&path_key(a)));
        addresses.sort_by_key(|a| order.iter().position(|k| *k == path_key(a)));
        let capability_token = setup.overlap_capabilities(addresses.len()).then_some(token);
        let (conn, path, response) = crate::dial::connect(addresses, setup.dial_by, 2, |addr| {
            let attempt = setup.connect_candidate(addr, node, tls.clone(), capability_token);
            let key = path_key(&addr);
            async move {
                match attempt.await {
                    Ok((conn, body)) => Ok((conn, key, body)),
                    Err(e) => {
                        let error = Error::from(e);
                        if !setup.waiting_for_capabilities() && terminal_rejection(&error).is_none()
                        {
                            self.address_selector
                                .lock()
                                .await
                                .failure(key, Instant::now());
                        }
                        Err(error)
                    }
                }
            }
        })
        .await
        .inspect_err(|e| setup.dial_failed(e))?;
        let caps = match response {
            Some(body) => Capabilities::decode(&body)?,
            None => {
                setup
                    .capabilities(self.read_capabilities(&conn, node, token))
                    .await??
            }
        };
        self.address_selector.lock().await.path_reachable(&path);
        self.remember_connection(
            &key.at_port(conn.peer.port()),
            &conn,
            &caps,
            Instant::now(),
            epoch,
        )
        .await;
        self.retain_connection(&key.at_port(conn.peer.port()), &conn, epoch)
            .await;
        Ok((conn, caps))
    }
    async fn remember_connection(
        &self,
        key: &PoolKey,
        conn: &Arc<ClientConnection>,
        caps: &Capabilities,
        created: Instant,
        epoch: u64,
    ) {
        let mut pool = self.pool.lock().await;
        // An in-flight dial or refresh must not restore an invalidated entry.
        if self.pool_epoch.load(Ordering::Acquire) == epoch
            && key.current(&self.state.read().expect("state lock"))
        {
            let entries = pool.entry(key.into()).or_default();
            entries.retain(|(c, ..)| c.strong_count() > 0);
            let weak = Arc::downgrade(conn);
            let refreshed = (weak.clone(), caps.clone(), Instant::now(), created);
            if let Some(entry) = entries.iter_mut().find(|(c, ..)| c.ptr_eq(&weak)) {
                *entry = refreshed;
            } else {
                entries.push(refreshed);
            }
        }
    }
    async fn read_capabilities(
        &self,
        conn: &Arc<ClientConnection>,
        node: &Node,
        token: &str,
    ) -> Result<Capabilities> {
        Capabilities::decode(
            &conn
                .capabilities(&authority_at(node, conn.peer.port()), token)
                .await?,
        )
    }
}

impl Capabilities {
    fn decode(body: &[u8]) -> Result<Self> {
        let caps: Self = serde_json::from_slice(body).map_err(|_| Reject::Capability)?;
        if caps.wire_version != passgo_protocol::WIRE_VERSION {
            return Err(Reject::Version.into());
        }
        if caps.instance.len() != 32
            || !caps.instance.bytes().all(|b| b.is_ascii_hexdigit())
            || caps.generation == 0
            || caps.protocols.len() > Protocol::ALL.len()
            || caps
                .protocols
                .iter()
                .enumerate()
                .any(|(i, p)| caps.protocols[..i].contains(p))
            || caps.anchor_attach && !caps.protocols.contains(&Protocol::Anchor)
            || caps.folio_repair && !caps.protocols.contains(&Protocol::Folio)
            || caps.resources.as_ref().is_some_and(|r| !r.valid())
        {
            return Err(Reject::Capability.into());
        }
        Ok(caps)
    }
}

#[cfg(test)]
#[test]
fn capacity_reports_allow_dynamic_limits_and_validate_usage() {
    let report = Capabilities {
        wire_version: passgo_protocol::WIRE_VERSION,
        instance: "a".repeat(32),
        generation: 1,
        protocols: vec![Protocol::Anchor],
        tcp: true,
        udp: true,
        anchor_attach: true,
        folio_repair: false,
        resources: Some(passgo_control::FlowCapacity {
            pending_limit: 2048,
            ..Default::default()
        }),
    };
    let bytes = serde_json::to_vec(&report).expect("encode");
    let decoded = Capabilities::decode(&bytes).expect("adaptive capacity");
    assert!(decoded.resources == report.resources);
    let mut invalid = report;
    invalid
        .resources
        .as_mut()
        .expect("resources")
        .connection_buffer_used = 1;
    assert!(Capabilities::decode(&serde_json::to_vec(&invalid).expect("encode")).is_err());
}
