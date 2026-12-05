use super::*;
use crate::selector::{Objective, Sample};
struct Prepared {
    conn: Arc<ClientConnection>,
    caps: Capabilities,
    node: Node,
    protocol: Protocol,
    token: String,
    stream: passgo_transport::Stream,
}
fn terminal_identity(e: &Error) -> bool {
    matches!(
        e,
        Error::Transport(passgo_transport::Error::Tls | passgo_transport::Error::Auth)
    )
}
impl Capabilities {
    pub(super) fn supports(&self, p: Protocol, o: &FlowOptions) -> bool {
        self.protocols.contains(&p)
            && (!o.require_repair || self.folio_repair)
            && (!o.require_resume || self.anchor_attach)
            && match o.kind {
                Kind::Tcp => self.tcp,
                Kind::Udp => self.udp,
            }
    }
}
impl FlowOptions {
    fn needs_datagrams(&self) -> bool {
        self.require_repair || self.modes == [passgo_protocol::Mode::NativeDgram]
    }
    fn objective(&self) -> Objective {
        match (self.kind, self.class) {
            (Kind::Udp, _) => Objective::DatagramCoverage,
            (Kind::Tcp, passgo_protocol::quota::Class::Bulk) => Objective::Goodput,
            (Kind::Tcp, _) => Objective::FirstByte,
        }
    }
}
impl Context {
    pub(super) async fn recover_before(
        &self,
        previous: &Negotiated,
        cursor: u64,
        fin: Option<u64>,
        deadline: tokio::time::Instant,
    ) -> Result<(Link, u64, Option<u64>)> {
        tokio::time::timeout_at(deadline, async {
            loop {
                match self.client.reconnect(self, previous, cursor, fin).await {
                    Err(e) if super::flows::lost(&e) => {
                        tokio::time::sleep(Duration::from_millis(100)).await
                    }
                    result => return result,
                }
            }
        })
        .await
        .map_err(|_| Reject::Expired)?
    }
    pub(super) async fn observe(&self, carrier: Carrier, sample: Sample) {
        let scope = flow_scope(&self.state, &self.options);
        let node = format!("{scope}/{}", self.node.name);
        self.client
            .selector
            .lock()
            .await
            .observe(&candidate_key(&node, self.protocol, carrier), sample);
        self.client
            .node_selector
            .lock()
            .await
            .observe(&node, sample);
    }
}

