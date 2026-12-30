//! Demand-driven URLTest. Each immutable config/network revision owns its samples.
use super::*;
use crate::config::UrlTestConfig;
use futures_util::future::try_join_all;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) struct Plan<'a> {
    pub node: &'a Node,
    pub key: selection::Key,
    pub paths: Vec<(selection::Key, (Protocol, Carrier))>,
    pub reason: &'static str,
}

#[derive(Clone, Copy)]
enum Outcome {
    Measured(Duration),
    Unavailable(&'static str),
    Terminal(Reject),
}
#[derive(Clone, Copy, Default)]
enum Source {
    #[default]
    Unknown,
    Explicit,
    Demand,
}
impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::Explicit => "显式测量",
            Self::Demand => "新业务按需测量",
        }
    }
}
#[derive(Default)]
struct Sample {
    value: Option<(tokio::time::Instant, Outcome)>,
    source: Source,
}
struct Measurement {
    delay: Duration,
    age_ms: u64,
    cached: bool,
    source: Source,
}
type Entry = Arc<Mutex<Sample>>;
#[derive(Default)]
pub(super) struct Measurements {
    // At most 16 configured nodes × 5 protocols × 2 carriers per revision.
    samples: Mutex<HashMap<(String, Protocol, Carrier), Entry>>,
}
impl Measurements {
    /// Bounded, nonblocking telemetry; reading a page never starts a probe.
    pub(super) fn snapshot(&self, config: &UrlTestConfig) -> passgo_control::UrlTestView {
        let mut view = passgo_control::UrlTestView {
            interval_secs: config.interval_secs,
            tolerance_ms: config.tolerance_ms,
            ..Default::default()
        };
        let Ok(samples) = self.samples.try_lock() else {
            view.busy = true;
            return view;
        };
        view.total = samples.len();
        let mut entries: Vec<_> = samples.iter().collect();
        entries.sort_unstable_by_key(|((node, p, c), _)| {
            (
                node.as_str(),
                *p as u8,
                match c {
                    Carrier::H2 => 0,
                    Carrier::H3 => 1,
                },
            )
        });
        for ((node, protocol, carrier), entry) in entries
            .into_iter()
            .take(passgo_control::URL_TEST_VIEW_LIMIT)
        {
            let mut row = passgo_control::ProbeSampleView {
                node: node.clone(),
                protocol: format!("{protocol:?}"),
                carrier: format!("{carrier:?}"),
                reason: "MEASURING".into(),
                ..Default::default()
            };
            if let Ok(sample) = entry.try_lock()
                && let Some((at, outcome)) = sample.value
            {
                row.source = sample.source.label().into();
                let age = at.elapsed();
                row.age_ms = Some(age.as_millis().min(u64::MAX as u128) as u64);
                row.fresh = age < Duration::from_secs(config.interval_secs);
                row.reason = match outcome {
                    Outcome::Measured(delay) => {
                        row.delay_ms = Some(delay.as_millis() as u64);
                        "MEASURED".into()
                    }
                    Outcome::Unavailable(reason) => reason.into(),
                    Outcome::Terminal(reason) => format!("TERMINAL_{reason}"),
                };
            }
            view.samples.push(row);
        }
        view
    }
}

fn rank<T>(entries: &mut [(Duration, T)], current: impl Fn(&T) -> bool, tolerance: Duration) {
    entries.sort_by_key(|(delay, _)| *delay);
    if let Some((best, _)) = entries.first()
        && let Some(i) = entries
            .iter()
            .position(|(delay, value)| current(value) && *delay <= *best + tolerance)
    {
        entries[..=i].rotate_right(1);
    }
}

