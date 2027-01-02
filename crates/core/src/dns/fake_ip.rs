//! Durable FakeIP IDs, with lookup locks independent of journal I/O.
use crate::{Error, Result};
use passgo_protocol::{Error as Reject, Target};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
#[cfg(any(feature = "client", test))]
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Maps {
    forward: HashMap<Arc<str>, u32>,
    reverse: HashMap<u32, Arc<str>>,
}
struct Journal {
    next: u32,
    file: Option<std::fs::File>,
}
pub struct FakeIp {
    maps: RwLock<Maps>,
    journal: Mutex<Journal>,
    #[cfg(any(feature = "client", test))]
    append: Arc<tokio::sync::Mutex<()>>,
    capacity: u32,
    range: ipnet::Ipv4Net,
    failed: AtomicBool,
    #[cfg(test)]
    journal_waiters: std::sync::atomic::AtomicUsize,
}
impl FakeIp {
    /// Never waits for journal I/O; diagnostic reads cannot delay control/stop.
    pub fn status(&self) -> passgo_control::FakeIpView {
        let used = self.maps.try_read().ok().map(|m| m.forward.len());
        passgo_control::FakeIpView {
            capacity: self.capacity as usize,
            used,
            state: if self.failed.load(Ordering::Acquire) {
                "write_failed"
            } else if used.is_none() {
                "busy"
            } else if used == Some(self.capacity as usize) {
                "full"
            } else {
                "ready"
            }
            .into(),
        }
    }
    pub fn new(capacity: u32) -> Self {
        Self {
            maps: RwLock::new(Maps::default()),
            journal: Mutex::new(Journal {
                next: 1,
                file: None,
            }),
            #[cfg(any(feature = "client", test))]
            append: Arc::default(),
            capacity: capacity.min(131070),
            range: Self::IPV4_POOL,
            failed: AtomicBool::new(false),
            #[cfg(test)]
            journal_waiters: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    pub fn validate_range(range: ipnet::Ipv4Net) -> Result<()> {
        if !(15..=24).contains(&range.prefix_len())
            || !Self::IPV4_POOL.contains(&range.network())
            || !Self::IPV4_POOL.contains(&range.broadcast())
        {
            return Err(Error::ConfigField {
                key: "dns.fake_ip_range".into(),
                reason: "Fake-IP 范围须为 198.18.0.0/15 内的 /15 至 /24 IPv4 网段",
            });
        }
        Ok(())
    }
    pub fn with_range(capacity: u32, range: ipnet::Ipv4Net) -> Result<Self> {
        Self::validate_range(range)?;
        let mut map = Self::new(capacity);
        map.range = range.trunc();
        map.capacity = map.capacity.min((1_u32 << (32 - range.prefix_len())) - 2);
        Ok(map)
    }
    fn address(&self, id: u32, v6: bool) -> IpAddr {
        address_in(id, v6, self.range)
    }
    fn lookup(&self, name: &str) -> Result<Option<u32>> {
        Ok(self
            .maps
            .read()
            .map_err(|_| Error::Cancelled)?
            .forward
            .get(name)
            .copied())
    }
    pub fn allocate(&self, name: &str, v6: bool) -> Result<IpAddr> {
        self.allocate_host(Target::new(name, 53)?.host, v6, || false)
    }
    fn allocate_host(
        &self,
        host: String,
        v6: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<IpAddr> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(id) = self.lookup(&host)? {
            return Ok(self.address(id, v6));
        }
        #[cfg(test)]
        self.journal_waiters
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let locked = self.journal.lock();
        #[cfg(test)]
        self.journal_waiters
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        let mut journal = locked.map_err(|_| Error::Cancelled)?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(id) = self.lookup(&host)? {
            return Ok(self.address(id, v6));
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::Config(
                "FakeIP journal write failed; restart after repair",
            ));
        }
        if journal.next > self.capacity {
            return Err(Reject::Limit.into());
        }
        let id = journal.next;
        if let Some(file) = &mut journal.file {
            use std::io::Write;
            if let Err(error) = writeln!(file, "{id} {host}").and_then(|()| file.sync_data()) {
                self.failed.store(true, Ordering::Release);
                return Err(error.into());
            }
        }
        // Publish only after durability succeeds. Readers never wait on disk I/O.
        let mut maps = self.maps.write().map_err(|_| Error::Cancelled)?;
        let host: Arc<str> = host.into();
        maps.forward.insert(host.clone(), id);
        maps.reverse.insert(id, host);
        journal.next += 1;
        Ok(self.address(id, v6))
    }
    #[cfg(any(feature = "client", test))]
    pub(super) async fn allocate_dns(
        self: Arc<Self>,
        name: String,
        v6: bool,
        cancel: CancellationToken,
        network: CancellationToken,
    ) -> Result<IpAddr> {
        let host = Target::new(name, 53)?.host;
        if let Some(id) = self.lookup(&host)? {
            return Ok(self.address(id, v6));
        }
        // The journal has one append position. Await it before scheduling disk
        // work instead of parking multiple blocking threads on the same file.
        let writer = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            _ = network.cancelled() => return Err(Error::Cancelled),
            writer = self.append.clone().lock_owned() => writer,
        };
        if let Some(id) = self.lookup(&host)? {
            return Ok(self.address(id, v6));
        }
        tokio::task::spawn_blocking(move || {
            let _writer = writer;
            self.allocate_host(host, v6, || cancel.is_cancelled() || network.is_cancelled())
        })
        .await
        .map_err(|_| Error::Cancelled)?
    }
    /// Corruption is a startup error; IDs are never reassigned after restart.
    pub fn persistent(capacity: u32, path: &std::path::Path) -> Result<Self> {
        Self::persistent_with_range(capacity, path, Self::IPV4_POOL)
    }
    pub fn persistent_with_range(
        capacity: u32,
        path: &std::path::Path,
        range: ipnet::Ipv4Net,
    ) -> Result<Self> {
        Self::open_persistent(capacity, path, range, true)
    }
    fn options(path: &std::path::Path) -> Result<std::fs::OpenOptions> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if !meta.is_file() => {
                return Err(Error::Config("FakeIP journal must be a regular file"));
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        Ok(options)
    }

