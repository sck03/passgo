use super::*;

impl Client {
    pub(super) async fn prepared_tls(
        &self,
        key: &str,
        node: &Node,
        carrier: Carrier,
    ) -> Result<passgo_transport::ClientTls> {
        {
            let mut cache = self.tls_configs.lock().await;
            cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(5));
            if let Some((_, tls)) = cache.get(key) {
                return Ok(tls.clone());
            }
        }
        // Disk I/O and parsing never hold the cache lock. The key includes
        // configuration/network revisions; old flows retain their own trust.
        let ca = if let Some(path) = &node.ca_file {
            Some(passgo_transport::tls::load_ca_async(path).await?)
        } else {
            None
        };
        let tls = passgo_transport::ClientTls::new(ca.as_deref(), carrier)?;
        let mut cache = self.tls_configs.lock().await;
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(key.into(), (Instant::now(), tls.clone()));
        Ok(tls)
    }
    pub(in crate::client) async fn connection(
        &self,
        key: &str,
        node: &Node,
        token: &str,
        carrier: Carrier,
        family: Family,
        fresh: bool,
    ) -> Result<(Arc<ClientConnection>, Capabilities)> {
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
        let _creating = creation.lock().await;
        let cached = {
            let mut pool = self.pool.lock().await;
            pool.retain(|_, (c, _, _)| c.strong_count() > 0);
            pool.get(key)
                .and_then(|(c, caps, at)| c.upgrade().map(|c| (c, caps.clone(), *at)))
        };
        if let Some((conn, caps, at)) = cached
            && !conn.is_closed().await
        {
            if !fresh && at.elapsed() < Duration::from_secs(5) {
                return Ok((conn, caps));
            }
            let caps = self.read_capabilities(&conn, node, token).await?;
            self.pool.lock().await.insert(
                key.into(),
                (Arc::downgrade(&conn), caps.clone(), Instant::now()),
            );
            return Ok((conn, caps));
        }
        let tls = self.prepared_tls(key, node, carrier).await?;
        let addresses = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((node.host.as_str(), node.port)),
        )
        .await
        .map_err(|_| Reject::Dns)??;
        let mut addresses: Vec<_> = addresses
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
        let mut attempts = tokio::task::JoinSet::new();
        for (i, addr) in addresses.into_iter().enumerate() {
            let name = node.server_name.clone();
            let tls = tls.clone();
            let key = path_key(&addr);
            let health = self.address_selector.clone();
            attempts.spawn(async move {
                tokio::time::sleep(Duration::from_millis(i as u64 * 250)).await;
                match ClientConnection::connect_prepared(addr, &name, tls).await {
                    Ok(conn) => Ok((conn, key)),
                    Err(e) => {
                        if !matches!(
                            e,
                            passgo_transport::Error::Tls | passgo_transport::Error::Auth
                        ) {
                            health.lock().await.failure(key, Instant::now());
                        }
                        Err(e)
                    }
                }
            });
        }
        let mut winner = None;
        while let Some(result) = attempts.join_next().await {
            match result {
                Ok(Ok(conn)) => {
                    winner = Some(conn);
                    break;
                }
                Ok(Err(passgo_transport::Error::Tls)) => {
                    attempts.abort_all();
                    return Err(passgo_transport::Error::Tls.into());
                }
                _ => {}
            }
        }
        attempts.abort_all();
        let (conn, path) = winner.ok_or(passgo_transport::Error::Connect)?;
        let caps = self.read_capabilities(&conn, node, token).await?;
        self.address_selector.lock().await.path_reachable(&path);
        self.pool.lock().await.insert(
            key.into(),
            (Arc::downgrade(&conn), caps.clone(), Instant::now()),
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
