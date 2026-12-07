use super::*;
use crate::route::{catalogs, release};
use std::sync::atomic::AtomicBool;
#[derive(Default)]
pub(super) struct UpdateState {
    pub running: AtomicBool,
    pub status: RwLock<String>,
}
impl Client {
    fn rule_status(&self, value: &str) {
        *self.rule_updates.status.write().expect("rule status") = value.into();
        self.changed();
    }
    pub(super) async fn start_rule_update(self: &Arc<Self>, expected: u64) -> Response {
        let _serial = self.control_lock.lock().await;
        let state = self.state();
        if expected != state.generation {
            return Response::error("CONFLICT");
        }
        if !state.running {
            return Response::error("START_CORE_FOR_RULE_UPDATE");
        }
        let config = state.config;
        let Some(mut address) = config.listen.first().copied() else {
            return Response::error("RULE_UPDATE_NEEDS_SOCKS");
        };
        if address.ip().is_unspecified() {
            address.set_ip(if address.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        if self.rule_updates.running.swap(true, Ordering::AcqRel) {
            return Response::error("RULE_UPDATE_BUSY");
        }
        self.rule_status("正在下载并验证开源规则");
        let client = self.clone();
        let stop = state.cancel;
        tokio::spawn(async move {
            let result = tokio::select! {
                _ = stop.cancelled() => Err(Error::Cancelled),
                result = async {
                    let proxy = format!("socks5h://{address}");
                    let published = release::fetch_packs(Some(&proxy)).await?;
                    if expected != client.state().generation { return Err(Error::Config("configuration changed")); }
                    let path = config.routing.updates.cache_dir.clone();
                    let mut routing=config.routing.clone();let rules=config.rules.clone();let dns=config.dns.clone();
                    let (prepared,routing) = tokio::task::spawn_blocking(move || -> Result<_> {
                        let prepared=catalogs::prepare(&path,&published.sites,&published.ip)?.with_publication(published.publication)?;
                        routing.install(prepared.packs.clone(),&rules,dns.as_ref())?;
                        Ok((prepared,routing))
                    })
                        .await.map_err(|_| Error::Cancelled)??;
                    let _serial = client.control_lock.lock().await;
                    if expected != client.state().generation { return Err(Error::Config("configuration changed")); }
                    // Only this final management commit is serialized; DNS, download,
                    // parsing and fsync never hold the control/configuration lock.
                    prepared.commit()?;
                    let mut state = client.state.write().expect("state lock");
                    Arc::make_mut(&mut state.config).routing=routing;
                    state.generation += 1;
                    state.path_generation = state.generation;
                    state.url_tests = Default::default();
                    Ok(())
                } => result,
            };
            client.rule_updates.running.store(false, Ordering::Release);
            client.rule_status(if result.is_ok() {
                "规则已更新，新连接立即生效"
            } else {
                "更新未应用，继续使用当前规则（源不可达、校验失败或配置已变更）"
            });
        });
        Response::ok(self.snapshot())
    }
    /// Shared by every daemon frontend. No updater runs unless explicitly configured.
    pub async fn run_rule_updates(self: Arc<Self>, stop: CancellationToken) {
        let mut next = Instant::now() + Duration::from_secs(30);
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = timer.tick() => {
                    let state = self.state();
                    let hours = state.config.routing.updates.interval_hours;
                    if hours != 0 && Instant::now() >= next && state.running {
                        next = Instant::now() + Duration::from_secs(u64::from(hours) * 3600);
                        let _ = self.start_rule_update(state.generation).await;
                    }
                }
            }
        }
    }
}
