mod diagnostics;
mod flows;
mod lifecycle;
mod opening;
mod rules;
use crate::{
    budget::Budget,
    config::ServerConfig,
    policy::Policy,
    session::{self, Link},
    *,
};
use bytes::Bytes;
use passgo_protocol::{Kind, Protocol, wire::Frame};
use passgo_transport::{Gateway, Identity, Incoming};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
#[derive(Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub wire_version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<passgo_control::FlowCapacity>,
    pub instance: String,
    pub generation: u64,
    pub protocols: Vec<Protocol>,
    pub tcp: bool,
    pub udp: bool,
    pub anchor_attach: bool,
    pub folio_repair: bool,
}
struct DeviceState {
    hash: [u8; 32],
    identity: Identity,
}
use passgo_adapters::server::LeaseCommand;
struct Lease {
    protocol: Protocol,
    device: String,
    tx: mpsc::Sender<LeaseCommand>,
}
pub struct Server {
    // Serializes final management commits, never data-plane DNS/socket I/O.
    updates: Mutex<()>,
    config: RwLock<ServerConfig>,
    devices: RwLock<HashMap<String, Arc<DeviceState>>>,
    pub policy: Arc<Policy>,
    budget: Arc<Budget>,
    leases: Mutex<HashMap<[u8; 32], Lease>>,
    slots: Arc<crate::resources::Pool>,
    instance: String,
    generation: std::sync::atomic::AtomicU64,
    logger: Mutex<Option<mpsc::Sender<passgo_control::EventView>>>,
    log_sequence: std::sync::atomic::AtomicU64,
    log_dropped: std::sync::atomic::AtomicU64,
}
pub struct RunningServer {
    pub server: Arc<Server>,
    pub addresses: Vec<SocketAddr>,
    cancel: CancellationToken,
    tasks: tokio::task::JoinSet<Result<()>>,
}
impl RunningServer {
    /// A critical task exiting invalidates the running service.
    pub async fn failure(&mut self) -> Result<()> {
        lifecycle::failure(&mut self.tasks).await
    }
    pub async fn shutdown(mut self) {
        self.server.budget.set_memory_active(false);
        self.cancel.cancel();
        while self.tasks.join_next().await.is_some() {}
    }
}
impl Drop for RunningServer {
    fn drop(&mut self) {
        self.server.budget.set_memory_active(false);
        self.cancel.cancel();
    }
}
fn device(d: &config::Device) -> Result<Arc<DeviceState>> {
    let hash = d.verifier()?;
    Ok(Arc::new(DeviceState {
        hash,
        identity: Identity {
            id: d.id.clone(),
            cancel: CancellationToken::new(),
        },
    }))
}
impl Server {
    /// Local process counters, never included in remote capability responses.
    pub fn backpressure(&self) -> passgo_control::BackpressureView {
        self.budget.backpressure()
    }