impl Client {
    /// Explicit measurement of one configured member. Shares the cache, terminal
    /// outcomes and concurrency bound with URLTest, without changing selection.
    pub(super) async fn test_node(&self, generation: u64, name: &str, protocol: &str) -> Response {
        let state = self.state();
        if generation != state.generation {
            return Response::error("CONFLICT");
        }
        if !state.running {
            return Response::error("CORE_STOPPED");
        }
        let Some(config) = &state.config.url_test else {
            return Response::error("URLTEST_CONFIG_REQUIRED");
        };
        let Some(node) = state.config.nodes.iter().find(|n| n.name == name) else {
            return Response::error("NODE");
        };
        let Some(&protocol) = state
            .config
            .protocols
            .iter()
            .find(|p| format!("{p:?}").eq_ignore_ascii_case(protocol))
        else {
            return Response::error("PROTOCOL");
        };
        let measure = async {
            for &carrier in &state.config.carriers {
                match self
                    .measure_path(&state, config, node, protocol, carrier, Source::Explicit)
                    .await
                {
                    Ok(Some(measured)) => {
                        return Ok(passgo_control::ProbeView {
                            source: measured.source.label().into(),
                            node: name.into(),
                            protocol: format!("{protocol:?}"),
                            carrier: format!("{carrier:?}"),
                            delay_ms: measured.delay.as_millis() as u64,
                            cached: measured.cached,
                            age_ms: measured.age_ms,
                        });
                    }
                    Ok(None) => continue,
                    Err(Error::Protocol(Reject::Denied)) => return Err("PROBE_DENIED"),
                    Err(_) => return Err("PROBE_FAILED"),
                }
            }
            Err("PROBE_UNAVAILABLE")
        };
        let result = tokio::select! { biased;
            _ = state.cancel.cancelled() => Err("CORE_STOPPED"),
            _ = state.network_cancel.cancelled() => Err("CONFLICT"),
            result = tokio::time::timeout(Duration::from_secs(15), measure) => result.unwrap_or(Err("PROBE_TIMEOUT")),
        };
        let snapshot = self.snapshot();
        if snapshot.generation != generation
            || snapshot.network_generation != state.network_generation
        {
            return Response::error("CONFLICT");
        }
        match result {
            Ok(probe) => {
                let mut response = Response::ok(snapshot);
                response.probe = Some(probe);
                response
            }
            Err(code) => Response::error(code),
        }
    }

