use super::*;
use crate::route::{catalogs, release};
use std::sync::atomic::Ordering;

impl Server {
    async fn refresh_rules(self: &Arc<Self>) -> Result<()> {
        let policy = self.policy.clone();
        if tokio::task::spawn_blocking(move || policy.refresh_rules())
            .await
            .map_err(|_| Error::Cancelled)??
        {
            self.generation.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }
    async fn update_rules(self: &Arc<Self>, stop: &CancellationToken) -> Result<()> {
        let (config, generation) = {
            let config = self.config.read().map_err(|_| Error::Cancelled)?;
            (
                config.egress.clone(),
                self.generation.load(Ordering::Acquire),
            )
        };
        let Some(cache) = config.rule_cache.clone() else {
            return Ok(());
        };
        let published = release::fetch_packs(None).await?;
        let (prepared, policy) = tokio::task::spawn_blocking(move || -> Result<_> {
            let prepared = catalogs::prepare(&cache, &published.sites, &published.ip)?
                .with_publication(
                    published
                        .publication
                        .ok_or(Error::Config("official publication required"))?,
                )?;
            let policy = Policy::prepare_packs(config, &prepared.packs)?;
            Ok((prepared, policy))
        })
        .await
        .map_err(|_| Error::Cancelled)??;
        {
            let _commit = self.updates.lock().map_err(|_| Error::Cancelled)?;
            if stop.is_cancelled() || self.generation.load(Ordering::Acquire) != generation {
                return Err(Error::Config("configuration changed during PGR update"));
            }
            // Only metadata publication is serialized; download, decode and
            // index construction happen before this short management commit.
            prepared.commit()?;
            self.policy.install(policy)?;
            self.generation.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }
    pub(super) async fn run_rule_updates(self: Arc<Self>, stop: CancellationToken) {
        let mut next = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = timer.tick() => {}
            }
            let operation = async {
                if self.refresh_rules().await.is_err() {
                    eprintln!("PGR cache refresh rejected; retaining the current policy");
                }
                let hours = self
                    .config
                    .read()
                    .map(|c| c.egress.update_interval_hours)
                    .unwrap_or(0);
                if hours != 0 && tokio::time::Instant::now() >= next {
                    next =
                        tokio::time::Instant::now() + Duration::from_secs(u64::from(hours) * 3600);
                    if self.update_rules(&stop).await.is_err() {
                        eprintln!("PGR download not applied; retaining the current policy");
                    }
                }
            };
            tokio::select! { biased; _ = stop.cancelled() => return, _ = operation => {} }
        }
    }
}