    pub async fn start(config: ServerConfig) -> Result<RunningServer> {
        config.validate()?;
        let slots = crate::resources::Pool::server(&config.resources);
        let policy = Policy::for_server(config.egress.clone(), &slots)?;
        let mut devices = HashMap::new();
        for d in &config.devices {
            devices.insert(d.id.clone(), device(d)?);
        }
        let cert = lifecycle::read_tls(&config.certificate, 64 * 1024).await?;
        let key = lifecycle::read_tls(&config.private_key, 16 * 1024).await?;
        let h2tls = passgo_transport::tls::server(&cert, &key, b"h2")?;
        let h3tls = passgo_transport::tls::server(&cert, &key, b"h3")?;
        let mut listeners = Vec::new();
        let resources = config.resources.clone();
        let capacity = slots.clone();
        let settings = passgo_transport::ListenerSettings::live(h3tls.clone(), move || {
            let bytes = capacity.buffer_limit();
            passgo_transport::Parameters::new(resources.window_limit(bytes), resources.congestion)
                .with_budget(bytes)
        })?;
        let mut addresses = Vec::new();
        for addr in &config.listen {
            let (tcp, quic, actual) = passgo_transport::server_listeners_with_parameters(
                *addr,
                h3tls.clone(),
                settings.current(),
            )?;
            addresses.push(actual);
            listeners.push((tcp, quic, actual.port()));
        }
        let server = Arc::new(Self {
            updates: Mutex::new(()),
            budget: Budget::new(config.upload_bytes_per_second),
            config: RwLock::new(config.clone()),
            devices: RwLock::new(devices),
            policy,
            leases: Mutex::new(HashMap::new()),
            slots,
            instance: hex::encode(rand::random::<[u8; 16]>()),
            generation: std::sync::atomic::AtomicU64::new(1),
            logger: Mutex::new(None),
            log_sequence: std::sync::atomic::AtomicU64::new(0),
            log_dropped: std::sync::atomic::AtomicU64::new(0),
        });
        server.budget.bind_resources(server.slots.clone());
        let admission = server.slots.clone();
        let (incoming, mut rx) = passgo_transport::RequestQueue::charged(move || {
            admission.try_ingress(crate::resources::FLOW_METADATA)
        });
        let cancel = CancellationToken::new();
        let mut tasks = tokio::task::JoinSet::new();
        let updater = server.clone();
        let update_cancel = cancel.clone();
        tasks.spawn(async move {
            updater.run_rule_updates(update_cancel).await;
            Ok(())
        });
        for (tcp, quic, port) in listeners {
            let auth = server.clone();
            let caps = server.clone();
            let downloads = server.clone();
            let connection_resources = server.slots.clone();
            let g = Gateway {
                reserve_connection: Arc::new(move |phase| {
                    use passgo_transport::ConnectionPhase;
                    Some(match phase {
                        ConnectionPhase::Handshake => Box::new(
                            connection_resources.try_ingress(crate::resources::FLOW_METADATA)?,
                        ),
                        ConnectionPhase::Authenticated(carrier, parameters) => {
                            Box::new(connection_resources.try_connection(carrier, parameters)?)
                        }
                    })
                }),
                authenticate: Arc::new(move |token| auth.authenticate(token)),
                capabilities: Arc::new(move |identity| {
                    let mut capabilities = caps.capabilities_for(identity);
                    if let Ok(config) = caps.config.read() {
                        capabilities
                            .protocols
                            .retain(|protocol| config.protocol_allowed_at(*protocol, port));
                    } else {
                        capabilities.protocols.clear();
                    }
                    capabilities.anchor_attach = capabilities.protocols.contains(&Protocol::Anchor);
                    capabilities.folio_repair = capabilities.protocols.contains(&Protocol::Folio);
                    serde_json::to_vec(&capabilities)
                        .map(Bytes::from)
                        .unwrap_or_default()
                }),
                download: Some(Arc::new(move |path| {
                    let config = downloads.config.read().ok()?;
                    let published = config.subscription.as_ref()?;
                    // Reload/revocation and exports observe the same configuration.
                    if !config.devices.iter().any(|d| d.id == published.device_id) {
                        return None;
                    }
                    published.download(path)
                })),
                incoming: incoming.clone(),
                path: config.path.clone(),
            };
            let h3_gateway = g.clone();
            let tls = h2tls.clone();
            let parameters = settings.clone();
            let c = cancel.clone();
            tasks.spawn(async move {
                passgo_transport::serve_h2_with_parameters(tcp, tls, g, c, parameters)
                    .await
                    .map_err(Error::from)
            });
            let g = h3_gateway;
            let parameters = settings.clone();
            let c = cancel.clone();
            tasks.spawn(async move {
                passgo_transport::serve_h3_with_parameters(quic, g, c, parameters)
                    .await
                    .map_err(Error::from)
            });
        }
        let s = server.clone();
        let c = cancel.clone();
        tasks.spawn(async move {
            let mut requests = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = c.cancelled() => break,
                    Some(_) = requests.join_next(), if !requests.is_empty() => {},
                    request = rx.recv() => {
                        let Some((request, permit)) = request else { break };
                        let s = s.clone();
                        let c = c.clone();
                        requests.spawn(async move {
                            tokio::select! {
                                biased;
                                _ = c.cancelled() => {},
                                _ = s.handle(request, permit) => {},
                            }
                        });
                    }
                }
            }
            requests.abort_all();
            while requests.join_next().await.is_some() {}
            Ok(())
        });
        Ok(RunningServer {
            server,
            addresses,
            cancel,
            tasks,
        })
    }
    fn authenticate(&self, token: &str) -> Option<Identity> {
        let raw = hex::decode(token).ok()?;
        if raw.len() != 32 {
            return None;
        }
        let hash: [u8; 32] = Sha256::digest(&raw).into();
        let devices = self.devices.read().ok()?;
        let mut found = None;
        for d in devices.values() {
            if bool::from(d.hash.ct_eq(&hash)) && !d.identity.cancel.is_cancelled() {
                found = Some(d.identity.clone())
            }
        }
        found
    }
    pub fn capabilities(&self) -> Capabilities {
        let protocols = self
            .config
            .read()
            .map(|c| c.protocols.clone())
            .unwrap_or_default();
        Capabilities {
            wire_version: passgo_protocol::WIRE_VERSION,
            resources: None,
            instance: self.instance.clone(),
            generation: self.generation.load(std::sync::atomic::Ordering::Acquire),
            anchor_attach: protocols.contains(&Protocol::Anchor),
            folio_repair: protocols.contains(&Protocol::Folio),
            protocols,
            tcp: true,
            udp: true,
        }
    }
    fn capabilities_for(&self, identity: &Identity) -> Capabilities {
        let mut capabilities = self.capabilities();
        capabilities.resources = Some(self.slots.view(Some(&identity.id)));
        capabilities
    }
    pub fn reload(&self, config: ServerConfig) -> Result<()> {
        config.validate()?;
        let old = self.config.read().map_err(|_| Error::Cancelled)?;
        let generation = self.generation.load(std::sync::atomic::Ordering::Acquire);
        if config.listen != old.listen
            || config.protocol_ports != old.protocol_ports
            || config.resources != old.resources
            || config.certificate != old.certificate
            || config.private_key != old.private_key
            || config.path != old.path
        {
            return Err(Error::Config(
                "listener/protocol-port/TLS/path changes require restart",
            ));
        }
        drop(old);
        let mut new = HashMap::new();
        {
            let old = self.devices.read().map_err(|_| Error::Cancelled)?;
            for d in &config.devices {
                let fresh = device(d)?;
                new.insert(
                    d.id.clone(),
                    old.get(&d.id)
                        .filter(|v| v.hash == fresh.hash)
                        .cloned()
                        .unwrap_or(fresh),
                );
            }
        }
        let policy = self.policy.prepare(config.egress.clone())?;
        let _commit = self.updates.lock().map_err(|_| Error::Cancelled)?;
        if self.generation.load(std::sync::atomic::Ordering::Acquire) != generation {
            return Err(Error::Config("configuration changed during reload"));
        }
        self.policy.install(policy)?;
        let mut devices = self.devices.write().map_err(|_| Error::Cancelled)?;
        for (id, d) in devices.iter() {
            if new.get(id).is_none_or(|v| v.hash != d.hash) {
                d.identity.cancel.cancel();
            }
        }
        *devices = new;
        self.budget.set_rate(config.upload_bytes_per_second);
        *self.config.write().map_err(|_| Error::Cancelled)? = config;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        Ok(())
    }
    async fn handle(
        self: Arc<Self>,
        request: Incoming,
        permit: crate::resources::IngressReservation,
    ) {
        // Cancellation owns the entire request, including dial and detached Anchor leases.
        // A revoked transport must not keep its target socket alive for the lease timeout.
        let revoked = request.identity.cancel.clone();
        tokio::select! {
            biased;
            _ = revoked.cancelled() => {},
            _ = self.handle_authorized(request, permit) => {},
        }
    }
    async fn reject(&self, request: &mut Incoming, reason: passgo_protocol::Error) {
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            session::send_control(
                &request.stream,
                &self.budget,
                Arc::from(request.identity.id.as_str()),
                &Frame::failure(request.protocol, reason),
            )
            .await?;
            request.stream.finish().await?;
            // Keep the receive driver alive while the peer consumes the
            // rejection and closes its request. Dropping an unread OPEN can
            // reset the HTTP stream before the failure reaches the peer.
            loop {
                match request.stream.recv().await {
                    Ok(_) => {}
                    Err(passgo_transport::Error::Eof) => return Result::<()>::Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
        })
        .await;
    }
    async fn handle_authorized(
        self: Arc<Self>,
        mut request: Incoming,
        permit: crate::resources::IngressReservation,
    ) {
        // The ingress comes from the transport listener, never HTTP authority.
        // Apply it before session control as well as new target allocation.
        let allowed = self
            .config
            .read()
            .is_ok_and(|config| config.protocol_allowed_at(request.protocol, request.local_port));
        if !allowed {
            self.reject(&mut request, passgo_protocol::Error::Capability)
                .await;
            return;
        }
        let result = tokio::time::timeout(Duration::from_secs(5), request.stream.recv()).await;
        let frame = match result {
            Ok(Ok(event)) if !event.native => event.frame,
            _ => return,
        };
        if frame.protocol != request.protocol {
            return;
        }
        let control = match request.protocol.control(&frame) {
            Ok(control) => control,
            Err(error) => {
                self.reject(&mut request, error).await;
                return;
            }
        };
        if let Some(control) = control {
            let tx = self.leases.lock().ok().and_then(|leases| {
                leases
                    .get(&control.session)
                    .filter(|lease| {
                        lease.device == request.identity.id && lease.protocol == request.protocol
                    })
                    .map(|lease| lease.tx.clone())
            });
            let Some(tx) = tx else {
                self.reject(&mut request, passgo_protocol::Error::Expired)
                    .await;
                return;
            };
            let command = match control.kind {
                passgo_protocol::registry::ControlKind::Download => LeaseCommand::Bind {
                    stream: request.stream,
                    frame,
                },
                passgo_protocol::registry::ControlKind::Status => LeaseCommand::Status {
                    stream: request.stream,
                },
                passgo_protocol::registry::ControlKind::Attach => LeaseCommand::Attach {
                    stream: request.stream,
                    frame,
                },
            };
            let _ = tokio::time::timeout(Duration::from_secs(5), tx.send(command)).await;
            return;
        }
        let enabled = self.capabilities().protocols.contains(&request.protocol);
        let negotiation = if enabled {
            session::negotiate(&frame, &request.stream)
        } else {
            Err(passgo_protocol::Error::Capability.into())
        };
        let (target, mut n) = match negotiation {
            Ok(n) => n,
            Err(e) => {
                self.reject(&mut request, session::reason(&e)).await;
                return;
            }
        };
        n.window = n.window.min(
            self.config
                .read()
                .expect("server config")
                .resources
                .window_limit(self.slots.buffer_limit()),
        );
        n.contract = n.contract.tighten(n.window);
        n.tx_grant = n.tx_grant.min(n.window.min(passgo_protocol::WINDOW) as u64);
        n.rx_grant = n.rx_grant.min(n.window.min(passgo_protocol::WINDOW) as u64);
        let authorized = self
            .devices
            .read()
            .is_ok_and(|devices| devices.contains_key(&request.identity.id));
        if !authorized {
            return;
        }
        n.budget_owner = Arc::from(request.identity.id.as_str());
        let log =
            diagnostics::RequestLog::new(&request, n.kind, target.port, n.budget_owner.clone());
        let deadline = tokio::time::Instant::now() + crate::dial::OPEN_TIMEOUT;
        let mut handshake = Some(permit);
        let permits = opening::run_before(
            &mut request.stream,
            deadline,
            self.slots.acquire_reserved_with(
                n.budget_owner.clone(),
                n.kind,
                crate::resources::negotiated_reservation(&n),
                || {
                    drop(handshake.take());
                },
            ),
        )
        .await;
        let permit = match permits {
            Ok(permit) => permit,
            Err(Error::Cancelled) => return,
            Err(error) => {
                self.record_failure(&log, "admission", &error);
                self.reject(&mut request, session::reason(&error)).await;
                return;
            }
        };
        // Release handshake capacity for STATUS/ATTACH before DNS and dial.
        drop(handshake);
        let opening = async {
            match n.kind {
                Kind::Tcp => self
                    .policy
                    .tcp(&target)
                    .await
                    .map(|socket| flows::Socket::Tcp(socket.into_socket())),
                Kind::Udp => self.policy.udp(&target).await.map(flows::Socket::Udp),
            }
        };
        // A reset/EOF during DNS or dial owns cancellation, not an eventual
        // failed OK write. Reliable business records before OK are invalid;
        // early native datagrams remain isolated in the transport queue.
        let socket = opening::run_before(&mut request.stream, deadline, opening).await;
        let socket = match socket {
            Ok(s) => s,
            Err(Error::Cancelled) => return,
            Err(e) => {
                let stage = match &e {
                    Error::Protocol(passgo_protocol::Error::Dns) => "target-resolve",
                    Error::Protocol(passgo_protocol::Error::Denied) => "target-authorize",
                    Error::Dial(_) => "target-dial",
                    _ => "target-connect",
                };
                self.record_failure(&log, stage, &e);
                self.reject(&mut request, session::reason(&e)).await;
                return;
            }
        };
        let (tx, rx) = mpsc::channel(1);
        let key = if n.p.descriptor().session_handle() {
            let key = rand::random::<[u8; 32]>();
            n.lease = Some(key);
            if let Ok(mut leases) = self.leases.lock() {
                leases.insert(
                    key,
                    Lease {
                        protocol: n.p,
                        device: request.identity.id.clone(),
                        tx,
                    },
                );
            }
            Some(key)
        } else {
            None
        };
        let lease = LeaseGuard {
            server: self.clone(),
            key,
        };
        let link = Link {
            stream: request.stream,
            n,
            budget: self.budget.clone(),
            network_generation: 0,
            budget_wait_micros: Default::default(),
        };
        // Authorization and target allocation are complete. Arm the inbox
        // before publishing readiness, so an immediate native reply cannot race it.
        link.budget.activate_datagrams(&link.stream);
        let reply = match session::ok_frame(&link.n) {
            Ok(reply) => reply,
            Err(error) => {
                self.record_failure(&log, "open-reply", &error);
                return;
            }
        };
        if let Err(error) = link.send(&reply).await {
            self.record_failure(&log, "open-reply", &error);
            return;
        }
        permit.active();
        let idle = Duration::from_secs(self.config.read().expect("server config").udp_idle_secs);
        if let Err(failure) = flows::run(socket, link, rx, self.policy.clone(), &permit, idle).await
        {
            // No more STATUS/ATTACH after a terminal target failure.
            drop(lease);
            let mut record = diagnostics::ForwardLog {
                server: &self,
                context: log,
                error: failure.error,
            };
            if let Some((started, stream)) = failure.reset {
                let _closing = permit.into_closing();
                let mut link = stream;
                let report = record
                    .context
                    .reset
                    .insert(session::close::ResetReport::new(started));
                report
                    .exchange(&mut link, session::reason(&record.error))
                    .await;
            } else {
                drop(permit);
            }
        }
    }
}
struct LeaseGuard {
    server: Arc<Server>,
    key: Option<[u8; 32]>,
}
impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key
            && let Ok(mut leases) = self.server.leases.lock()
        {
            leases.remove(&key);
        }
    }
}