    pub(super) async fn rank_nodes_by_url<'a>(
        &self,
        state: &ClientState,
        scope: &selection::Key,
        plans: Vec<Plan<'a>>,
        test_paths: bool,
    ) -> Result<Vec<Plan<'a>>> {
        let mut pending = Vec::with_capacity(plans.len());
        for mut plan in plans {
            pending.push(async move {
                let score = self.test_paths(state, &mut plan, test_paths).await?;
                Ok::<_, Error>(score.map(|time| (time, plan)))
            });
        }
        let mut scores: Vec<_> = try_join_all(pending).await?.into_iter().flatten().collect();
        let config = state
            .config
            .url_test
            .as_ref()
            .ok_or(Error::Config("missing URLTest URL"))?;
        let selector = self.node_selector.lock().await;
        rank(
            &mut scores,
            |p| Some(&p.key) == selector.current(scope),
            Duration::from_millis(config.tolerance_ms),
        );
        Ok(scores.into_iter().map(|(_, plan)| plan).collect())
    }

    pub(super) async fn test_paths(
        &self,
        state: &ClientState,
        plan: &mut Plan<'_>,
        test_all: bool,
    ) -> Result<Option<Duration>> {
        let config = state
            .config
            .url_test
            .as_ref()
            .ok_or(Error::Config("missing URLTest URL"))?;
        let node = plan.node;
        if !test_all {
            // Preserve the protocol group's full ordering for business traffic.
            for (_, (protocol, carrier)) in &plan.paths {
                if let Some(delay) = self
                    .measure_path(state, config, node, *protocol, *carrier, Source::Demand)
                    .await?
                {
                    return Ok(Some(delay.delay));
                }
            }
            return Ok(None);
        }
        let mut pending = Vec::with_capacity(plan.paths.len());
        for path in std::mem::take(&mut plan.paths) {
            pending.push(async move {
                let (protocol, carrier) = path.1;
                let delay = self
                    .measure_path(state, config, node, protocol, carrier, Source::Demand)
                    .await?;
                Ok::<_, Error>(delay.map(|d| (d.delay, path)))
            });
        }
        let mut scored: Vec<_> = try_join_all(pending).await?.into_iter().flatten().collect();
        let selector = self.selector.lock().await;
        rank(
            &mut scored,
            |p| Some(&p.0) == selector.current(&plan.key),
            Duration::from_millis(config.tolerance_ms),
        );
        let first = scored.first().map(|entry| entry.0);
        plan.paths = scored.into_iter().map(|(_, path)| path).collect();
        Ok(first)
    }

    async fn measure_path(
        &self,
        state: &ClientState,
        config: &UrlTestConfig,
        node: &Node,
        protocol: Protocol,
        carrier: Carrier,
        source: Source,
    ) -> Result<Option<Measurement>> {
        let entry = {
            let mut map = state.url_tests.samples.lock().await;
            map.entry((node.name.clone(), protocol, carrier))
                .or_default()
                .clone()
        };
        let mut sample = entry.lock().await;
        let (outcome, age_ms, cached) = match sample.value {
            Some((at, outcome)) if at.elapsed() < Duration::from_secs(config.interval_secs) => {
                (outcome, at.elapsed().as_millis() as u64, true)
            }
            _ => {
                let _permit = self
                    .probe_slots
                    .acquire()
                    .await
                    .expect("probe slots never close");
                // Allocate the TCP/TLS driver's buffers only once a path obtains a probe slot.
                sample.value = None;
                sample.source = source;
                let outcome =
                    Box::pin(self.probe_url(state, config, node, protocol, carrier, &mut sample))
                        .await;
                sample.value = Some((tokio::time::Instant::now(), outcome));
                (outcome, 0, false)
            }
        };
        match outcome {
            Outcome::Measured(delay) => Ok(Some(Measurement {
                delay,
                age_ms,
                cached,
                source: sample.source,
            })),
            Outcome::Unavailable(_) => Ok(None),
            Outcome::Terminal(reason) => Err(reason.into()),
        }
    }

    async fn probe_url(
        &self,
        state: &ClientState,
        config: &UrlTestConfig,
        node: &Node,
        protocol: Protocol,
        carrier: Carrier,
        sample: &mut Sample,
    ) -> Outcome {
        let target = config.url.target();
        let mut options = FlowOptions::tcp();
        if let Some(rule) = state.config.routing.decide_flow(
            &state.config.rules,
            target,
            passgo_protocol::Kind::Tcp,
        ) {
            if rule.action != route::Action::Proxy {
                return Outcome::Terminal(Reject::Denied);
            }
            if rule.node.as_ref().is_some_and(|target| {
                state
                    .config
                    .proxy_groups
                    .iter()
                    .find(|group| &group.name == target)
                    .map_or(target != &node.name, |group| {
                        group
                            .members(&state.config)
                            .iter()
                            .all(|member| member.name != node.name)
                    })
            }) || rule.protocol.is_some_and(|v| v != protocol)
                || rule.requirements.apply(&mut options).is_err()
                || !options.allows(protocol)
            {
                return Outcome::Unavailable("RULE_CONSTRAINT");
            }
        }
        let Ok(bridge) = self.pipe() else {
            return Outcome::Unavailable("GLOBAL_LIMIT");
        };
        options.window_bytes = state
            .config
            .resources
            .window_limit(self.slots.buffer_limit());
        let started = Instant::now();
        // Only preparation errors can skip a candidate on the strength of a failed dial.
        let prepare = async {
            let token = token(node, &self.credentials).map_err(|_| Reject::Auth)?;
            let key = connections::pool_key(state, node, carrier, protocol);
            let (conn, caps) = self
                .connection(
                    &key,
                    node,
                    &token,
                    carrier,
                    state.config.family,
                    connections::ConnectionMode::Normal,
                )
                .await?;
            self.observe_capabilities(state, node, &key, &conn, &caps)
                .await;
            if !caps.supports(protocol, &options) {
                return Err(Reject::ModeUnavailable.into());
            }
            let stream = conn
                .open(
                    &authority_at(node, conn.peer.port()),
                    &state.config.path,
                    &token,
                    protocol,
                )
                .await?;
            options.bind_path(stream.native_limit())?;
            Ok::<_, Error>((conn, stream))
        };
        let (_conn, stream) = match tokio::time::timeout(Duration::from_secs(4), prepare).await {
            Ok(Ok(ready)) => ready,
            Ok(Err(Error::Transport(
                passgo_transport::Error::Tls | passgo_transport::Error::Auth,
            ))) => return Outcome::Terminal(Reject::Auth),
            Ok(Err(Error::Protocol(reason @ (Reject::Denied | Reject::Auth)))) => {
                return Outcome::Terminal(reason);
            }
            Ok(Err(Error::Protocol(Reject::ModeUnavailable | Reject::Capability))) => {
                return Outcome::Unavailable("CAPABILITY");
            }
            _ => return Outcome::Unavailable("PREPARE_FAILED"),
        };
        // On cancellation another waiter must see that this OPEN may have reached the target.
        sample.value = Some((
            tokio::time::Instant::now(),
            Outcome::Terminal(Reject::Timeout),
        ));
        let mut link = match tokio::time::timeout(
            Duration::from_secs(4),
            self.negotiate(stream, protocol, target, &options, state.network_generation),
        )
        .await
        {
            Ok(Ok(link)) => link,
            // A missing/invalid OK is ambiguous. Never retry this OPEN via another path.
            Ok(Err(error)) => return Outcome::Terminal(session::reason(&error)),
            Err(_) => return Outcome::Terminal(Reject::Timeout),
        };
        let result = measure_head(&mut link, config, started, bridge).await;
        match result {
            Ok(delay) => Outcome::Measured(delay),
            Err(Error::Protocol(reason @ (Reject::Denied | Reject::Auth))) => {
                Outcome::Terminal(reason)
            }
            Err(Error::Transport(passgo_transport::Error::Tls)) => Outcome::Terminal(Reject::Auth),
            _ => Outcome::Unavailable("HTTP_FAILED"),
        }
    }
}

