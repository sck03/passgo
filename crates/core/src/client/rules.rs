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
        let custom = config.routing.updates.source_url.is_some()
            || config.routing.updates.sites_url.is_some()
            || config.routing.updates.ip_url.is_some();
        let strict = config.routing.updates.verify_sha256;
        let progress = self.download_observer();
        tokio::spawn(async move {
            let result = async {
                let proxy = format!("socks5h://{address}");
                let current=config.routing.encoded_packs();
                let published = tokio::select! {
                    _ = stop.cancelled() => return Err(Error::Cancelled),
                    result = release::fetch_configured_packs(Some(&proxy), &config.routing.updates,(&current.0,&current.1), Some(progress)) => result?,
                };
                if expected != client.state().generation {
                    return Err(Error::Config("configuration changed"));
                }
                let path = config.routing.updates.cache_dir.clone();
                let mut routing = config.routing.clone();
                let rules = config.rules.clone();
                let dns = config.dns.clone();
                let (prepared, routing) = tokio::task::spawn_blocking(move || -> Result<_> {
                    let mut prepared = catalogs::prepare(&path, &published.sites, &published.ip)?;
                    if let Some(publication)=published.publication {prepared=prepared.with_publication(publication)?;}
                    routing.install(prepared.packs.clone(), &rules, dns.as_ref())?;
                    Ok((prepared, routing))
                })
                .await
                .map_err(|_| Error::Cancelled)??;
                // Once admitted, this owned transaction must finish disk + live
                // publication even when its requester is dropped.
                client.owned_rule_commit(expected, prepared, routing).await
            }
            .await;
            client.rule_updates.running.store(false, Ordering::Release);
            client.rule_status(match &result {
                Ok(_) if custom && !strict => {
                    "自定义规则已更新，格式/类型已检查；未核验外部 SHA-256"
                }
                Ok(_) if custom => "自定义规则已更新，外部 SHA-256 与格式/类型已核验",
                Ok(_) => "规则已更新，新连接立即生效",
                Err(error) => update_failure(error),
            });
            match result {
                Ok(_) => client.event(None, "RULES_UPDATED"),
                Err(error) => client.event(
                    None,
                    &format!("RULE_UPDATE_FAILED detail={}", update_failure(&error)),
                ),
            }
        });
        Response::ok(self.snapshot())
    }
    async fn owned_rule_commit(
        self: &Arc<Self>,
        expected: u64,
        prepared: catalogs::Prepared,
        routing: route::Routing,
    ) -> Result<()> {
        let owner = self.clone();
        tokio::spawn(async move { owner.commit_rule_update(expected, prepared, routing).await })
            .await
            .map_err(|_| Error::Cancelled)?
    }
    async fn commit_rule_update(
        &self,
        expected: u64,
        prepared: catalogs::Prepared,
        routing: route::Routing,
    ) -> Result<()> {
        let serial = self.control_lock.lock().await;
        if self.state().generation != expected || !self.state().running {
            return Err(Error::Config("configuration changed"));
        }
        let generation = expected
            .checked_add(1)
            .ok_or(Error::Config("generation exhausted"))?;
        // Disk operations never run on a Tokio worker or under the state RwLock.
        let prepared = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut prepared = prepared;
            prepared.publish()?;
            Ok(prepared)
        })
        .await
        .map_err(|_| Error::Cancelled)??;
        {
            let mut state = self.state.write().expect("state lock");
            Arc::make_mut(&mut state.config).routing = routing;
            state.generation = generation;
            state.path_generation = state.generation;
            state.url_tests = Default::default();
        }
        drop(serial);
        self.changed();
        // Hold the pack's file lock until collection ends, outside the control writer.
        tokio::task::spawn_blocking(move || prepared.prune())
            .await
            .map_err(|_| Error::Cancelled)?;
        Ok(())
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

fn update_failure(error: &Error) -> &'static str {
    match error {
        Error::Cancelled => "规则更新已取消，继续使用当前规则",
        Error::Io(_) => "规则缓存读写失败，请检查空间与权限；继续使用当前规则",
        Error::Config("configuration changed") => {
            "更新期间配置已改变，继续使用当前规则，请刷新状态"
        }
        Error::Config("rule download timed out" | "rule release timed out") => {
            "规则下载超时，请检查节点链路与共享限速；继续使用当前规则"
        }
        Error::Config("rule download interrupted") => {
            "规则下载中断，请检查节点链路；继续使用当前规则"
        }
        Error::Config("rule source unavailable; retained previous rules") => {
            "规则源连接失败或拒绝请求，继续使用当前规则"
        }
        _ => "规则数据或发布校验失败，继续使用当前规则",
    }
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
