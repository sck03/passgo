//! Cache maintenance keeps active flows, authorization and stable mappings intact.
use super::*;
impl Client {
    pub(in crate::client) async fn release_cached_memory(&self) {
        self.budget.trim_memory();
        self.release_idle_connections().await;
        self.tls_configs.lock().await.clear();
        *self.dns_cache.lock().expect("DNS cache") = Default::default();
        self.event(None, "MEMORY_CACHE_RELEASED");
    }
    /// Platform callbacks use bounded admission and the same instance-owned core.
    pub async fn memory_pressure(&self, level: u8) -> Result<()> {
        if level > 2 {
            return Err(Error::Config("invalid memory pressure level"));
        }
        let _slot = self
            .control_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Config("CONTROL_BUSY"))?;
        let _serial = self.control_lock.lock().await;
        self.budget.memory_pressure(level);
        if level != 0 {
            self.release_cached_memory().await;
        } else {
            self.event(None, "MEMORY_PRESSURE_NORMAL");
        }
        Ok(())
    }
}
