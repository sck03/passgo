//! Lightweight observations and network invalidation, separate from mutations.
use super::*;

impl Client {
    /// OS notifications share the writer lock with user edits without consuming a configuration revision.
    pub async fn network_changed(&self) -> Result<()> {
        let _serial = self.control_lock.lock().await;
        self.advance_network(false).await
    }
    pub fn set_network_monitor(&self, active: bool) {
        self.network_monitor.store(active, Ordering::Release);
        self.event(
            None,
            if active {
                "NETWORK_MONITOR_READY"
            } else {
                "NETWORK_MONITOR_UNAVAILABLE"
            },
        );
    }
    pub(super) async fn advance_network(&self, ipc: bool) -> Result<()> {
        let mut next = self.state();
        next.network_generation = next
            .network_generation
            .checked_add(1)
            .ok_or(Reject::Limit)?;
        if ipc {
            next.generation = next.generation.checked_add(1).ok_or(Reject::Limit)?;
        }
        let old = std::mem::replace(&mut next.network_cancel, CancellationToken::new());
        next.url_tests = Default::default();
        self.tls_configs.clear();
        self.clear_connections().await;
        self.clear_health().await;
        *self.dns_cache.lock().expect("DNS cache") = Default::default();
        self.budget
            .set_adaptive(next.config.adaptive_upload, next.network_generation);
        *self.state.write().expect("state lock") = next;
        old.cancel();
        self.event(None, "NETWORK_CHANGED");
        Ok(())
    }
    pub(in crate::client) async fn clear_health(&self) {
        self.selector.lock().await.network_changed();
        self.node_selector.lock().await.network_changed();
        self.address_selector.lock().await.network_changed();
    }
    pub(super) fn health(&self) -> passgo_control::HealthView {
        let state = self.state.read().expect("state lock");
        passgo_control::HealthView {
            active_flows: self.flows.read().ok().map(|flows| flows.len()),
            application_upload_bytes: Some(self.traffic.upload.load(Ordering::Relaxed)),
            application_download_bytes: Some(self.traffic.download.load(Ordering::Relaxed)),
            instance: self.instance.clone(),
            generation: state.generation,
            running: state.running,
            sequence: *self.sequence.borrow(),
            network_generation: state.network_generation,
            saved_file_matches: None,
        }
    }

    pub(super) async fn saved_file_check(&self) -> Option<passgo_control::HealthView> {
        // Sample both sides of the read. A writer may be between saving the file
        // and publishing its generation, in which case no match is certified.
        let before = {
            let _writer = self.control_lock.try_lock().ok()?;
            self.health()
        };
        let Some(store) = self.store.clone().filter(|_| before.running) else {
            return Some(before);
        };
        let permit = self.control_slots.clone().try_acquire_owned().ok()?;
        let same = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            store.changed().ok().map(|changed| !changed)
        })
        .await
        .ok()?;
        let _writer = self.control_lock.try_lock().ok()?;
        let mut after = self.health();
        if before.generation == after.generation && after.running {
            after.saved_file_matches = same;
        }
        Some(after)
    }
}
