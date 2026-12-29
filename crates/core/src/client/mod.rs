mod admission;
mod capabilities;
mod connections;
mod control;
mod direct;
mod endpoints;
mod flows;
mod ingress;
pub use ingress::{IngressDrop, UdpAssociations, UdpInbox};
mod bindings;
mod periodic;
pub(crate) mod pipe;
mod quality;
mod rules;
mod selection;
mod snapshot;
mod subscription;
mod telemetry;
mod udp;
mod url_test;
pub use crate::session::Options as FlowOptions;
use crate::{
    budget::Budget,
    config::{ClientConfig, Family, Node, Strategy},
    selector::Selector,
    server::Capabilities,
    session::{self, Link, Negotiated},
    *,
};
pub use flows::{TcpTunnel, TcpWindows};
use passgo_control::{Command, FlowView, Response, Snapshot};
use passgo_protocol::{
    Error as Reject, Kind, Protocol, Target,
    wire::{Frame, Value as V},
};
pub use passgo_runtime::io::{BoxIo, Io};
use passgo_transport::{Carrier, ClientConnection};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, RwLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore, watch};
use tokio_util::sync::CancellationToken;
pub use udp::UdpTunnel;
type PoolEntry = (Weak<ClientConnection>, Capabilities, Instant, Instant);
type Pool = HashMap<connections::PoolKey, Vec<PoolEntry>>;
const PROBE_SLOTS: usize = 4;
const CONTROL_SLOTS: usize = 16;
const INGRESS_SLOTS: usize = 64;
/// Frontends may read credentials from an OS vault; the core never exposes them in snapshots.
pub type TokenProvider = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// One immutable configuration and cancellation domain per admitted flow.
#[derive(Clone)]
pub(crate) struct ClientState {
    pub(crate) config: Arc<ClientConfig>,
    pub(crate) generation: u64,
    active_revision: Arc<str>,
    pending_revision: Option<Arc<str>>,
    /// Changes only when path/observation semantics change; CAS uses generation.
    pub(crate) path_generation: u64,
    pub(crate) running: bool,
    pub(crate) process_identity: bool,
    pub(crate) cancel: CancellationToken,
    pub(crate) network_generation: u64,
    pub(crate) network_cancel: CancellationToken,
    url_tests: Arc<url_test::Measurements>,
}
pub struct Client {
    credentials: TokenProvider,
    state: RwLock<ClientState>,
    sequence: watch::Sender<u64>,
    schedule: watch::Sender<()>,
    pub budget: Arc<Budget>,
    pool: Mutex<Pool>,
    warm: Arc<Mutex<BTreeMap<connections::PoolKey, connections::retention::Warm>>>,
    pool_epoch: AtomicU64,
    connecting: Mutex<HashMap<connections::PoolKey, Weak<Mutex<()>>>>,
    connection_count: Arc<std::sync::atomic::AtomicUsize>,
    selector: Mutex<crate::selector::ScopedSelector<selection::Key>>,
    node_selector: Mutex<crate::selector::ScopedSelector<selection::Key>>,
    address_selector: Arc<Mutex<Selector>>,
    control_lock: Mutex<()>,
    control_slots: Arc<Semaphore>,
    store: Option<Arc<crate::config::store::Store>>,
    profile_id: String,
    instance: String,
    next_flow: AtomicU64,
    network_monitor: std::sync::atomic::AtomicBool,
    flows: RwLock<BTreeMap<u64, telemetry::FlowRecord>>,
    traffic: Arc<telemetry::Counters>,
    ingress: ingress::Counters,
    rates: std::sync::Mutex<telemetry::RateMeter>,
    diagnostics: RwLock<telemetry::Diagnostics>,
    capabilities: RwLock<BTreeMap<(String, String), capabilities::Observation>>,
    pub(crate) dns_cache: std::sync::Mutex<crate::dns::cache::Cache>,
    slots: Arc<crate::resources::Pool>,
    ingress_slots: Arc<Semaphore>,
    probe_slots: Semaphore,
    tls_configs: crate::cache::Cache<connections::PoolKey, passgo_transport::ClientTls>,
    pub fake_ip: Arc<crate::dns::FakeIp>,
    rule_updates: rules::UpdateState,
    subscription_updates: rules::UpdateState,
}
#[derive(Clone)]
pub(super) struct Context {
    pub client: Arc<Client>,
    pub node: selection::NodeRef,
    pub options: FlowOptions,
    pub protocol: Protocol,
    pub instance: String,
    selection_scope: selection::Key,
    pub path: String,
    state: ClientState,
}
struct Ready {
    reason: String,
    link: Link,
    context: Context,
    node_name: String,
    carrier: Carrier,
}
pub(super) struct FlowGuard {
    client: Arc<Client>,
    id: u64,
    _permit: crate::resources::Permit,
    counters: Arc<telemetry::Counters>,
    cancel: CancellationToken,
    reason: Option<String>,
    log_context: telemetry::LogContext,
}
impl Drop for FlowGuard {
    fn drop(&mut self) {
        let closed = self
            .client
            .flows
            .write()
            .ok()
            .and_then(|mut flows| flows.remove(&self.id));
        let mut log = self.log_context;
        log.carrier = closed
            .as_ref()
            .and_then(|record| match record.view.carrier.as_str() {
                "H2" => Some(Carrier::H2),
                "H3" => Some(Carrier::H3),
                _ => None,
            });
        if let Some(d) = closed
            .as_ref()
            .and_then(|record| record.snapshot().datagrams)
        {
            self.client.event(
                Some(self.id),
                &format!("UDP_PATH sent={} recv={}", d.sent, d.received),
            );
            for (reason, count) in [
                ("UDP_QUEUE_DROP", d.queue_dropped),
                ("UDP_TOO_LARGE", d.too_large),
                ("UDP_SEND_FAILED", d.send_failed),
                ("UDP_APP_DROP", d.application_dropped),
            ] {
                if count != 0 {
                    self.client.event_context(
                        Some(self.id),
                        &format!("{reason} count={count}"),
                        Some(log),
                    );
                }
            }
        }
        self.client.event_context(
            Some(self.id),
            self.reason.as_deref().unwrap_or("CANCELLED"),
            Some(log),
        );
    }
}
impl Client {
    pub fn new(config: ClientConfig) -> Result<Arc<Self>> {
        Self::with_credentials(config, Arc::new(|name| std::env::var(name).ok()))
    }
    /// Persistent daemon entry point. Library callers can keep using in-memory configuration.
    pub fn from_file(path: &std::path::Path) -> Result<Arc<Self>> {
        Self::from_file_with_credentials(path, Arc::new(|name| std::env::var(name).ok()))
    }
    pub fn from_file_with_credentials(
        path: &std::path::Path,
        credentials: TokenProvider,
    ) -> Result<Arc<Self>> {
        let (store, config) = crate::config::store::Store::open(path)?;
        Self::build(config, credentials, Some(Arc::new(store)), None)
    }
    pub fn with_credentials(config: ClientConfig, credentials: TokenProvider) -> Result<Arc<Self>> {
        Self::build(config, credentials, None, None)
    }
    /// Prepare a daemon replacement without opening the same persistent FakeIP journal twice.
    /// The caller owns listener shutdown/startup; neither instance gains a second journal writer.
    pub fn replacement_from_file(&self, path: &std::path::Path) -> Result<Arc<Self>> {
        let (store, config) = crate::config::store::Store::open_for(path, self.store.as_deref())?;
        let old = self.config();
        let same_store = old.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
            == config.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
            && old.dns.as_ref().map(|d| d.fake_ip_range)
                == config.dns.as_ref().map(|d| d.fake_ip_range);
        Self::build(
            config,
            self.credentials.clone(),
            Some(Arc::new(store)),
            same_store.then(|| self.fake_ip.clone()),
        )
    }
    fn build(
        mut config: ClientConfig,
        credentials: TokenProvider,
        store: Option<Arc<crate::config::store::Store>>,
        shared_fake_ip: Option<Arc<crate::dns::FakeIp>>,
    ) -> Result<Arc<Self>> {
        config.routing.load(std::path::Path::new("."))?;
        config.routing.prepare(&config.rules, config.dns.as_ref())?;
        config.validate()?;
        config.validate_runtime(passgo_socket::managed())?;
        validate_secrets(&config, &credentials)?;
        let fake_ip = match shared_fake_ip {
            Some(shared) => shared,
            None => Arc::new(
                match config.dns.as_ref().and_then(|d| d.fake_ip_store.as_deref()) {
                    Some(path) => crate::dns::FakeIp::persistent_with_range(
                        32768,
                        path,
                        config
                            .dns
                            .as_ref()
                            .map_or(crate::dns::FakeIp::IPV4_POOL, |d| d.fake_ip_range),
                    )?,
                    None => crate::dns::FakeIp::with_range(
                        32768,
                        config
                            .dns
                            .as_ref()
                            .map_or(crate::dns::FakeIp::IPV4_POOL, |d| d.fake_ip_range),
                    )?,
                },
            ),
        };
        let (sequence, _) = watch::channel(1);
        let budget = Budget::new(config.upload_bytes_per_second);
        budget.set_adaptive(config.adaptive_upload, 1);
        let process_identity = config_needs_process(&config);
        let slots = crate::resources::Pool::client(&config.resources);
        budget.bind_resources(slots.clone());
        Ok(Arc::new(Self {
            profile_id: store
                .as_ref()
                .map(|s| passgo_control::profile::identity(s.path()))
                .unwrap_or_default(),
            credentials,
            budget,
            state: RwLock::new(ClientState {
                config: Arc::new(config),
                generation: 1,
                active_revision: store
                    .as_ref()
                    .map(|s| s.revision())
                    .unwrap_or_default()
                    .into(),
                pending_revision: None,
                path_generation: 1,
                running: true,
                process_identity,
                cancel: CancellationToken::new(),
                network_generation: 1,
                network_cancel: CancellationToken::new(),
                url_tests: Default::default(),
            }),
            sequence,
            schedule: watch::Sender::new(()),
            pool: Mutex::new(HashMap::new()),
            warm: Arc::new(Mutex::new(BTreeMap::new())),
            pool_epoch: AtomicU64::new(0),
            connecting: Mutex::new(HashMap::new()),
            connection_count: Default::default(),
            selector: Mutex::new(Default::default()),
            node_selector: Mutex::new(Default::default()),
            address_selector: Arc::new(Mutex::new(Selector::default())),
            control_lock: Mutex::new(()),
            control_slots: Arc::new(Semaphore::new(CONTROL_SLOTS)),
            store,
            instance: hex::encode(rand::random::<[u8; 16]>()),
            next_flow: AtomicU64::new(1),
            network_monitor: false.into(),
            flows: RwLock::new(BTreeMap::new()),
            traffic: Arc::new(telemetry::Counters::default()),
            rates: Default::default(),
            ingress: Default::default(),
            diagnostics: RwLock::new(telemetry::Diagnostics::default()),
            capabilities: RwLock::new(BTreeMap::new()),
            dns_cache: std::sync::Mutex::new(crate::dns::cache::Cache::default()),
            slots,
            ingress_slots: Arc::new(Semaphore::new(INGRESS_SLOTS)),
            probe_slots: Semaphore::new(PROBE_SLOTS),
            tls_configs: crate::cache::Cache::new(32, usize::MAX, Duration::from_secs(5)),
            fake_ip,
            rule_updates: rules::UpdateState::default(),
            subscription_updates: rules::UpdateState::default(),
        }))
    }
    pub fn config(&self) -> ClientConfig {
        self.state
            .read()
            .expect("state lock")
            .config
            .as_ref()
            .clone()
    }
    pub fn needs_process_identity(&self) -> bool {
        self.state.read().expect("state lock").process_identity
    }
    /// The daemon calls this only after stopping listeners and committing the handoff.
    pub async fn retire(&self) {
        let _serial = self.control_lock.lock().await;
        if let Some(store) = &self.store {
            store.retire();
        }
        self.changed();
    }
    pub fn configuration_changed(&self) -> Result<bool> {
        self.store
            .as_ref()
            .map_or(Ok(false), |store| store.changed())
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.state.read().expect("state lock").cancel.clone()
    }
    /// Bound concurrent ingress setup. Established tunnels use byte reservations.
    pub fn try_admit_ingress(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.ingress_slots.clone().try_acquire_owned().ok()
    }
    pub(crate) fn state(&self) -> ClientState {
        self.state.read().expect("state lock").clone()
    }
    pub fn changed(&self) {
        self.sequence.send_modify(|n| *n = n.saturating_add(1));
    }
    pub async fn open_tcp(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
    ) -> Result<TcpTunnel> {
        self.open_tcp_routed(target, options, false, self.state())
            .await
    }
    pub(crate) async fn open_proxy_tcp(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
        state: ClientState,
    ) -> Result<TcpTunnel> {
        self.open_tcp_routed(target, options, true, state).await
    }
    async fn open_tcp_routed(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
    ) -> Result<TcpTunnel> {
        options.validate()?;
        if !state.running {
            return Err(Error::Cancelled);
        }
        let cancel = state.cancel.clone();
        let network = state.network_cancel.clone();
        let mut log = telemetry::LogContext::new(Kind::Tcp, state.generation);
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = network.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep(crate::dial::FLOW_OPEN_TIMEOUT) => Err(Reject::Timeout.into()),
            result = self.open_tcp_inner(target, options, force_proxy, state, &mut log) => result,
        };
        self.opening_result(result, log)
    }
    async fn open_tcp_inner(
        self: &Arc<Self>,
        target: Target,
        mut options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
        log: &mut telemetry::LogContext,
    ) -> Result<TcpTunnel> {
        let (target, path, permit) = self
            .log_admit(&target, &options, log)
            .admit(&state, target, &mut options, Kind::Tcp, force_proxy, log)
            .await?;
        let endpoints = endpoints::view(&target, &options, Kind::Tcp);
        match path {
            admission::Path::Direct => {
                log.stage = "direct-connect";
                let socket = tokio::time::timeout(
                    Duration::from_secs(8),
                    crate::dns::direct::connect(&target, state.config.dns.as_ref()),
                )
                .await
                .map_err(|_| Reject::Timeout)??;
                log.stage = "forward";
                let guard = self.track_direct(permit, endpoints, socket.peer_addr()?, &state, *log);
                let limit = state
                    .config
                    .resources
                    .window_limit(self.slots.buffer_limit());
                Ok(TcpTunnel::direct(
                    socket,
                    guard,
                    options.class,
                    direct::Capacity {
                        initial: options.window_bytes,
                        limit,
                    },
                ))
            }
            admission::Path::Proxy(node, protocol) => {
                let ready = self
                    .open_link(&state, &target, options, node, protocol, log)
                    .await?;
                log.stage = "forward";
                let guard = self.track(&ready, permit, endpoints, *log);
                Ok(TcpTunnel::proxy(ready.link, ready.context, guard))
            }
        }
    }
    pub async fn open_udp(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
    ) -> Result<UdpTunnel> {
        self.open_udp_routed(target, options, false, self.state())
            .await
    }
    pub(crate) async fn open_proxy_udp(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
        state: ClientState,
    ) -> Result<UdpTunnel> {
        self.open_udp_routed(target, options, true, state).await
    }
    async fn open_udp_routed(
        self: &Arc<Self>,
        target: Target,
        options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
    ) -> Result<UdpTunnel> {
        options.validate()?;
        if !state.running {
            return Err(Error::Cancelled);
        }
        let cancel = state.cancel.clone();
        let network = state.network_cancel.clone();
        let mut log = telemetry::LogContext::new(Kind::Udp, state.generation);
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = network.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep(crate::dial::FLOW_OPEN_TIMEOUT) => Err(Reject::Timeout.into()),
            result = self.open_udp_inner(target, options, force_proxy, state, &mut log) => result,
        };
        self.opening_result(result, log)
    }
    async fn open_udp_inner(
        self: &Arc<Self>,
        target: Target,
        mut options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
        log: &mut telemetry::LogContext,
    ) -> Result<UdpTunnel> {
        let (target, path, permit) = self
            .log_admit(&target, &options, log)
            .admit(&state, target, &mut options, Kind::Udp, force_proxy, log)
            .await?;
        let endpoints = endpoints::view(&target, &options, Kind::Udp);
        match path {
            admission::Path::Direct => {
                log.stage = "direct-connect";
                let socket =
                    crate::dns::direct::connect_udp(&target, state.config.dns.as_ref()).await?;
                log.stage = "forward";
                let guard = self.track_direct(permit, endpoints, socket.peer_addr()?, &state, *log);
                Ok(UdpTunnel::direct(
                    socket,
                    guard,
                    options.class,
                    options.window_bytes,
                ))
            }
            admission::Path::Proxy(node, protocol) => {
                let ready = self
                    .open_link(&state, &target, options, node, protocol, log)
                    .await?;
                log.stage = "forward";
                let guard = self.track(&ready, permit, endpoints, *log);
                Ok(UdpTunnel::proxy(
                    ready.link,
                    ready.context,
                    guard,
                    target.port,
                ))
            }
        }
    }
    fn log_admit(
        &self,
        target: &Target,
        options: &FlowOptions,
        log: &mut telemetry::LogContext,
    ) -> &Self {
        use sha2::{Digest, Sha256};
        log.target_port = target.port;
        if let Some(source) = options.metadata.source {
            let mut hash = Sha256::new();
            hash.update(self.instance.as_bytes());
            hash.update(source.ip().to_string().as_bytes());
            let digest = hash.finalize();
            let mut tag = [0; 8];
            tag.copy_from_slice(&digest[..8]);
            log.source_tag = Some(tag);
        }
        self
    }
    fn restore(&self, target: Target) -> Result<Target> {
        if let Some(ip) = target.socket().map(|a| a.ip())
            && crate::dns::FakeIp::synthetic(ip)
        {
            let host = self.fake_ip.reverse(ip).ok_or(Reject::Dns)?;
            return Ok(Target::new(host, target.port)?);
        }
        Ok(target)
    }
    fn track_direct(
        self: &Arc<Self>,
        permit: crate::resources::Permit,
        mut endpoints: passgo_control::FlowEndpointsView,
        peer: std::net::SocketAddr,
        state: &ClientState,
        log_context: telemetry::LogContext,
    ) -> FlowGuard {
        endpoints.connected_peer = Some(peer.to_string());
        self.register(
            FlowView {
                node: "直连".into(),
                protocol: endpoints.network.clone(),
                carrier: "本机套接字".into(),
                mode: endpoints.network.clone(),
                node_family: "不适用".into(),
                target_family: if peer.is_ipv6() { "IPv6" } else { "IPv4" }.into(),
                selection_reason: "DIRECT_RULE".into(),
                ..FlowView::default()
            },
            endpoints,
            permit,
            state,
            log_context,
        )
    }
    fn track(
        self: &Arc<Self>,
        ready: &Ready,
        mut permit: crate::resources::Permit,
        endpoints: passgo_control::FlowEndpointsView,
        log_context: telemetry::LogContext,
    ) -> FlowGuard {
        permit.negotiated(&ready.link.n);
        let flow = FlowView {
            node: ready.node_name.clone(),
            protocol: format!("{:?}", ready.link.n.p),
            carrier: format!("{:?}", ready.carrier),
            mode: ready.link.n.mode.text().into(),
            node_family: if ready.link.stream.peer.is_ipv6() {
                "IPv6"
            } else {
                "IPv4"
            }
            .into(),
            target_family: "未验证".into(),
            selection_reason: ready.reason.clone(),
            ..FlowView::default()
        };
        let guard = self.register(flow, endpoints, permit, &ready.context.state, log_context);
        guard.datagrams(&ready.link);
        guard
    }
    fn register(
        self: &Arc<Self>,
        mut view: FlowView,
        endpoints: passgo_control::FlowEndpointsView,
        permit: crate::resources::Permit,
        state: &ClientState,
        log_context: telemetry::LogContext,
    ) -> FlowGuard {
        let id = self.next_flow.fetch_add(1, Ordering::Relaxed);
        permit.active();
        view.id = id;
        view.configuration_generation = state.generation;
        view.network_generation = state.network_generation;
        let counters = Arc::new(telemetry::Counters::default());
        let cancel = state.cancel.child_token();
        self.flows.write().expect("flows lock").insert(
            id,
            telemetry::FlowRecord {
                endpoints,
                datagrams: None,
                download: None,
                view,
                counters: counters.clone(),
                cancel: cancel.clone(),
            },
        );
        self.event(Some(id), "OPENED");
        FlowGuard {
            client: self.clone(),
            id,
            _permit: permit,
            counters,
            cancel,
            reason: None,
            log_context,
        }
    }
}
fn authority(node: &Node) -> String {
    authority_at(node, node.port)
}
fn authority_at(node: &Node, port: u16) -> String {
    if node.server_name.contains(':') {
        format!("[{}]:{}", node.server_name, port)
    } else {
        format!("{}:{}", node.server_name, port)
    }
}
fn token(node: &Node, credentials: &TokenProvider) -> Result<String> {
    let token = node
        .token
        .clone()
        .or_else(|| credentials(&node.token_env))
        .ok_or(Error::Config("node token credential missing"))?;
    if hex::decode(&token).map_or(true, |v| v.len() != 32) {
        return Err(Error::Config(
            "node token must be 32 random bytes encoded as hex",
        ));
    }
    Ok(token)
}
fn validate_secrets(config: &ClientConfig, credentials: &TokenProvider) -> Result<()> {
    for node in &config.nodes {
        token(node, credentials)?;
        if let Some(path) = &node.ca_file {
            let ca = passgo_transport::tls::load_ca(path)?;
            passgo_transport::tls::client(Some(&ca), b"h2")?;
        }
    }
    Ok(())
}
fn config_needs_process(config: &ClientConfig) -> bool {
    config
        .rules
        .iter()
        .filter_map(|rule| rule.condition.as_ref())
        .any(|condition| condition.needs_process())
}
