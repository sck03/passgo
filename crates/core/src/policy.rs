use crate::{Error, Result, config::EgressConfig};
use passgo_protocol::{Error as Reject, Target, normalize_ip};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Semaphore, watch};
mod io;
pub use io::{EgressTcp, EgressUdp};

pub trait Countries: Send + Sync {
    fn country(&self, ip: IpAddr) -> Option<String>;
    fn version(&self) -> String;
}
struct Mmdb(maxminddb::Reader<Vec<u8>>);
impl Countries for Mmdb {
    fn country(&self, ip: IpAddr) -> Option<String> {
        self.0
            .lookup::<maxminddb::geoip2::Country>(ip)
            .ok()??
            .country?
            .iso_code
            .map(str::to_owned)
    }
    fn version(&self) -> String {
        self.0.metadata.build_epoch.to_string()
    }
}
struct Snapshot {
    config: EgressConfig,
    countries: Option<Arc<dyn Countries>>,
    generation: u64,
}
pub struct Policy {
    snapshot: RwLock<Snapshot>,
    changes: watch::Sender<u64>,
    resolves: Semaphore,
}
impl Policy {
    pub fn new(config: EgressConfig) -> Result<Arc<Self>> {
        let countries = load(&config)?;
        Ok(Self::with_countries(config, countries))
    }
    pub fn with_countries(
        config: EgressConfig,
        countries: Option<Arc<dyn Countries>>,
    ) -> Arc<Self> {
        let (changes, _) = watch::channel(1);
        Arc::new(Self {
            snapshot: RwLock::new(Snapshot {
                config,
                countries,
                generation: 1,
            }),
            changes,
            resolves: Semaphore::new(32),
        })
    }
    pub fn reload(&self, config: EgressConfig) -> Result<()> {
        let countries = load(&config)?;
        let mut state = self.snapshot.write().map_err(|_| Error::Cancelled)?;
        let generation = state.generation.checked_add(1).ok_or(Error::Cancelled)?;
        *state = Snapshot {
            config,
            countries,
            generation,
        };
        self.changes.send_replace(generation);
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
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
            return if state.config.allow_private.iter().any(|n| n.contains(&ip)) {
                Ok(())
            } else {
                Err(Reject::Denied.into())
            };
        }
        match state.countries.as_ref().and_then(|c| c.country(ip)) {
            Some(country) if country.len() == 2 && country != "CN" => Ok(()),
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
        for addr in self.resolve(target).await? {
            self.check(addr.ip())?;
            if let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect(addr))
                    .await
            {
                stream.set_nodelay(true)?;
                self.check(addr.ip())?;
                return Ok(EgressTcp {
                    socket: stream,
                    policy: self.clone(),
                    peer: addr,
                });
            }
        }
        Err(Reject::Dial.into())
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
fn load(config: &EgressConfig) -> Result<Option<Arc<dyn Countries>>> {
    let Some(path) = &config.geoip_file else {
        return Ok(None);
    };
    if std::fs::metadata(path)?.len() > 128 * 1024 * 1024 {
        return Err(Error::Config("GeoIP database too large"));
    }
    let bytes = std::fs::read(path)?;
    let expected = config
        .geoip_sha256
        .as_ref()
        .ok_or(Error::Config("GeoIP SHA256 required"))?;
    if hex::encode(Sha256::digest(&bytes)) != expected.to_ascii_lowercase() {
        return Err(Error::Config("GeoIP checksum mismatch"));
    }
    let db = maxminddb::Reader::from_source(bytes)
        .map_err(|_| Error::Config("invalid GeoIP database"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Config("system clock"))?
        .as_secs();
    if db.metadata.ip_version != 6
        || db.metadata.build_epoch > now + 86400
        || now.saturating_sub(db.metadata.build_epoch) > 183 * 86400
    {
        return Err(Error::Config("GeoIP must cover IPv4/IPv6 and be current"));
    }
    Ok(Some(Arc::new(Mmdb(db))))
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
                && !(a[0] == 192 && a[1] == 0)
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            !v.is_loopback()
                && !v.is_unspecified()
                && !v.is_multicast()
                && (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && s[1] == 0xdb8)
        }
    }
}
