//! Validate a profile without allocating a proxy, binding listeners or writing state.
use super::*;
use crate::dns::{DnsConfig, FakeIp};
use std::path::Path;

const FAKE_IP_CAPACITY: u32 = 32768;

/// Only the daemon which activated this exact file can confirm an occupied store.
pub struct JournalOwner {
    pub endpoint: String,
    profile_id: String,
    revision: String,
}

impl JournalOwner {
    pub fn confirmed_by(&self, snapshot: &Snapshot) -> bool {
        snapshot.profile_id == self.profile_id
            && snapshot.active_revision == self.revision
            && snapshot
                .fake_ip
                .as_ref()
                .is_some_and(|status| matches!(status.state.as_str(), "ready" | "full"))
    }
}

impl Client {
    pub(super) fn validate_material(
        config: &ClientConfig,
        credentials: &TokenProvider,
    ) -> Result<Arc<Transports>> {
        config.validate_runtime(passgo_socket::managed())?;
        credentials::validate(config, credentials, None, 1)
    }

    pub(super) fn open_fake_ip(dns: Option<&DnsConfig>) -> Result<FakeIp> {
        let Some(dns) = dns else {
            return Ok(FakeIp::new(FAKE_IP_CAPACITY));
        };
        match &dns.fake_ip_store {
            Some(path) => FakeIp::persistent_with_range(FAKE_IP_CAPACITY, path, dns.fake_ip_range),
            None => FakeIp::with_range(FAKE_IP_CAPACITY, dns.fake_ip_range),
        }
    }

    /// A live writer requires an independent confirmation through local control.
    pub fn check_file(path: &Path) -> Result<Option<JournalOwner>> {
        let path = path.canonicalize()?;
        let bytes = crate::config::read_bytes(&path)?;
        let config = ClientConfig::parse(&bytes, path.parent().unwrap_or(Path::new(".")))?;
        let credentials: TokenProvider = Arc::new(|name| std::env::var(name).ok());
        Self::validate_material(&config, &credentials)?;
        if let Some(dns) = &config.dns
            && let Some(store) = &dns.fake_ip_store
            && !FakeIp::check_persistent(FAKE_IP_CAPACITY, store, dns.fake_ip_range)?
        {
            return Ok(Some(JournalOwner {
                endpoint: config.control.ok_or(Error::Config("FAKE_IP_STORE_BUSY"))?,
                profile_id: passgo_control::profile::identity(&path),
                revision: passgo_control::profile::digest(&bytes),
            }));
        }
        Ok(None)
    }
}
