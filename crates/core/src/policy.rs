use crate::{Error, Result, config::EgressConfig};
use passgo_protocol::{Error as Reject, Target, normalize_ip};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};
mod io;
mod pgr;
pub use io::{EgressTcp, EgressUdp};
pub use passgo_rules::country::Country;

pub trait Countries: Send + Sync {
    fn country(&self, ip: IpAddr) -> Country;
    fn version(&self) -> String;
}
struct Snapshot {
    config: EgressConfig,
    countries: Option<Arc<dyn Countries>>,
    source: Option<pgr::SourceStamp>,
    generation: u64,
}
pub(crate) struct PreparedPolicy {
    config: EgressConfig,
    countries: Option<Arc<dyn Countries>>,
    source: Option<pgr::SourceStamp>,
}
pub struct Policy {
    snapshot: RwLock<Snapshot>,
    changes: watch::Sender<u64>,
    resolves: Semaphore,
}
impl passgo_runtime::io::EgressPolicy for Policy {
    fn check(&self, peer: std::net::IpAddr) -> Result<()> {
        Policy::check(self, peer)
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        Policy::subscribe(self)
    }
}
impl Policy {
    pub fn new(config: EgressConfig) -> Result<Arc<Self>> {
        let prepared = pgr::prepare(&config, None, None)?;
        Ok(Self::build(config, prepared.countries, prepared.source))
    }
    pub fn with_countries(
        config: EgressConfig,
        countries: Option<Arc<dyn Countries>>,
    ) -> Arc<Self> {
        Self::build(config, countries, None)
    }
    fn build(
        config: EgressConfig,
        countries: Option<Arc<dyn Countries>>,
        source: Option<pgr::SourceStamp>,
    ) -> Arc<Self> {
        let (changes, _) = watch::channel(1);
        Arc::new(Self {
            snapshot: RwLock::new(Snapshot {
                config,
                countries,
                source,
                generation: 1,
            }),
            changes,
            resolves: Semaphore::new(32),
        })
    }
    pub fn reload(&self, config: EgressConfig) -> Result<()> {
        self.install(self.prepare(config)?)
    }
    pub(crate) fn prepare(&self, config: EgressConfig) -> Result<PreparedPolicy> {
        let (countries, source) = {
            let state = self.snapshot.read().map_err(|_| Error::Cancelled)?;
            (state.countries.clone(), state.source.clone())
        };
        let prepared = pgr::prepare(&config, countries, source.as_ref())?;
        Ok(PreparedPolicy {
            config,
            countries: prepared.countries,
            source: prepared.source,
        })
    }
    pub(crate) fn prepare_packs(
        config: EgressConfig,
        packs: &crate::route::catalogs::Packs,
    ) -> Result<PreparedPolicy> {
        let countries = pgr::from_packs(packs, None)?;
        Ok(PreparedPolicy {
            config,
            countries,
            source: None,
        })
    }
    pub(crate) fn install(&self, prepared: PreparedPolicy) -> Result<()> {
        let mut state = self.snapshot.write().map_err(|_| Error::Cancelled)?;
        let generation = state.generation.checked_add(1).ok_or(Error::Cancelled)?;
        *state = Snapshot {
            config: prepared.config,
            countries: prepared.countries,
            source: prepared.source,
            generation,
        };
        self.changes.send_replace(generation);
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    /// Prepare immutable data outside the policy lock; a concurrent config
    /// replacement wins over a refresh of its previous cache.
    pub fn refresh_rules(&self) -> Result<bool> {
        let (config, generation, previous, source) = {
            let state = self.snapshot.read().map_err(|_| Error::Cancelled)?;
            (
                state.config.clone(),
                state.generation,
                state.countries.clone(),
                state.source.clone(),
            )
        };
        if config.rule_cache.is_none() {
            return Ok(false);
        }
        let prepared = pgr::prepare(&config, previous.clone(), source.as_ref())?;
        let changed = prepared.countries.as_ref().map(|c| c.version())
            != previous.as_ref().map(|c| c.version());
        let mut state = self.snapshot.write().map_err(|_| Error::Cancelled)?;
        if state.generation != generation {
            return Err(Error::Config("policy changed during rule refresh"));
        }
        state.source = prepared.source;
        if !changed {
            return Ok(false);
        }
        state.generation = generation.checked_add(1).ok_or(Error::Cancelled)?;
        state.countries = prepared.countries;
        self.changes.send_replace(state.generation);
        Ok(true)
    }
    pub fn version(&self) -> String {
        self.snapshot
            .read()
            .ok()
            .and_then(|s| s.countries.as_ref().map(|c| c.version()))
            .unwrap_or_else(|| "unavailable".into())
    }
    pub fn check(&self, ip: IpAddr) -> Result<()> {
        let ip = normalize_ip(ip);
        let state = self.snapshot.read().map_err(|_| Error::Cancelled)?;
        if state.config.deny.iter().any(|n| n.contains(&ip)) {
            return Err(Reject::Denied.into());
        }
        if !public(ip) {
            // Non-public is not synonymous with private. Reserved, multicast,
            // and unsupported transition addresses are not private exceptions.
            let local = match ip {
                IpAddr::V4(v) => {
                    v.is_private()
                        || v.is_loopback()
                        || v.is_link_local()
                        || matches!(v.octets(), [100, 64..=127, _, _])
                }
                IpAddr::V6(v) => {
                    v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local()
                }
            };
            return if local
                && state.config.allow_private.iter().any(|n| n.contains(&ip))
                && !state
                    .countries
                    .as_ref()
                    .is_some_and(|c| c.country(ip) == Country::China)
            {
                Ok(())
            } else {
                Err(Reject::Denied.into())
            };
        }
        match state.countries.as_ref().map(|c| c.country(ip)) {
            Some(Country::Foreign) => Ok(()),
            _ => Err(Reject::Denied.into()),
        }
    }
    pub async fn resolve(&self, target: &Target) -> Result<Vec<SocketAddr>> {
        if let Some(addr) = target.socket() {
            self.check(addr.ip())?;
            return Ok(vec![addr]);
        }
        let _slot = self
            .resolves
            .acquire()
            .await
            .map_err(|_| Error::Cancelled)?;
        let addresses = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((target.host.as_str(), target.port)),
        )
        .await
        .map_err(|_| Reject::Dns)?
        .map_err(|_| Reject::Dns)?;
        let mut all = Vec::new();
        let mut had_address = false;
        for addr in addresses.take(64) {
            had_address = true;
            let addr = SocketAddr::new(normalize_ip(addr.ip()), addr.port());
            if self.check(addr.ip()).is_ok() && !all.contains(&addr) {
                all.push(addr)
            }
        }
        if all.is_empty() {
            return Err(if had_address {
                Reject::Denied
            } else {
                Reject::Dns
            }
            .into());
        }
        Ok(all)
    }
    pub async fn tcp(self: &Arc<Self>, target: &Target) -> Result<EgressTcp> {
        let deadline = tokio::time::Instant::now() + crate::dial::OPEN_TIMEOUT;
        let addresses = tokio::time::timeout_at(deadline, self.resolve(target))
            .await
            .map_err(|_| Reject::Timeout)??;
        crate::dial::connect(addresses, deadline, 2, |addr| async move {
            self.check(addr.ip())?;
            let socket = if addr.is_ipv6() {
                tokio::net::TcpSocket::new_v6()?
            } else {
                tokio::net::TcpSocket::new_v4()?
            };
            // Configure before connect: Windows can reject a post-connect
            // TCP_NODELAY update with WSAEINVAL during rapid socket churn.
            socket.set_nodelay(true)?;
            let stream = tokio::time::timeout(Duration::from_secs(3), socket.connect(addr))
                .await
                .map_err(|_| Reject::Timeout)?
                .map_err(Error::Dial)?;
            self.check(addr.ip())?;
            Ok(EgressTcp {
                socket: stream,
                policy: self.clone(),
                peer: addr,
            })
        })
        .await
    }
    pub async fn udp(self: &Arc<Self>, target: &Target) -> Result<EgressUdp> {
        for addr in self.resolve(target).await? {
            self.check(addr.ip())?;
            let bind = if addr.is_ipv6() {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            let socket = tokio::net::UdpSocket::bind(bind).await?;
            if socket.connect(addr).await.is_ok() {
                self.check(addr.ip())?;
                return Ok(EgressUdp {
                    socket,
                    policy: self.clone(),
                    peer: addr,
                });
            }
        }
        Err(Reject::Dial.into())
    }
}
pub fn public(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v) => {
            let a = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_multicast()
                && !v.is_unspecified()
                && !v.is_broadcast()
                && !v.is_documentation()
                && a[0] != 0
                && a[0] < 224
                && !(a[0] == 100 && (64..128).contains(&a[1]))
                && !(a[0] == 198 && (a[1] == 18 || a[1] == 19))
                // IANA IPv4 protocol assignments are a /24, not a /16.
                // The two globally reachable anycast addresses still need GeoIP.
                && !matches!(a, [192, 0, 0, 0..=8 | 11..=255] | [192, 88, 99, _])
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            !v.is_loopback()
                && !v.is_unspecified()
                && !v.is_multicast()
                && (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && s[1] == 0xdb8)
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}
