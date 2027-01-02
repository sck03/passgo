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
        let active = self.flows.read().unwrap_or_else(|e| e.into_inner()).len();
        self.health_for(&state, active)
    }

    pub(in crate::client) fn health_for(
        &self,
        state: &ClientState,
        active_flows: usize,
    ) -> passgo_control::HealthView {
        // Serialize the counter reads with their timestamp. Concurrent observers
        // must not publish an older pair after a more recent sample.
        let mut meter = self.rates.lock().expect("rate meter");
        let upload = self.traffic.upload.load(Ordering::Relaxed);
        let download = self.traffic.download.load(Ordering::Relaxed);
        let rates = meter.sample(
            Instant::now(),
            [upload, download],
            state
                .running
                .then_some((state.generation, state.network_generation)),
        );
        drop(meter);
        passgo_control::HealthView {
            active_flows,
            application_upload_bytes: upload,
            application_download_bytes: download,
            application_upload_rate: rates.map(|r| r[0]),
            application_download_rate: rates.map(|r| r[1]),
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
