mod capabilities;
mod connections;
mod control;
mod flows;
mod ingress;
pub use ingress::IngressDrop;
mod quality;
mod rules;
mod snapshot;
mod subscription;
mod telemetry;
mod udp;
mod url_test;
pub use crate::session::{
    Options as FlowOptions,
    tcp::{BoxIo, Io},
};
use crate::{
    budget::Budget,
    config::{ClientConfig, Family, Node, Strategy},
    selector::Selector,
    server::Capabilities,
    session::{self, Link, Negotiated},
    *,
};
pub use flows::TcpTunnel;
use passgo_control::{Command, FlowView, Response, Snapshot};
use passgo_protocol::{
    Error as Reject, Kind, Protocol, Target,
    wire::{Frame, Value as V},
};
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
type Pool = HashMap<String, (Weak<ClientConnection>, Capabilities, Instant, Instant)>;
const FLOW_SLOTS: usize = 32;
const PROBE_SLOTS: usize = 4;
const CONTROL_SLOTS: usize = 16;
/// Frontends may read credentials from an OS vault; the core never exposes them in snapshots.
pub type TokenProvider = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// One immutable configuration and cancellation domain per admitted flow.
#[derive(Clone)]
pub(crate) struct ClientState {
    pub(crate) config: Arc<ClientConfig>,
    pub(crate) generation: u64,
    /// Changes only when path/observation semantics change; CAS uses generation.
    pub(crate) path_generation: u64,
    pub(crate) running: bool,
    pub(crate) cancel: CancellationToken,
    pub(crate) network_generation: u64,
    pub(crate) network_cancel: CancellationToken,
    url_tests: Arc<url_test::Measurements>,
}
pub struct Client {
    credentials: TokenProvider,
    state: RwLock<ClientState>,
    sequence: watch::Sender<u64>,
    pub budget: Arc<Budget>,
    pool: Mutex<Pool>,
    warm: Arc<Mutex<BTreeMap<String, connections::retention::Warm>>>,
    pool_epoch: AtomicU64,
    connecting: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    selector: Mutex<Selector>,
    node_selector: Mutex<Selector>,
    address_selector: Arc<Mutex<Selector>>,
    control_lock: Mutex<()>,
    control_slots: Arc<Semaphore>,
    store: Option<Arc<crate::config::store::Store>>,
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
    slots: Arc<Semaphore>,
    probe_slots: Semaphore,
    tls_configs: Mutex<HashMap<String, (Instant, passgo_transport::ClientTls)>>,
    pub fake_ip: Arc<crate::dns::FakeIp>,
    rule_updates: rules::UpdateState,
    subscription_updates: rules::UpdateState,
}
#[derive(Clone)]
pub(super) struct Context {
    pub client: Arc<Client>,
    pub node: Node,
    pub options: FlowOptions,
    pub protocol: Protocol,
    pub instance: String,
    selection_scope: String,
    pub authority: String,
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
    _permit: tokio::sync::OwnedSemaphorePermit,
    counters: Arc<telemetry::Counters>,
    cancel: CancellationToken,
    reason: Option<String>,
}
impl Drop for FlowGuard {
    fn drop(&mut self) {
        let closed = self
            .client
            .flows
            .write()
            .ok()
            .and_then(|mut flows| flows.remove(&self.id));
        if let Some(d) = closed.and_then(|record| record.snapshot().datagrams) {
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
                    self.client
                        .event(Some(self.id), &format!("{reason} count={count}"));
                }
            }
        }
        self.client
            .event(Some(self.id), self.reason.as_deref().unwrap_or("CANCELLED"));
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
        let (store, config) = crate::config::store::Store::open(path)?;
        let old = self.config();
        let same_store = old.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
            == config.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref());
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
                    Some(path) => crate::dns::FakeIp::persistent(32768, path)?,
                    None => crate::dns::FakeIp::new(32768),
                },
            ),
        };
        let (sequence, _) = watch::channel(1);
        let budget = Budget::new(config.upload_bytes_per_second);
        budget.set_adaptive(config.adaptive_upload);
        Ok(Arc::new(Self {
            credentials,
            budget,
            state: RwLock::new(ClientState {
                config: Arc::new(config),
                generation: 1,
                path_generation: 1,
                running: true,
                cancel: CancellationToken::new(),
                network_generation: 1,
                network_cancel: CancellationToken::new(),
                url_tests: Default::default(),
            }),
            sequence,
            pool: Mutex::new(HashMap::new()),
            warm: Arc::new(Mutex::new(BTreeMap::new())),
            pool_epoch: AtomicU64::new(0),
            connecting: Mutex::new(HashMap::new()),
            selector: Mutex::new(Selector::default()),
            node_selector: Mutex::new(Selector::default()),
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
            slots: Arc::new(Semaphore::new(FLOW_SLOTS)),
            probe_slots: Semaphore::new(PROBE_SLOTS),
            tls_configs: Mutex::new(HashMap::new()),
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
        self.state
            .read()
            .expect("state lock")
            .config
            .rules
            .iter()
            .filter_map(|rule| rule.condition.as_ref())
            .any(|condition| condition.needs_process())
    }
    pub fn configuration_changed(&self) -> Result<bool> {
        self.store
            .as_ref()
            .map_or(Ok(false), |store| store.changed())
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.state.read().expect("state lock").cancel.clone()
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
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = network.cancelled() => Err(Error::Cancelled),
            result = self.open_tcp_inner(target, options, force_proxy, state) => result,
        };
        self.opening_result(result)
    }
    async fn open_tcp_inner(
        self: &Arc<Self>,
        target: Target,
        mut options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
    ) -> Result<TcpTunnel> {
        if options.kind != Kind::Tcp {
            return Err(Reject::Protocol.into());
        }
        let target = self.restore(target)?;
        let config = &state.config;
        let rule = if force_proxy {
            None
        } else {
            config.routing.decide_flow_metadata(
                &config.rules,
                &target,
                options.kind,
                &options.metadata,
            )
        };
        if let Some(rule) = rule {
            rule.requirements.apply(&mut options)?;
        }
        match rule.map(|r| r.action).unwrap_or_default() {
            route::Action::Reject => return Err(Reject::Denied.into()),
            route::Action::Direct => {
                if options.require_repair || options.require_resume {
                    return Err(Reject::ModeUnavailable.into());
                }
                let permit = self
                    .slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Reject::Limit)?;
                let socket = tokio::time::timeout(
                    Duration::from_secs(8),
                    crate::dns::direct::connect(&target, state.config.dns.as_ref()),
                )
                .await
                .map_err(|_| Reject::Timeout)??;
                let guard = self.track_direct(permit, "tcp", &state);
                guard.target_family(socket.peer_addr()?);
                return Ok(TcpTunnel::direct(
                    socket,
                    self.clone(),
                    guard,
                    options.class,
                ));
            }
            route::Action::Proxy => {}
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Reject::Limit)?;
        let ready = self
            .open_link(
                &state,
                &target,
                options,
                rule.and_then(|r| r.node.as_deref()),
                rule.and_then(|r| r.protocol),
            )
            .await?;
        let guard = self.track(&ready, permit);
        Ok(TcpTunnel::proxy(ready.link, ready.context, guard))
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
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = network.cancelled() => Err(Error::Cancelled),
            result = self.open_udp_inner(target, options, force_proxy, state) => result,
        };
        self.opening_result(result)
    }
    async fn open_udp_inner(
        self: &Arc<Self>,
        target: Target,
        mut options: FlowOptions,
        force_proxy: bool,
        state: ClientState,
    ) -> Result<UdpTunnel> {
        if options.kind != Kind::Udp {
            return Err(Reject::Protocol.into());
        }
        let target = self.restore(target)?;
        let config = &state.config;
        let rule = if force_proxy {
            None
        } else {
            config.routing.decide_flow_metadata(
                &config.rules,
                &target,
                options.kind,
                &options.metadata,
            )
        };
        if let Some(rule) = rule {
            rule.requirements.apply(&mut options)?;
        }
        match rule.map(|r| r.action).unwrap_or_default() {
            route::Action::Reject => return Err(Reject::Denied.into()),
            route::Action::Direct => {
                if options.require_repair || options.require_resume || options.queue_ms != 0 {
                    return Err(Reject::ModeUnavailable.into());
                }
                if !options.modes.contains(&passgo_protocol::Mode::NativeDgram) {
                    return Err(Reject::ModeUnavailable.into());
                }
                let permit = self
                    .slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Reject::Limit)?;
                let guard = self.track_direct(permit, "udp", &state);
                return UdpTunnel::direct(target, self.clone(), state, guard, options.class).await;
            }
            route::Action::Proxy => {}
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Reject::Limit)?;
        let ready = self
            .open_link(
                &state,
                &target,
                options,
                rule.and_then(|r| r.node.as_deref()),
                rule.and_then(|r| r.protocol),
            )
            .await?;
        let guard = self.track(&ready, permit);
        Ok(UdpTunnel::proxy(ready.link, ready.context, guard))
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
        permit: tokio::sync::OwnedSemaphorePermit,
        kind: &str,
        state: &ClientState,
    ) -> FlowGuard {
        self.register(
            FlowView {
                node: "直连".into(),
                protocol: kind.into(),
                carrier: "本机套接字".into(),
                mode: kind.into(),
                node_family: "不适用".into(),
                target_family: "未验证".into(),
                selection_reason: "DIRECT_RULE".into(),
                ..FlowView::default()
            },
            permit,
            state,
        )
    }
    fn track(
        self: &Arc<Self>,
        ready: &Ready,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> FlowGuard {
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
        let guard = self.register(flow, permit, &ready.context.state);
        guard.datagrams(&ready.link);
        guard
    }
    fn register(
        self: &Arc<Self>,
        mut view: FlowView,
        permit: tokio::sync::OwnedSemaphorePermit,
        state: &ClientState,
    ) -> FlowGuard {
        let id = self.next_flow.fetch_add(1, Ordering::Relaxed);
        view.id = id;
        view.configuration_generation = state.generation;
        view.network_generation = state.network_generation;
        let counters = Arc::new(telemetry::Counters::default());
        let cancel = state.cancel.child_token();
        self.flows.write().expect("flows lock").insert(
            id,
            telemetry::FlowRecord {
                datagrams: None,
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
        }
    }
}
fn authority(node: &Node) -> String {
    if node.server_name.contains(':') {
        format!("[{}]:{}", node.server_name, node.port)
    } else {
        format!("{}:{}", node.server_name, node.port)
    }
}
fn token(node: &Node, credentials: &TokenProvider) -> Result<String> {
    let token =
        credentials(&node.token_env).ok_or(Error::Config("node token credential missing"))?;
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
