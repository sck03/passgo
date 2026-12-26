//! Cache maintenance keeps active flows, authorization and stable mappings intact.
use super::*;
impl Client {
    fn release_local_caches(&self) {
        self.budget.trim_memory();
        self.tls_configs.clear();
        crate::config::editor::release_read_cache();
        *self.dns_cache.lock().expect("DNS cache") = Default::default();
    }
    pub(in crate::client) async fn release_cached_memory(&self) {
        self.release_local_caches();
        self.release_idle_connections().await;
        self.event(None, "MEMORY_CACHE_RELEASED");
    }
    /// Platform callbacks use bounded admission and the same instance-owned core.
    pub async fn memory_pressure(&self, level: u8) -> Result<()> {
        if level > 2 {
            return Err(Error::Config("invalid memory pressure level"));
        }
        // Reconstructible caches own their locks and invalidation epochs.
        // Automatic pressure must not queue behind configuration disk publication.
        self.budget.memory_pressure(level);
        crate::config::editor::memory_pressure(level);
        if level != 0 {
            self.release_local_caches();
            self.event(None, "MEMORY_PRESSURE_APPLIED");
            // Busy admission may delay only connection retention (which expires
            // after two seconds), never the pressure policy or large local caches.
            let _slot = self
                .control_slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Config("CONTROL_BUSY"))?;
            self.release_idle_connections().await;
        } else {
            self.event(None, "MEMORY_PRESSURE_NORMAL");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn busy_control_admission_still_applies_pressure_and_releases_tls_and_buffers() {
        // This case clears the process-wide display cache. Keep other parallel
        // tests' independent cache observations out of its lifecycle.
        const CHILD: &str = "PASSGO_PRESSURE_BUSY_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let output=std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact","client::control::memory::tests::busy_control_admission_still_applies_pressure_and_releases_tls_and_buffers","--test-threads=1"])
                .env(CHILD,"1").output().expect("isolated pressure case");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let config=toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='fixture'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='1111111111111111111111111111111111111111111111111111111111111111'\n").expect("config");
        let client = Client::with_credentials(config, Arc::new(|_| None)).expect("client");
        let permits: Vec<_> = (0..CONTROL_SLOTS)
            .map(|_| {
                client
                    .control_slots
                    .clone()
                    .try_acquire_owned()
                    .expect("slot")
            })
            .collect();
        let tls = passgo_transport::ClientTls::new(None, Carrier::H2).expect("TLS");
        client
            .tls_configs
            .insert("fixture".into(), tls, 1, client.tls_configs.generation());
        drop(client.budget.buffer());
        assert!(
            client
                .tls_configs
                .get(&connections::PoolKey::fixture("fixture"))
                .is_some()
        );
        assert!(matches!(
            client.memory_pressure(2).await,
            Err(Error::Config("CONTROL_BUSY"))
        ));
        assert!(
            client
                .tls_configs
                .get(&connections::PoolKey::fixture("fixture"))
                .is_none()
        );
        assert_eq!(client.snapshot().resources.memory.cached_bytes, Some(0));
        assert_eq!(
            client.snapshot().resources.memory.retention_suppressed,
            Some(true)
        );
        client
            .memory_pressure(0)
            .await
            .expect("normal signal bypasses busy control");
        assert_eq!(
            client.snapshot().resources.memory.retention_suppressed,
            Some(false)
        );
        drop(permits);
    }
}