    /// Leave missing stores to activation. Never read across a writer's append.
    #[cfg(feature = "client")]
    pub(crate) fn check_persistent(
        capacity: u32,
        path: &std::path::Path,
        range: ipnet::Ipv4Net,
    ) -> Result<bool> {
        let mut file = match Self::options(path)?.open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error.into()),
        };
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        Self::read_journal(&mut file, capacity, range)?;
        Ok(true)
    }

    fn open_persistent(
        capacity: u32,
        path: &std::path::Path,
        range: ipnet::Ipv4Net,
        append: bool,
    ) -> Result<Self> {
        Self::validate_range(range)?;
        if append && let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = Self::options(path)?
            .create(append)
            .write(true)
            .append(append)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Error::Config("FakeIP journal is already in use"));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let mut map = Self::read_journal(&mut file, capacity, range)?;
        if append && file.metadata()?.len() == 0 {
            use std::io::Write;
            writeln!(file, "PGFAKE1 {}", map.range)?;
            file.sync_data()?;
        }
        map.journal.get_mut().map_err(|_| Error::Cancelled)?.file = Some(file);
        Ok(map)
    }

    fn read_journal(
        file: &mut std::fs::File,
        capacity: u32,
        range: ipnet::Ipv4Net,
    ) -> Result<Self> {
        use std::io::Read;
        if !file.metadata()?.is_file() {
            return Err(Error::Config("FakeIP journal must be a regular file"));
        }
        let mut map = Self::with_range(capacity, range)?;
        let max = u64::from(map.capacity) * 270 + 128;
        if file.metadata()?.len() > max {
            return Err(Error::Config("FakeIP journal is too large"));
        }
        let mut contents = String::new();
        file.take(max + 1).read_to_string(&mut contents)?;
        if contents.len() as u64 > max {
            return Err(Error::Config("FakeIP journal is too large"));
        }
        if !contents.is_empty() && contents.as_bytes().last() != Some(&10) {
            return Err(Error::Config("truncated FakeIP journal"));
        }
        let records = if contents.is_empty() {
            ""
        } else if let Some(header) = contents.strip_prefix("PGFAKE1 ") {
            let (stored, records) = header
                .split_once('\n')
                .ok_or(Error::Config("truncated FakeIP header"))?;
            if stored != map.range.to_string() {
                return Err(Error::Config(
                    "Fake-IP range changed; stop the core and clear the saved cache",
                ));
            }
            records
        } else {
            return Err(Error::Config("unsupported Fake-IP journal format"));
        };
        let maps = map.maps.get_mut().map_err(|_| Error::Cancelled)?;
        let journal = map.journal.get_mut().map_err(|_| Error::Cancelled)?;
        for line in records.lines() {
            let (id, host) = line
                .split_once(' ')
                .ok_or(Error::Config("invalid FakeIP journal"))?;
            let id: u32 = id
                .parse()
                .map_err(|_| Error::Config("invalid FakeIP identifier"))?;
            let host = Target::new(host, 53)?.host;
            if id != journal.next || id > map.capacity || maps.forward.contains_key(host.as_str()) {
                return Err(Error::Config("invalid FakeIP journal sequence"));
            }
            let host: Arc<str> = host.into();
            maps.forward.insert(host.clone(), id);
            maps.reverse.insert(id, host);
            journal.next += 1;
        }
        Ok(map)
    }
    /// Only a stopped, exclusively owned and valid journal can be reset.
    pub fn clear_persistent(path: &std::path::Path) -> Result<bool> {
        use std::io::Read;
        if !path.try_exists()? {
            return Ok(false);
        }
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(Error::Config("FakeIP journal must be a regular file"));
        }
        let mut prefix = String::new();
        std::fs::File::open(path)?
            .take(128)
            .read_to_string(&mut prefix)?;
        let range = if prefix.is_empty() {
            Self::IPV4_POOL
        } else if let Some(header) = prefix.strip_prefix("PGFAKE1 ") {
            header
                .lines()
                .next()
                .ok_or(Error::Config("invalid FakeIP header"))?
                .parse()
                .map_err(|_| Error::Config("invalid FakeIP header"))?
        } else {
            return Err(Error::Config("unsupported Fake-IP journal format"));
        };
        let mut map = Self::open_persistent(32768, path, range, false)?;
        let file = map
            .journal
            .get_mut()
            .map_err(|_| Error::Cancelled)?
            .file
            .as_mut()
            .ok_or(Error::Cancelled)?;
        file.set_len(0)?;
        file.sync_all()?;
        Ok(true)
    }
    // Also consumed by host capture planners. Keep allocation, reverse lookup
    // and interception on the same networks, including unallocated synthetic IDs.
    pub const IPV4_POOL: ipnet::Ipv4Net =
        ipnet::Ipv4Net::new_assert(Ipv4Addr::new(198, 18, 0, 0), 15);
    pub const IPV6_POOL: ipnet::Ipv6Net =
        ipnet::Ipv6Net::new_assert(Ipv6Addr::new(0xfd00, 0x7061, 0x7373, 0, 0, 0, 0, 0), 96);

    pub fn reverse(&self, ip: IpAddr) -> Option<String> {
        let id = match ip {
            IpAddr::V4(ip) if self.range.contains(&ip) => {
                u32::from(ip) - u32::from(self.range.network())
            }
            IpAddr::V6(ip) if Self::synthetic(ip.into()) => {
                let s = ip.segments();
                ((s[6] as u32) << 16) | s[7] as u32
            }
            _ => return None,
        };
        self.maps
            .read()
            .ok()?
            .reverse
            .get(&id)
            .map(|host| host.to_string())
    }
    pub fn synthetic(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) => Self::IPV4_POOL.contains(&ip),
            IpAddr::V6(ip) => Self::IPV6_POOL.contains(&ip),
        }
    }
}
fn address_in(id: u32, v6: bool, range: ipnet::Ipv4Net) -> IpAddr {
    if v6 {
        IpAddr::V6(Ipv6Addr::from(
            u128::from(FakeIp::IPV6_POOL.addr()) | u128::from(id),
        ))
    } else {
        IpAddr::V4(Ipv4Addr::from(u32::from(range.network()) + id))
    }
}
#[cfg(test)]
fn address(id: u32, v6: bool) -> IpAddr {
    address_in(id, v6, FakeIp::IPV4_POOL)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Duration;

    #[test]
    fn failed_journal_never_publishes_or_reuses_ids_and_status_does_not_wait_on_io() {
        let map = FakeIp::new(4);
        let existing = map.allocate("existing.example", false).unwrap();
        // A read-only handle injects a deterministic write failure on every OS.
        map.journal.lock().unwrap().file =
            Some(std::fs::File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap());
        assert!(map.allocate("failed.example", false).is_err());
        assert_eq!(map.status().state, "write_failed");
        assert_eq!(map.status().used, Some(1));
        assert!(map.allocate("other.example", true).is_err());
        assert_eq!(map.allocate("existing.example", false).unwrap(), existing);
        let journal = map.journal.lock().unwrap();
        assert_eq!(journal.next, 2);
        assert_eq!(map.status().state, "write_failed");
    }

    #[test]
    fn journal_serialization_does_not_lock_existing_mapping_reads() {
        let map = FakeIp::new(8);
        let ip = map.allocate("existing.example", false).unwrap();
        let _writing = map.journal.lock().unwrap();
        assert_eq!(map.reverse(ip).as_deref(), Some("existing.example"));
        assert_eq!(map.allocate("existing.example", false).unwrap(), ip);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_dns_keeps_blocking_jobs_bounded_and_does_not_consume_ids() {
        let map = Arc::new(FakeIp::new(32));
        let ip = map.allocate("existing.example", false).unwrap();
        let worker_map = map.clone();
        let (locked, wait_locked) = tokio::sync::oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _guard = worker_map.journal.lock().unwrap();
            locked.send(()).unwrap();
            wait_release.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        wait_locked.await.unwrap();
        let cancel = CancellationToken::new();
        let network = CancellationToken::new();
        let mut jobs = tokio::task::JoinSet::new();
        for i in 0..24 {
            jobs.spawn(map.clone().allocate_dns(
                format!("pending-{i}.example"),
                false,
                cancel.clone(),
                network.clone(),
            ));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            // Only the active append may occupy a blocking thread.
            while map
                .journal_waiters
                .load(std::sync::atomic::Ordering::SeqCst)
                != 1
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
        jobs.abort_all();
        while jobs.join_next().await.is_some() {}
        assert!(map.append.try_lock().is_err());
        assert_eq!(map.reverse(ip).as_deref(), Some("existing.example"));
        release.send(()).unwrap();
        drop(
            tokio::time::timeout(Duration::from_secs(2), map.append.lock())
                .await
                .unwrap(),
        );
        writer.join().unwrap();
        assert_eq!(
            map.allocate("next.example", false).unwrap(),
            address(2, false)
        );
        assert_eq!(map.maps.read().unwrap().forward.len(), 2);
    }
}
