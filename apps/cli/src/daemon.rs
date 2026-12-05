use super::Result;
use passgo_control::{Command, ipc};
use passgo_core::{client::Client, config::ServerConfig, server::Server};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub async fn client(path: PathBuf, reload: bool) -> Result<()> {
    let path = path.canonicalize()?;
    let mut client = Client::from_file(&path)?;
    let mut path = path;
    let mut fallback: Option<(PathBuf, Arc<Client>)> = None;
    loop {
        match run_client(path.clone(), client.clone(), reload).await {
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
) -> Result<Option<(PathBuf, Arc<Client>)>> {
    let config = client.config();
    let (restart, mut restarting) = tokio::sync::mpsc::channel(1);
    let pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::<Result<()>>::new();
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
        println!("SOCKS5 {}", listener.local_addr()?);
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
            passgo_core::dns::serve(c, dns, stop).await?;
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
        let handler: ipc::Handler = Arc::new(move |req| {
            let c = c.clone();
            let restart = restart.clone();
            let pending = pending.clone();
            Box::pin(async move { super::restart::command(c, req.command, restart, pending).await })
        });
        tasks.spawn(async move {
            ipc::serve(&endpoint, handler).await?;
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
