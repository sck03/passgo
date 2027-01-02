//! One process-wide control listener and one serial owner of lifecycle changes.
use super::{event_log, shutdown_signal};
use crate::{
    Result,
    restart::{self, Listeners},
    system_proxy::Manager,
};
use passgo_control::{Command, Response, ipc};
use passgo_core::client::Client;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

type Write = (Command, oneshot::Sender<Response>);
type Tasks = tokio::task::JoinSet<Result<()>>;

fn handler(
    current: watch::Receiver<Arc<Client>>,
    writes: mpsc::Sender<Write>,
    proxy: Arc<Manager>,
) -> ipc::Handler {
    Arc::new(move |req| {
        let mut current = current.clone();
        let writes = writes.clone();
        let proxy = proxy.clone();
        Box::pin(async move {
            let command = req.command;
            // A full snapshot also serves as a barrier after a lost write receipt.
            let mut response = if (command.read_only() && !matches!(command, Command::Snapshot))
                || matches!(command, Command::TestNode { .. })
            {
                let client = current.borrow_and_update().clone();
                if matches!(command, Command::Watch { .. }) {
                    tokio::select! {
                        result = client.command(command) => result,
                        _ = current.changed() => Response::ok(current.borrow().snapshot()),
                    }
                } else {
                    client.command(command).await
                }
            } else {
                // An admitted command outlives its IPC reader. It is never replayed.
                let (send, receive) = oneshot::channel();
                if writes.try_send((command, send)).is_err() {
                    return Response::error("CONTROL_BUSY");
                }
                receive
                    .await
                    .unwrap_or_else(|_| Response::error("CONTROL_FAILED"))
            };
            proxy.annotate(&mut response);
            response
        })
    })
}

struct Runtime {
    client: Arc<Client>,
    listeners: Listeners,
    tasks: Tasks,
    cancel: CancellationToken,
    logger: Option<tokio::task::JoinHandle<()>>,
    log_stop: CancellationToken,
}

impl Runtime {
    fn start(
        client: Arc<Client>,
        listeners: Listeners,
        tun: Option<passgo_core::config::TunConfig>,
        writer: Option<crate::log_store::Writer>,
    ) -> Self {
        let cancel = CancellationToken::new();
        let mut tasks = tokio::task::JoinSet::<Result<()>>::new();
        let events = client.subscribe_event_log();
        let logging = client.clone();
        let log_stop = CancellationToken::new();
        let logging_stop = log_stop.clone();
        let logger = tokio::spawn(async move {
            event_log::run(logging, events, writer, logging_stop).await;
        });
        let monitoring = client.clone();
        let monitor_stop = cancel.clone();
        tasks.spawn(async move {
        let mut watch = passgo_network_watch::NetworkWatcher::new();
        monitoring.set_network_monitor(watch.is_ok());
        if let Ok(watch) = &mut watch {
            loop {
                tokio::select! { biased;
                    _ = monitor_stop.cancelled() => return Ok(()),
                    change = watch.changed() => {
                        if change.is_err() || monitoring.network_changed().await.is_err() { break; }
                    }
                }
            }
            monitoring.set_network_monitor(false);
        }
        monitor_stop.cancelled().await;
        Ok(())
    });
        for (_, listener) in &listeners.ingress {
            let listener = listener.clone();
            let c = client.clone();
            let stop = cancel.clone();
            tasks.spawn(async move {
                passgo_core::socks::serve(listener, c, stop)
                    .await
                    .map_err(|e| super::task_failure("proxy-listener", e))?;
                Ok(())
            });
        }
        if let Some(dns) = listeners.dns.clone() {
            let c = client.clone();
            let stop = cancel.clone();
            tasks.spawn(async move {
                passgo_core::dns::serve_bound(c, dns.udp, dns.tcp, stop)
                    .await
                    .map_err(|e| super::task_failure("dns-listener", e))?;
                Ok(())
            });
        }
        if let Some(tun) = tun {
            let c = client.clone();
            let stop = cancel.clone();
            tasks.spawn(async move {
                passgo_net::serve(c, tun, stop)
                    .await
                    .map_err(|e| super::task_failure("tun-start", e))?;
                Ok(())
            });
        }
        Self {
            client,
            listeners,
            tasks,
            cancel,
            logger: Some(logger),
            log_stop,
        }
    }

