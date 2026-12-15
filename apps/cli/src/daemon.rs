use super::Result;
use passgo_control::{Command, ipc};
use passgo_core::{client::Client, config::ServerConfig, server::Server};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub async fn client(
    path: PathBuf,
    reload: bool,
    gateway_dns: Option<crate::router::GatewayDns>,
) -> Result<()> {
    let path = path.canonicalize()?;
    let mut client = Client::from_file(&path)?;
    let mut path = path;
    let mut fallback: Option<(PathBuf, Arc<Client>)> = None;
    loop {
        match run_client(path.clone(), client.clone(), reload, gateway_dns).await {
            Ok(Some((next_path, next))) => {
                fallback = Some((path, client));
                path = next_path;
                client = next;
            }
            Ok(None) => return Ok(()),
            Err(error) => {
                let Some((old_path, old)) = fallback.take() else {
                    return Err(error);
                };
                eprintln!("restart failed; restoring previous daemon configuration");
                let snapshot = old.snapshot();
                let restored = old
                    .command(Command::Start {
                        expected_instance: snapshot.instance,
                        expected_generation: snapshot.generation,
                    })
                    .await;
                if restored.error.is_some() {
                    return Err(error);
                }
                path = old_path;
                client = old;
            }
        }
    }
}
async fn run_client(
    path: PathBuf,
    client: Arc<Client>,
    reload: bool,
    gateway_dns: Option<crate::router::GatewayDns>,
) -> Result<Option<(PathBuf, Arc<Client>)>> {
    let mut config = client.config();
    if let Some(policy) = gateway_dns {
        let tun = config.tun.as_mut().ok_or("gateway DNS requires TUN")?;
        if policy.intercept() && !tun.dns_hijack {
            return Err("gateway DNS interception is not enabled in the profile".into());
        }
        tun.dns_hijack = policy.intercept();
    }
    let (restart, mut restarting) = tokio::sync::mpsc::channel(1);
    let pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::<Result<()>>::new();
    let proxy = Arc::new(super::system_proxy::Manager::default());
    let platform_commands = Arc::new(tokio::sync::Semaphore::new(16));
    let platform_lock = Arc::new(tokio::sync::Mutex::new(()));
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
    let updater = client.clone();
    let update_stop = cancel.clone();
    tasks.spawn(async move {
        updater.run_rule_updates(update_stop).await;
        Ok(())
    });
    let updater = client.clone();
    let update_stop = cancel.clone();
    tasks.spawn(async move {
        updater.run_subscription_updates(update_stop).await;
        Ok(())
    });
    for addr in &config.listen {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("SOCKS5/HTTP {}", listener.local_addr()?);
        let c = client.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            passgo_core::socks::serve(listener, c, stop).await?;
            Ok(())
        });
    }
    if let Some(dns) = config.dns {
        let c = client.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            passgo_core::dns::serve(c, dns, stop)
                .await
                .inspect_err(|e| {
                    if let passgo_core::Error::Io(e) = e {
                        eprintln!("DNS listener failed: {:?}", e.kind());
                    }
                })?;
            Ok(())
        });
    }
    if let Some(tun) = config.tun {
        let c = client.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            passgo_net::serve(c, tun, stop).await?;
            Ok(())
        });
    }
    if let Some(endpoint) = config.control {
        let c = client.clone();
        let proxy = proxy.clone();
        let handler: ipc::Handler = Arc::new(move |req| {
            let c = c.clone();
            let restart = restart.clone();
            let pending = pending.clone();
            let proxy = proxy.clone();
            let platform_lock = platform_lock.clone();
            let slots = platform_commands.clone();
            Box::pin(async move {
                if matches!(
                    req.command,
                    Command::Health | Command::Snapshot | Command::Watch { .. }
                ) {
                    let mut response =
                        super::restart::command(c, req.command, restart, pending).await;
                    proxy.annotate(&mut response);
                    return response;
                }
                if !matches!(
                    req.command,
                    Command::SystemProxy { .. }
                        | Command::Stop { .. }
                        | Command::RestartFile { .. }
                ) {
                    let mut response =
                        super::restart::command(c, req.command, restart, pending).await;
                    proxy.annotate(&mut response);
                    return response;
                }
                let Ok(slot) = slots.try_acquire_owned() else {
                    return passgo_control::Response::error("CONTROL_BUSY");
                };
                // Once admitted, platform ownership completes even if the UI disconnects.
                tokio::spawn(async move {
                    let _slot = slot;
                    let _serial = platform_lock.lock().await;
                    let mut response =
                        if let Some(response) = proxy.command(c.clone(), &req.command).await {
                            response
                        } else {
                            let stopping = matches!(
                                req.command,
                                Command::Stop { .. } | Command::RestartFile { .. }
                            );
                            let mut response =
                                super::restart::command(c, req.command, restart, pending).await;
                            if stopping && response.error.is_none() && !proxy.stop().await {
                                response.error = Some("SYSTEM_PROXY_RESTORE_UNCONFIRMED".into());
                            }
                            response
                        };
                    proxy.annotate(&mut response);
                    response
                })
                .await
                .unwrap_or_else(|_| passgo_control::Response::error("CONTROL_FAILED"))
            })
        });
        tasks.spawn(async move {
            ipc::serve(&endpoint, handler).await.inspect_err(|e| {
                eprintln!("control listener failed: {:?}", e.kind());
            })?;
            Ok(())
        });
    }
    let mut changed = std::fs::metadata(&path)?.modified()?;
    let mut poll = tokio::time::interval(Duration::from_secs(1));
    let result = loop {
        tokio::select! {
            _=shutdown_signal()=>break Ok(None),
            Some(next)=restarting.recv()=>break Ok(Some(next)),
            result=tasks.join_next()=>break match result{Some(Ok(Ok(())))=>Err("listener exited unexpectedly".into()),Some(Ok(Err(e)))=>Err(e),Some(Err(e))=>Err(e.into()),None=>Err("no active listeners".into())},
            _=poll.tick(),if reload=>{
                if let Ok(modified)=std::fs::metadata(&path).and_then(|m|m.modified())&& modified!=changed {
                    changed=modified;
                    if !client.configuration_changed()? { continue; }
                    let reply=client.command(Command::ApplyFile{expected_instance: client.snapshot().instance, expected_generation:client.snapshot().generation,path:path.to_string_lossy().into_owned()}).await;
                    if let Some(error)=reply.error{eprintln!("reload rejected: {error}");}else{eprintln!("configuration reloaded");}
                    changed=std::fs::metadata(&path)?.modified()?;
                }
            }
        }
    };
    cancel.cancel();
    if !proxy.stop().await {
        eprintln!("system proxy restore unconfirmed; run proxy-recover");
    }
    client.cancellation().cancel();
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    result
}
pub async fn server(path: PathBuf, reload: bool) -> Result<()> {
    let server = Server::start(ServerConfig::load(&path)?).await?;
    for address in &server.addresses {
        println!("TLS H2/TCP + H3/UDP {address}");
    }
    let mut changed = std::fs::metadata(&path)?.modified()?;
    let mut poll = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _=shutdown_signal()=>break,
            _=poll.tick(),if reload=>{if let Ok(modified)=std::fs::metadata(&path).and_then(|m|m.modified())&& modified!=changed{changed=modified;match ServerConfig::load(&path).and_then(|c|server.server.reload(c)){Ok(())=>eprintln!("configuration reloaded"),Err(e)=>eprintln!("reload rejected: {e}")}}}
        }
    }
    server.shutdown().await;
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}};
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
