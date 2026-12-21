use super::Result;
#[cfg(feature = "client")]
use passgo_control::{Command, ipc};
#[cfg(feature = "client")]
use passgo_core::client::Client;
use passgo_core::{config::ServerConfig, server::Server};
#[cfg(feature = "client")]
use std::sync::Arc;
use std::{path::PathBuf, time::Duration};
#[cfg(feature = "client")]
use tokio_util::sync::CancellationToken;

#[cfg(feature = "client")]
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
#[cfg(feature = "client")]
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
pub(crate) const SERVER_STARTUP_HINTS: [&str; 7] = [
    "核心启动失败：配置的 TCP/UDP 监听端口已被占用。选择 2 修改端口，或核对并处理占用该端口的服务，再选择 4 启动。客户端端口需与服务端一致。",
    "核心启动失败：文件或监听权限不足。选择 7 查看日志，核对服务账户的配置、证书和规则库读取权限；低端口还需要绑定权限。",
    "核心启动失败：配置的监听 IP 不属于本机或当前不可用。选择 2 修改监听设置，再选择 4 启动。",
    "核心启动失败：所需文件不存在。选择 3 检查配置，核对配置、证书、私钥及规则库文件，再选择 4 启动。",
    "核心启动失败：配置内容不符合要求。选择 3 检查具体字段，选择 2 或 17 修改并保存，再选择 4 启动。",
    "核心启动失败：规则库加载失败。选择 7 查看日志，选择 9 更新规则库，再选择 4 启动。",
    "核心启动失败：证书或私钥校验失败。选择 19 检查并更换证书，保存后选择 4 启动。",
];
fn server_startup_error(error: passgo_core::Error) -> Box<dyn std::error::Error + Send + Sync> {
    let hint = match &error {
        passgo_core::Error::Io(io)
        | passgo_core::Error::Transport(passgo_transport::Error::Io(io)) => match io.kind() {
            std::io::ErrorKind::AddrInUse => Some(0),
            std::io::ErrorKind::PermissionDenied => Some(1),
            std::io::ErrorKind::AddrNotAvailable => Some(2),
            std::io::ErrorKind::NotFound => Some(3),
            _ => None,
        },
        passgo_core::Error::Config(_) | passgo_core::Error::ConfigField { .. } => Some(4),
        passgo_core::Error::Rules(_) => Some(5),
        passgo_core::Error::Transport(passgo_transport::Error::Tls) => Some(6),
        _ => None,
    };
    if let Some(hint) = hint {
        SERVER_STARTUP_HINTS[hint].into()
    } else {
        error.into()
    }
}
async fn start_server(config: ServerConfig) -> Result<passgo_core::server::RunningServer> {
    Server::start(config).await.map_err(server_startup_error)
}
pub async fn server(path: PathBuf, reload: bool) -> Result<()> {
    let server = start_server(ServerConfig::load(&path).map_err(server_startup_error)?).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[tokio::test]
    async fn occupied_tcp_or_udp_reports_the_conflict_and_releases_partial_bindings() {
        // Linux subprocess tests run concurrently in this test binary. A child
        // created between bind and close can briefly inherit a probe socket.
        // Run the real release assertions in a separate test process so those
        // unrelated forks cannot extend this fixture's descriptor lifetime.
        const CHILD: &str = "PASSGO_PORT_RELEASE_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let mut command =
                tokio::process::Command::new(std::env::current_exe().expect("test binary"));
            command.args(["--exact","daemon::tests::occupied_tcp_or_udp_reports_the_conflict_and_releases_partial_bindings","--nocapture","--test-threads=1"])
                .env(CHILD,"1").kill_on_drop(true);
            let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
                .await
                .expect("isolated port test deadline")
                .expect("isolated test process");
            assert!(
                output.status.success(),
                "isolated release test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "passgo-listen-test-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let directory = Directory(root);
        crate::tools::certificate(&directory.0, vec!["localhost".into()]).expect("certificate");
        for tcp in [true, false] {
            // Keep this fixture outside automatic ephemeral allocation. Other
            // parallel TCP/QUIC tests must not claim the port between release
            // and the assertions below. Reserve both protocols before testing.
            let (tcp_reserved, udp_reserved) = (0..128)
                .find_map(|_| {
                    let port = 10000 + rand::random::<u16>() % 10000;
                    let address = (std::net::Ipv4Addr::LOCALHOST, port);
                    let tcp = std::net::TcpListener::bind(address).ok()?;
                    let udp = std::net::UdpSocket::bind(address).ok()?;
                    Some((tcp, udp))
                })
                .expect("unused fixture port outside ephemeral range");
            let tcp_owner = if tcp {
                Some(tcp_reserved)
            } else {
                drop(tcp_reserved);
                None
            };
            let udp_owner = if tcp {
                drop(udp_reserved);
                None
            } else {
                Some(udp_reserved)
            };
            let address = tcp_owner
                .as_ref()
                .map(|s| s.local_addr().expect("TCP address"))
                .or_else(|| {
                    udp_owner
                        .as_ref()
                        .map(|s| s.local_addr().expect("UDP address"))
                })
                .expect("one listener owner");
            let config = ServerConfig {
                listen: vec![address],
                certificate: directory.0.join("server.pem"),
                private_key: directory.0.join("server-key.pem"),
                devices: Vec::new(),
                subscription: None,
                egress: Default::default(),
                protocols: passgo_protocol::Protocol::ALL.to_vec(),
                path: "/passgo".into(),
                upload_bytes_per_second: 1024 * 1024,
            };
            let error = start_server(config)
                .await
                .err()
                .expect("occupied port must fail");
            assert_eq!(error.to_string(), SERVER_STARTUP_HINTS[0]);
            if tcp {
                assert!(std::net::UdpSocket::bind(address).is_ok());
            } else {
                assert!(std::net::TcpListener::bind(address).is_ok());
            }
            drop((tcp_owner, udp_owner));
            std::net::TcpListener::bind(address).expect("TCP fixture port was not released");
            std::net::UdpSocket::bind(address).expect("UDP fixture port was not released");
        }
    }
}