    fn start_updates(&mut self) {
        let client = self.client.clone();
        let stop = self.cancel.clone();
        self.tasks.spawn(async move {
            client.run_rule_updates(stop).await;
            Ok(())
        });
        let client = self.client.clone();
        let stop = self.cancel.clone();
        self.tasks.spawn(async move {
            client.run_subscription_updates(stop).await;
            Ok(())
        });
    }

    async fn stop(&mut self) {
        self.cancel.cancel();
        self.client.cancellation().cancel();
        self.tasks.shutdown().await;
        self.client.retire().await;
        self.log_stop.cancel();
        if let Some(mut logger) = self.logger.take()
            && tokio::time::timeout(Duration::from_secs(3), &mut logger)
                .await
                .is_err()
        {
            logger.abort();
        }
    }
}

struct Reload {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
    retry_at: Option<Instant>,
}
impl Reload {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            seen: None,
            retry_at: None,
        }
    }

    async fn check(&mut self, client: &Arc<Client>) {
        let stamp = tokio::fs::metadata(&self.path)
            .await
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let changed = stamp != self.seen;
        if !changed && self.retry_at.is_none_or(|retry| Instant::now() < retry) {
            return;
        }
        self.seen = stamp;
        self.retry_at = None;
        if stamp.is_none() {
            eprintln!("reload skipped: configuration unavailable");
            return;
        }
        let path = self.path.clone();
        let source_revision =
            match tokio::task::spawn_blocking(move || passgo_core::config::file_revision(&path))
                .await
            {
                Ok(Ok(revision)) => revision,
                Ok(Err(passgo_core::Error::Io(_))) => {
                    // Editors can deny reads temporarily without changing the timestamp again.
                    if changed {
                        eprintln!("reload deferred: configuration busy or unreadable");
                    }
                    self.retry_at = Some(Instant::now() + Duration::from_secs(5));
                    return;
                }
                _ => {
                    eprintln!("reload skipped: invalid or oversized configuration");
                    return;
                }
            };
        let state = client.snapshot();
        // Restoring the active file externally must invalidate a pending save.
        if state
            .pending_revision
            .as_ref()
            .unwrap_or(&state.active_revision)
            == &source_revision
        {
            return;
        }
        let reply = client
            .command(Command::ApplyFile {
                expected_instance: state.instance,
                expected_generation: state.generation,
                path: self.path.to_string_lossy().into_owned(),
                active_revision: state.active_revision,
                source_revision,
            })
            .await;
        if let Some(error) = reply.error {
            eprintln!("reload rejected: {error}");
        }
    }
}