impl Client {
    async fn prepared_tls(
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
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::new();
            tokio::fs::File::open(path)
                .await?
                .take(16385)
                .read_to_end(&mut bytes)
                .await?;
            if bytes.len() > 16384 {
                return Err(passgo_transport::Error::Tls.into());
            }
            Some(bytes)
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
    pub(super) async fn open_link(
        self: &Arc<Self>,
        state: &ClientState,
        target: &Target,
        options: FlowOptions,
        node: Option<&str>,
        p: Option<Protocol>,
    ) -> Result<Ready> {
        let Prepared {
            conn,
            caps,
            node,
            protocol: p,
            stream,
            ..
        } = self.prepare(state, &options, node, p, true).await?;
        let started = Instant::now();
        let config = &state.config;
        let authority = authority(&node);
        let link = self.negotiate(stream, p, target, &options).await?;
        let scope = flow_scope(state, &options);
        let node_key = format!("{scope}/{}", node.name);
        let elapsed = started.elapsed();
        let now = Instant::now();
        self.selector.lock().await.success_in(
            &node_key,
            candidate_key(&node_key, p, conn.carrier),
            elapsed,
            now,
        );
        self.node_selector
            .lock()
            .await
            .success_in(&scope, node_key, elapsed, now);
        let carrier = conn.carrier;
        let node_name = node.name.clone();
        let context = Context {
            client: self.clone(),
            node,
            options,
            protocol: p,
            instance: caps.instance,
            authority,
            path: config.path.clone(),
            state: state.clone(),
        };
        Ok(Ready {
            link,
            context,
            node_name,
            carrier,
        })
    }
    /// Once the target OPEN is sent, an ambiguous response is terminal.
    pub(super) async fn negotiate(
        &self,
        mut stream: passgo_transport::Stream,
        p: Protocol,
        target: &Target,
        options: &FlowOptions,
    ) -> Result<Link> {
        let mut offered = options.clone();
        let packet_limit = offered.bind_path(stream.native_limit())?;
        let open = session::open_frame(p, target, &offered, packet_limit);
        stream.activate_datagrams();
        session::send_control(&stream, &self.budget, Arc::from("local"), &open).await?;
        let event = tokio::time::timeout(Duration::from_secs(8), stream.recv_control())
            .await
            .map_err(|_| Reject::Timeout)??;
        if event.native {
            return Err(Reject::Protocol.into());
        }
        let n = session::read_ok(&event.frame, p, &offered)?;
        n.validate_path(stream.native_limit(), packet_limit)?;
        Ok(Link {
            stream,
            n,
            budget: self.budget.clone(),
        })
    }
    async fn prepare(
        self: &Arc<Self>,
        state: &ClientState,
        options: &FlowOptions,
        node_filter: Option<&str>,
        protocol_filter: Option<Protocol>,
        new_flow: bool,
    ) -> Result<Prepared> {
        let config = &state.config;
        let scope = flow_scope(state, options);
        let goal = options.objective();
        let mut nodes: Vec<_> = config
            .nodes
            .iter()
            .take(if config.node_strategy == Strategy::Manual {
                1
            } else {
                usize::MAX
            })
            .filter(|n| node_filter.is_none_or(|s| s == n.name))
            .map(|n| (format!("{scope}/{}", n.name), n))
            .collect();
        self.node_selector.lock().await.rank(
            &scope,
            &mut nodes,
            config.node_strategy,
            goal,
            Instant::now(),
        );
        let protocols = if config.protocol_strategy == Strategy::Manual {
            &config.protocols[..1]
        } else {
            &config.protocols[..]
        };
        let strategy = if config.protocol_strategy == Strategy::Auto {
            Strategy::Auto
        } else {
            Strategy::Fallback
        };
        let mut plans = Vec::with_capacity(nodes.len());
        for (node_key, node) in nodes {
            let mut candidates: Vec<_> = protocols
                .iter()
                .copied()
                .filter(|&p| options.allows(p) && protocol_filter.is_none_or(|pin| pin == p))
                .flat_map(|p| config.carriers.iter().copied().map(move |c| (p, c)))
                .filter(|&(_, c)| c != Carrier::H2 || !options.needs_datagrams())
                .map(|(p, c)| (candidate_key(&node_key, p, c), (p, c)))
                .collect();
            self.selector.lock().await.rank(
                &node_key,
                &mut candidates,
                strategy,
                goal,
                Instant::now(),
            );
            if !candidates.is_empty() {
                plans.push(url_test::Plan {
                    node,
                    key: node_key,
                    paths: candidates,
                });
            }
        }
        let test_nodes = new_flow && config.node_strategy == Strategy::UrlTest;
        let test_paths = new_flow && config.protocol_strategy == Strategy::UrlTest;
        let selection_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        if test_nodes {
            plans = tokio::time::timeout_at(
                selection_deadline,
                self.rank_nodes_by_url(state, &scope, plans, test_paths),
            )
            .await
            .map_err(|_| Reject::Timeout)??;
        }
        let mut last = Error::Protocol(Reject::ModeUnavailable);
        for mut plan in plans {
            if test_paths
                && !test_nodes
                && tokio::time::timeout_at(
                    selection_deadline,
                    self.test_paths(state, &mut plan, true),
                )
                .await
                .map_err(|_| Reject::Timeout)??
                .is_none()
            {
                continue;
            }
            let url_test::Plan {
                node,
                key: node_key,
                paths: candidates,
            } = plan;
            let token = token(node, &self.credentials)?;
            let Some(node_probe) = self
                .node_selector
                .lock()
                .await
                .probe(&node_key, Instant::now())
            else {
                continue;
            };
            let mut failed_carriers = Vec::new();
            let mut authenticated = false;
            for (health, (p, carrier)) in candidates {
                if failed_carriers.contains(&carrier) {
                    continue;
                }
                let Some(probe) = self.selector.lock().await.probe(&health, Instant::now()) else {
                    continue;
                };
                let key = pool_key(state, node, carrier);
                let result = self
                    .connection(
                        &key,
                        node,
                        &token,
                        carrier,
                        config.family,
                        probe.fresh() || node_probe.fresh(),
                    )
                    .await;
                let (conn, caps) = match result {
                    Ok(ready) => ready,
                    Err(e) if terminal_identity(&e) => return Err(e),
                    Err(e) => {
                        self.selector.lock().await.failure(health, Instant::now());
                        failed_carriers.push(carrier);
                        last = e;
                        continue;
                    }
                };
                self.observe_capabilities(state, node, &conn, &caps).await;
                authenticated = true;
                if !caps.supports(p, options)
                    || (options.needs_datagrams() && conn.native_limit().await <= 256)
                {
                    continue;
                }
                let now = Instant::now();
                let path_ready = self.selector.lock().await.confirmed(&health, &probe, now);
                let node_ready =
                    self.node_selector
                        .lock()
                        .await
                        .confirmed(&node_key, &node_probe, now);
                if !node_ready {
                    break;
                }
                if !path_ready {
                    continue;
                }
                // CONNECT contains no target. Only this phase may try another candidate.
                match conn.open(&authority(node), &config.path, &token, p).await {
                    Ok(stream) if !options.needs_datagrams() || stream.native_limit() > 256 => {
                        return Ok(Prepared {
                            conn,
                            caps,
                            node: node.clone(),
                            protocol: p,
                            token,
                            stream,
                        });
                    }
                    Ok(_) => continue,
                    Err(e @ (passgo_transport::Error::Tls | passgo_transport::Error::Auth)) => {
                        return Err(e.into());
                    }
                    Err(e) => {
                        self.selector.lock().await.failure(health, now);
                        last = e.into();
                    }
                }
            }
            if !authenticated && !failed_carriers.is_empty() {
                self.node_selector
                    .lock()
                    .await
                    .failure(node_key, Instant::now());
            }
        }
        Err(last)
    }
    pub(super) async fn connection(
        &self,
        key: &str,
        node: &Node,
        token: &str,
        carrier: Carrier,
        family: Family,
        fresh: bool,
    ) -> Result<(Arc<ClientConnection>, Capabilities)> {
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
        if let Some((conn, caps, at)) = cached {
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
    pub(super) async fn reconnect(
        self: &Arc<Self>,
        context: &Context,
        n: &Negotiated,
        cursor: u64,
        fin: Option<u64>,
    ) -> Result<(Link, u64, Option<u64>)> {
        self.pool
            .lock()
            .await
            .retain(|key, _| !key.starts_with(&format!("{}:", context.node.name)));
        let mut state = context.state.clone();
        let network = self.state();
        state.network_generation = network.network_generation;
        state.network_cancel = network.network_cancel;
        let Prepared {
            conn,
            caps,
            token,
            stream: mut query,
            ..
        } = self
            .prepare(
                &state,
                &context.options,
                Some(&context.node.name),
                Some(Protocol::Anchor),
                false,
            )
            .await?;
        if caps.instance != context.instance {
            return Err(Reject::Expired.into());
        }
        let lease = bytes::Bytes::copy_from_slice(&n.lease.ok_or(Reject::Expired)?);
        session::send_control(
            &query,
            &self.budget,
            Arc::from("local"),
            &Frame::new(
                Protocol::Anchor,
                "STATUS",
                vec![V::U(1), V::B(lease.clone())],
            ),
        )
        .await?;
        let event = tokio::time::timeout(Duration::from_secs(5), query.recv())
            .await
            .map_err(|_| passgo_transport::Error::Timeout)??;
        if event.native || event.frame.protocol != Protocol::Anchor {
            return Err(Reject::Protocol.into());
        }
        let response = event.frame;
        if response.op == "ERROR" {
            return Err(Reject::parse(response.text(0)?).into());
        }
        if response.op != "STATE"
            || response.uint(0)? != 1
            || !matches!(response.text(2)?, "attached" | "detached")
        {
            return Err(Reject::Protocol.into());
        }
        let expected = response.uint(1)?;
        drop(query);
        let mut stream = conn
            .open(&context.authority, &context.path, &token, Protocol::Anchor)
            .await?;
        let attempt = bytes::Bytes::copy_from_slice(&rand::random::<[u8; 16]>());
        stream.activate_datagrams();
        session::send_control(
            &stream,
            &self.budget,
            Arc::from("local"),
            &Frame::new(
                Protocol::Anchor,
                "ATTACH",
                vec![
                    V::U(1),
                    V::B(lease),
                    V::U(expected),
                    V::B(attempt),
                    V::U(cursor),
                    fin.map_or(V::Null, V::U),
                    V::A(n.allowed.iter().map(|m| V::from(m.text())).collect()),
                ],
            ),
        )
        .await?;
        let event = tokio::time::timeout(Duration::from_secs(5), stream.recv_control())
            .await
            .map_err(|_| passgo_transport::Error::Timeout)??;
        let f = event.frame;
        if f.protocol != Protocol::Anchor {
            return Err(Reject::Protocol.into());
        }
        if f.op == "ERROR" {
            return Err(Reject::parse(f.text(0)?).into());
        }
        if event.native
            || f.op != "ATTACHED"
            || f.uint(0)? != 1
            || f.uint(1)? != passgo_protocol::checked_add(expected, 1)?
        {
            return Err(Reject::Protocol.into());
        }
        let mut next = n.clone();
        next.epoch = f.uint(1)?;
        next.mode = passgo_protocol::Mode::parse(f.text(4)?)?;
        if !n.allowed.contains(&next.mode) {
            return Err(Reject::ModeUnavailable.into());
        }
        if next.mode == passgo_protocol::Mode::NativeDgram {
            if stream.native_limit() <= 256 {
                return Err(Reject::ModeUnavailable.into());
            }
            next.max_packet = next
                .max_packet
                .min(session::native_payload(stream.native_limit()));
        }
        Ok((
            Link {
                stream,
                n: next,
                budget: self.budget.clone(),
            },
            f.uint(2)?,
            f.get(3)?.opt_u()?,
        ))
    }
}

pub(super) fn pool_key(state: &ClientState, node: &Node, carrier: Carrier) -> String {
    format!(
        "{}:{carrier:?}:{:?}:{}:{}",
        node.name, state.config.family, state.generation, state.network_generation
    )
}
fn flow_scope(state: &ClientState, o: &FlowOptions) -> String {
    format!(
        "{}/{}/{:?}/{:?}/{:?}/{}/{}/{}/{}/{:?}/{}",
        state.generation,
        state.network_generation,
        state.config.family,
        o.kind,
        o.modes,
        o.repair,
        o.require_repair,
        o.queue_ms,
        o.require_resume,
        o.class,
        o.min_packet
    )
}
fn candidate_key(node_key: &str, p: Protocol, carrier: Carrier) -> String {
    format!("{node_key}/{p:?}/{carrier:?}")
}
#[cfg(test)]
mod tests;