async fn measure_head(
    link: &mut Link,
    config: &UrlTestConfig,
    started: Instant,
    (mut http, pipe): (pipe::End, pipe::End),
) -> Result<Duration> {
    let mut state = session::tcp::TcpState::new(Box::new(pipe), link)?;
    let failed = tokio_util::sync::CancellationToken::new();
    let drive = async {
        while !state.finished() {
            let input = tokio::select! { biased;
                _ = failed.cancelled() => {
                    return session::close::reject(link, Reject::Expired).await;
                }
                input = state.next(link) => input?,
            };
            // A failed HTTP response must not cancel a partially sent record.
            // Observe termination only once this protocol effect completes.
            state.process(input, link).await?;
        }
        state.finish_confirmed(link).await?;
        Ok::<_, Error>(())
    };
    tokio::pin!(drive);
    // Keep the duplex endpoint alive until the FIN exchange. An early driver
    // failure is terminal for this request, even if the HTTP read is pending.
    let response = tokio::select! { biased;
        response = tokio::time::timeout(Duration::from_secs(4), config.url.head(&mut http)) => {
            match response {
                Ok(result) => result.map_err(Error::from),
                Err(_) => Err(Reject::Timeout.into()),
            }
        }
        closed = &mut drive => {
            closed?;
            return Err(passgo_transport::Error::Eof.into());
        }
    };
    if let Err(error) = response {
        failed.cancel();
        // Retain the driver through the ordered RESET/EOF exchange, while a
        // stalled carrier still has a bounded teardown and its normal lease.
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut drive).await;
        return Err(error);
    }
    let delay = started.elapsed();
    // HEAD has no body. Allow a bounded TLS shutdown tail and finish TCP
    // normally without including peer close latency in the measured delay.
    let drain = async {
        http.shutdown().await?;
        let mut tail = http.take(4097);
        if tokio::io::copy(&mut tail, &mut tokio::io::sink()).await? > 4096 {
            return Err(passgo_transport::Error::Http.into());
        }
        Ok::<_, Error>(())
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::try_join!(drive, drain)
    })
    .await
    .map_err(|_| Reject::Timeout)??;
    Ok(delay)
}

#[cfg(test)]
#[path = "url_test_tests.rs"]
mod telemetry_tests;
