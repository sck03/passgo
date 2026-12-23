use super::*;

// Leave time for an already proven carrier. Limit only speculative setup,
// including the per-key lock, not authenticated HTTP or the sole target OPEN.
const CARRIER_TRIAL: Duration = Duration::from_secs(2);

impl Client {
    pub(super) async fn prepared_tls(
        &self,
        key: &str,
        node: &Node,
        carrier: Carrier,
    ) -> Result<passgo_transport::ClientTls> {
        let generation = self.tls_configs.generation();
        if let Some(tls) = self.tls_configs.get(key) {
            return Ok(tls);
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
            return Ok(tls);
        }
        self.tls_configs
            .insert(key.into(), tls.clone(), 1, generation);
        Ok(tls)
    }
    pub(in crate::client) async fn connection(
        &self,
        key: &str,
        node: &Node,
        token: &str,
        carrier: Carrier,
        family: Family,
        mode: ConnectionMode,
    ) -> Result<(Arc<ClientConnection>, Capabilities)> {
        let started = tokio::time::Instant::now();
        let deadline = started + crate::dial::OPEN_TIMEOUT;
        let dial_deadline = if mode == ConnectionMode::CarrierTrial {
            deadline.min(started + CARRIER_TRIAL)
        } else {
            deadline
        };
        let epoch = self.pool_epoch.load(Ordering::Acquire);
        let creation = {
            let mut pending = self.connecting.lock().await;
            pending.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = pending.get(key).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                pending.insert(key.into(), Arc::downgrade(&lock));
                lock
            }
        };
        let _creating = tokio::time::timeout_at(dial_deadline, creation.lock())
            .await
            .map_err(|_| Reject::Timeout)?;
        let cached = {
            let mut pool = self.pool.lock().await;
            pool.retain(|_, (c, _, _, _)| c.strong_count() > 0);
            pool.get(key).and_then(|(c, caps, at, created)| {
                c.upgrade().map(|c| (c, caps.clone(), *at, *created))
            })
        };
        if let Some((conn, caps, at, created)) = cached
            && (node.bootstrap_resolver.is_none() || created.elapsed() < Duration::from_secs(60))
            && !conn.is_closed().await
        {
            if mode != ConnectionMode::FreshCapabilities && at.elapsed() < Duration::from_secs(5) {
                return Ok((conn, caps));
            }
            let caps =
                tokio::time::timeout_at(deadline, self.read_capabilities(&conn, node, token))
                    .await
                    .map_err(|_| Reject::Timeout)??;
            self.pool.lock().await.insert(
                key.into(),
                (Arc::downgrade(&conn), caps.clone(), Instant::now(), created),
            );
            return Ok((conn, caps));
        }
        let tls = tokio::time::timeout_at(dial_deadline, self.prepared_tls(key, node, carrier))
            .await
            .map_err(|_| Reject::Timeout)??;
        let addresses = tokio::time::timeout_at(dial_deadline, async {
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
        let path_key = |address: &std::net::SocketAddr| format!("{key}:{address}");
        let keys: Vec<_> = addresses.iter().map(path_key).collect();
        let order =
            self.address_selector
                .lock()
                .await
                .order(&keys, Strategy::Fallback, Instant::now());
        addresses.retain(|a| order.contains(&path_key(a)));
        addresses.sort_by_key(|a| order.iter().position(|k| *k == path_key(a)));
        let (conn, path) = crate::dial::connect(addresses, dial_deadline, 2, |addr| {
            let name = node.server_name.clone();
            let tls = tls.clone();
            let key = path_key(&addr);
            let health = self.address_selector.clone();
            async move {
                match ClientConnection::connect_prepared(addr, &name, tls).await {
                    Ok(conn) => Ok((conn, key)),
                    Err(e) => {
                        if !matches!(
                            e,
                            passgo_transport::Error::Tls | passgo_transport::Error::Auth
                        ) {
                            health.lock().await.failure(key, Instant::now());
                        }
                        Err(e.into())
                    }
                }
            }
        })
        .await?;
        let caps = tokio::time::timeout_at(deadline, self.read_capabilities(&conn, node, token))
            .await
            .map_err(|_| Reject::Timeout)??;
        self.address_selector.lock().await.path_reachable(&path);
        self.pool.lock().await.insert(
            key.into(),
            (
                Arc::downgrade(&conn),
                caps.clone(),
                Instant::now(),
                Instant::now(),
            ),
        );
        self.retain_connection(key, &conn, epoch).await;
        Ok((conn, caps))
    }
    async fn read_capabilities(
        &self,
        conn: &Arc<ClientConnection>,
        node: &Node,
        token: &str,
    ) -> Result<Capabilities> {
        let caps: Capabilities =
            serde_json::from_slice(&conn.capabilities(&authority(node), token).await?)
                .map_err(|_| Reject::Capability)?;
        if caps.instance.len() != 32
            || !caps.instance.bytes().all(|b| b.is_ascii_hexdigit())
            || caps.generation == 0
            || caps.protocols.len() > 3
            || caps
                .protocols
                .iter()
                .enumerate()
                .any(|(i, p)| caps.protocols[..i].contains(p))
            || caps.anchor_attach && !caps.protocols.contains(&Protocol::Anchor)
            || caps.folio_repair && !caps.protocols.contains(&Protocol::Folio)
        {
            return Err(Reject::Capability.into());
        }
        Ok(caps)
    }
}
