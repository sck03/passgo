use super::*;
mod key;
mod pool;
mod resume;
pub(super) mod retention;
mod reuse;
mod setup;
pub(super) use key::PoolKey;
pub(super) fn pool_key(
    state: &ClientState,
    node: &Node,
    carrier: Carrier,
    protocol: Protocol,
) -> PoolKey {
    PoolKey::new(state, node, carrier, protocol)
}
use crate::selector::{Objective, Sample};
#[derive(Clone, Copy)]
pub(super) enum ConnectionMode<'a> {
    Normal,
    FreshCapabilities,
    CarrierTrial,
    /// Skip a carrier that could not allocate a request before sending headers.
    Avoid(&'a [Arc<ClientConnection>]),
}
struct Prepared {
    scope: selection::Key,
    reason: String,
    conn: Arc<ClientConnection>,
    caps: Capabilities,
    node: selection::NodeRef,
    protocol: Protocol,
    token: String,
    stream: passgo_transport::Stream,
    node_opening: Option<crate::selector::Opening>,
    path_opening: Option<crate::selector::Opening>,
}
fn terminal_identity(e: &Error) -> bool {
    matches!(
        e,
        Error::Transport(
            passgo_transport::Error::Tls
                | passgo_transport::Error::Auth
                | passgo_transport::Error::Wire(
                    Reject::DeviceLimit
                        | Reject::GlobalLimit
                        | Reject::QueueLimit
                        | Reject::QueueTimeout
                )
        )
    )
}
impl Capabilities {
    pub(super) fn supports(&self, p: Protocol, o: &FlowOptions) -> bool {
        self.protocols.contains(&p)
            && (!o.require_repair
                || p.descriptor().repair
                    && (!p.descriptor().legacy_repair_flag() || self.folio_repair))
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
    pub(super) async fn observe(&self, carrier: Carrier, sample: Sample) {
        if self.protocol.descriptor().directional() && matches!(sample, Sample::Goodput(_)) {
            return;
        }
        let scope = &self.selection_scope;
        let node = scope.node(self.node.index);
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
    pub(super) async fn open_link(
        self: &Arc<Self>,
        state: &ClientState,
        target: &Target,
        options: FlowOptions,
        node: Option<&str>,
        p: Option<Protocol>,
        log: &mut super::telemetry::LogContext,
    ) -> Result<Ready> {
        log.stage = "node-connect";
        let Prepared {
            conn,
            caps,
            node,
            protocol: p,
            stream,
            reason,
            scope,
            node_opening,
            path_opening,
            ..
        } = self
            .prepare(state, &options, node, p, true, Some(*log))
            .await?;
        log.setup_trace = Some(log.trace);
        log.protocol = Some(p);
        log.node = state
            .config
            .nodes
            .iter()
            .position(|candidate| candidate.name == node.name);
        log.carrier = Some(conn.carrier);
        log.trace = stream.trace;
        log.stage = "target-open";
        let started = Instant::now();
        let config = &state.config;
        let mut link = self
            .negotiate(stream, p, target, &options, state.network_generation)
            .await?;
        if p.descriptor().directional() {
            self.bind_download(state, &node, conn.clone(), &caps.instance, &mut link)
                .await?;
        }
        let node_key = scope.node(node.index);
        let elapsed = started.elapsed();
        let now = Instant::now();
        let mut selector = self.selector.lock().await;
        drop(path_opening);
        selector.success_in(
            &node_key,
            candidate_key(&node_key, p, conn.carrier),
            elapsed,
            now,
        );
        drop(selector);
        let mut selector = self.node_selector.lock().await;
        drop(node_opening);
        selector.success_in(&scope, node_key, elapsed, now);
        drop(selector);
        let carrier = conn.carrier;
        let node_name = node.name.clone();
        let context = Context {
            client: self.clone(),
            node,
            options,
            protocol: p,
            instance: caps.instance,
            selection_scope: scope,
            path: config.path.clone(),
            state: state.clone(),
        };
        Ok(Ready {
            link,
            context,
            node_name,
            carrier,
            reason,
        })
    }
    /// Once the target OPEN is sent, an ambiguous response is terminal.
    pub(super) async fn negotiate(
        &self,
        mut stream: passgo_transport::Stream,
        p: Protocol,
        target: &Target,
        options: &FlowOptions,
        network_generation: u64,
    ) -> Result<Link> {
        let mut offered = options.clone();
        let packet_limit = offered.bind_protocol(p, stream.native_limit())?;
        let open = session::open_frame(p, target, &offered, packet_limit);
        stream.activate_datagrams();
        session::send_control(&stream, &self.budget, crate::budget::local_owner(), &open).await?;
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
            network_generation,
            budget_wait_micros: Default::default(),
        })
    }
    #[allow(clippy::too_many_arguments)]
    async fn prepare(
        self: &Arc<Self>,
        state: &ClientState,
        options: &FlowOptions,
        node_filter: Option<&str>,
        protocol_filter: Option<Protocol>,
        new_flow: bool,
        log: Option<super::telemetry::LogContext>,
    ) -> Result<Prepared> {
        let config = &state.config;
        let group =
            node_filter.and_then(|name| config.proxy_groups.iter().find(|g| g.name == name));
        let node_strategy = group.map_or(config.node_strategy, |g| g.strategy);
        let selection = group
            .map(|g| {
                (
                    2,
                    config
                        .proxy_groups
                        .iter()
                        .position(|n| std::ptr::eq(n, g))
                        .expect("group") as u8,
                )
            })
            .unwrap_or_else(|| {
                node_filter.map_or((0, 0), |name| {
                    (
                        1,
                        config
                            .nodes
                            .iter()
                            .position(|n| n.name == name)
                            .map_or(u8::MAX, |i| i as u8),
                    )
                })
            });
        let scope = selection::Key::new(state, options, selection);
        let goal = options.objective();
        let members = group.map_or_else(|| config.nodes.iter().collect(), |g| g.members(config));
        let mut nodes: Vec<_> = members
            .into_iter()
            .take(
                if group.is_none() && config.node_strategy == Strategy::Manual {
                    1
                } else {
                    usize::MAX
                },
            )
            .filter(|n| group.is_some() || node_filter.is_none_or(|name| name == n.name))
            .map(|n| {
                (
                    scope.node(
                        config
                            .nodes
                            .iter()
                            .position(|v| std::ptr::eq(v, n))
                            .expect("node") as u8,
                    ),
                    n,
                )
            })
            .collect();
        let mut node_reason = self.node_selector.lock().await.rank(
            &scope,
            &mut nodes,
            node_strategy,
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
            let reason = self.selector.lock().await.rank_paths(
                &node_key,
                &mut candidates,
                strategy,
                goal,
                config.carriers[0],
                Instant::now(),
            );
            if !candidates.is_empty() {
                plans.push(url_test::Plan {
                    node,
                    key: node_key,
                    paths: candidates,
                    reason,
                });
            }
        }
        let test_nodes = new_flow && node_strategy == Strategy::UrlTest;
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
        let mut first_node_opening = None;
        if new_flow && node_strategy == Strategy::Auto {
            let mut ranked: Vec<_> = plans
                .into_iter()
                .map(|plan| (plan.key.clone(), plan))
                .collect();
            let mut selector = self.node_selector.lock().await;
            node_reason = selector.rank(&scope, &mut ranked, node_strategy, goal, Instant::now());
            first_node_opening = ranked
                .first()
                .map(|(key, _)| (key.clone(), selector.opening(key, Instant::now())));
            plans = ranked.into_iter().map(|(_, plan)| plan).collect();
        }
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
                paths: mut candidates,
                mut reason,
            } = plan;
            let node_opening = if new_flow && node_strategy == Strategy::Auto {
                Some(match first_node_opening.take() {
                    Some((key, opening)) if key == node_key => opening,
                    _ => self
                        .node_selector
                        .lock()
                        .await
                        .opening(&node_key, Instant::now()),
                })
            } else {
                None
            };
            let mut first_path_opening = None;
            let mut first_is_trial = false;
            if new_flow && config.protocol_strategy == Strategy::Auto {
                let mut selector = self.selector.lock().await;
                let now = Instant::now();
                reason = selector.rank_paths(
                    &node_key,
                    &mut candidates,
                    strategy,
                    goal,
                    config.carriers[0],
                    now,
                );
                if let Some(((key, (p, carrier)), rest)) = candidates.split_first() {
                    first_is_trial = rest.iter().any(|(other, (q, alternative))| {
                        p == q
                            && carrier != alternative
                            && selector.unproven_with_fallback(key, other, now)
                    });
                }
                first_path_opening = candidates
                    .first()
                    .map(|(key, _)| (key.clone(), selector.opening(key, now)));
            }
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
            for (position, (health, (p, carrier))) in candidates.into_iter().enumerate() {
                let path_opening = if new_flow && config.protocol_strategy == Strategy::Auto {
                    Some(match first_path_opening.take() {
                        Some((key, opening)) if key == health => opening,
                        _ => self.selector.lock().await.opening(&health, Instant::now()),
                    })
                } else {
                    None
                };
                let carrier_scope = (carrier, (!node.protocol_ports.is_empty()).then_some(p));
                if failed_carriers.contains(&carrier_scope) {
                    continue;
                }
                let Some(probe) = self.selector.lock().await.probe(&health, Instant::now()) else {
                    continue;
                };
                let key = pool_key(state, node, carrier, p);
                let log = log.map(|mut log| {
                    log.protocol = Some(p);
                    log.node = config
                        .nodes
                        .iter()
                        .position(|candidate| candidate.name == node.name);
                    log
                });
                let mode = if probe.fresh() || node_probe.fresh() {
                    ConnectionMode::FreshCapabilities
                } else if position == 0 && first_is_trial {
                    ConnectionMode::CarrierTrial
                } else {
                    ConnectionMode::Normal
                };
                let result = self
                    .connection_logged(&key, node, &token, carrier, config.family, mode, log)
                    .await;
                let (mut conn, mut caps) = match result {
                    Ok(ready) => ready,
                    Err(e) if terminal_identity(&e) => return Err(e),
                    Err(e) => {
                        self.selector.lock().await.failure(health, Instant::now());
                        failed_carriers.push(carrier_scope);
                        last = e;
                        continue;
                    }
                };
                self.observe_capabilities(state, node, &key, &conn, &caps)
                    .await;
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
                let mut reservations = 0;
                let mut blocked = Vec::new();
                let opened = loop {
                    let opened = conn
                        .open_limited(
                            &authority_at(node, conn.peer.port()),
                            &config.path,
                            &token,
                            p,
                            config.resources.streams,
                        )
                        .await;
                    if !matches!(opened, Err(passgo_transport::Error::Busy)) {
                        break opened;
                    }
                    reservations += 1;
                    if reservations == 32 {
                        break Err(passgo_transport::Error::Timeout);
                    }
                    blocked.push(conn.clone());
                    (conn, caps) = self
                        .connection_logged(
                            &key,
                            node,
                            &token,
                            carrier,
                            config.family,
                            ConnectionMode::Avoid(&blocked),
                            log,
                        )
                        .await?;
                    if !caps.supports(p, options) {
                        break Err(passgo_transport::Error::Capability);
                    }
                    self.observe_capabilities(state, node, &key, &conn, &caps)
                        .await;
                };
                match opened {
                    Ok(stream) if !options.needs_datagrams() || stream.native_limit() > 256 => {
                        return Ok(Prepared {
                            reason: format!(
                                "node:{};path:{}",
                                if node_filter.is_some() && group.is_none() {
                                    "RULE_PIN"
                                } else if test_nodes {
                                    "HTTP_DELAY_TOLERANCE"
                                } else {
                                    node_reason
                                },
                                if protocol_filter.is_some()
                                    || config.protocol_strategy == Strategy::Manual
                                {
                                    "PINNED"
                                } else if test_paths {
                                    "HTTP_DELAY_TOLERANCE"
                                } else {
                                    reason
                                }
                            ),
                            scope: scope.clone(),
                            conn,
                            caps,
                            node: selection::NodeRef::new(state.config.clone(), node),
                            protocol: p,
                            token,
                            stream,
                            node_opening,
                            path_opening,
                        });
                    }
                    Ok(_) => continue,
                    Err(
                        e @ (passgo_transport::Error::Tls
                        | passgo_transport::Error::Auth
                        | passgo_transport::Error::Wire(
                            Reject::DeviceLimit
                            | Reject::GlobalLimit
                            | Reject::QueueLimit
                            | Reject::QueueTimeout,
                        )),
                    ) => {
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
}
fn candidate_key(node_key: &selection::Key, p: Protocol, carrier: Carrier) -> selection::Key {
    node_key.path(p, carrier)
}
#[cfg(test)]
mod tests;