// The supervisor releases the immutable activation pair only after its
// confirmed generation has been published and synced.
fn gateway_ready() -> bool {
    std::fs::symlink_metadata("/var/run/passgo-owned/confirmed").is_ok_and(|m| m.is_file())
        && [
            "/etc/passgo/activation.pending",
            "/etc/passgo/restore.pending",
            "/var/run/passgo-owned/stop",
        ]
        .iter()
        .all(|p| {
            std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
}

async fn change(
    runtime: &mut Runtime,
    current: &watch::Sender<Arc<Client>>,
    proxy: &Manager,
    file: &mut Reload,
    log: &crate::log_store::Lifecycle,
    command: Command,
) -> Response {
    if let Some(response) = proxy.command(runtime.client.clone(), &command).await {
        return response;
    }
    let stopping = matches!(command, Command::Stop { .. } | Command::RestartFile { .. });
    let mut response = if matches!(command, Command::RestartFile { .. }) {
        let next = match restart::prepare(&runtime.client, &runtime.listeners, command).await {
            Ok(next) => next,
            Err(code) => return Response::error(&code),
        };
        log.maintenance(false).await;
        runtime.stop().await;
        *file = Reload::new(next.path);
        *runtime = Runtime::start(next.client, next.listeners, None, log.writer());
        runtime.start_updates();
        current.send_replace(runtime.client.clone());
        Response::ok(runtime.client.snapshot())
    } else {
        runtime.client.command(command).await
    };
    if stopping && response.error.is_none() && !proxy.stop().await {
        response.error = Some("SYSTEM_PROXY_RESTORE_UNCONFIRMED".into());
    }
    response
}

pub async fn client(
    path: PathBuf,
    reload: bool,
    gateway_dns: Option<crate::router::GatewayDns>,
    log: &crate::log_store::Lifecycle,
) -> Result<()> {
    log.stage("config-path");
    let path = path.canonicalize()?;
    log.stage("config-load");
    let client = Client::from_file(&path)?;
    log.stage("gateway-policy");
    let mut config = client.config();
    if let Some(policy) = gateway_dns {
        let tun = config.tun.as_mut().ok_or("gateway DNS requires TUN")?;
        if policy.intercept() && !tun.dns_hijack {
            return Err("gateway DNS interception is not enabled in the profile".into());
        }
        tun.dns_hijack = policy.intercept();
    }
    log.stage("listener-bind");
    let listeners = Listeners::default().prepare(&client).await?;
    let proxy = Arc::new(Manager::default());
    let (current, observed) = watch::channel(client.clone());
    let (writes, mut commands) = mpsc::channel(16);
    let mut control = Tasks::new();
    if let Some(endpoint) = config.control {
        let handler = handler(observed, writes, proxy.clone());
        control.spawn(async move {
            ipc::serve(&endpoint, handler)
                .await
                .inspect_err(|e| {
                    eprintln!("control listener failed: {:?}", e.kind());
                })
                .map_err(|e| super::task_failure("control-listener", e))?;
            Ok(())
        });
    }
    let mut runtime = Runtime::start(client, listeners, config.tun, log.writer());
    log.stage("runtime");
    log.emit(
        "info",
        "DAEMON_STARTED role=client stage=tasks-started".into(),
    );
    let mut awaiting_confirmation = gateway_dns.is_some();
    if !awaiting_confirmation {
        log.maintenance(true).await;
        runtime.start_updates();
    }
    let mut file = Reload::new(path);
    let mut poll = tokio::time::interval(Duration::from_secs(1));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let result = loop {
        tokio::select! {
            _ = &mut shutdown => break Ok(()),
            Some((command, reply)) = commands.recv() => {
                let result = if awaiting_confirmation && !command.read_only() && !gateway_ready() {
                    Response::error("CONFIRMATION_REQUIRED")
                } else {
                    let result = change(&mut runtime, &current, &proxy, &mut file, log, command).await;
                    if !awaiting_confirmation && let Some(snapshot) = &result.snapshot {
                        log.maintenance(snapshot.running).await;
                    }
                    result
                };
                let _ = reply.send(result);
            }
            Some(result) = control.join_next(), if !control.is_empty() => break listener_result(result),
            Some(result) = runtime.tasks.join_next() => break listener_result(result),
            _ = poll.tick(), if reload || awaiting_confirmation => {
                if awaiting_confirmation {
                    if !gateway_ready() { continue; }
                    awaiting_confirmation = false;
                    log.maintenance(runtime.client.snapshot().running).await;
                    runtime.start_updates();
                }
                if reload { file.check(&runtime.client).await; }
            },
        }
    };
    log.maintenance(false).await;
    control.shutdown().await;
    if !proxy.stop().await {
        eprintln!("system proxy restore unconfirmed; run proxy-recover");
    }
    runtime.stop().await;
    result
}

fn listener_result(result: std::result::Result<Result<()>, tokio::task::JoinError>) -> Result<()> {
    result??;
    Err("listener exited unexpectedly".into())
}
