//! Server lifecycle owns critical task supervision and off-thread reload preparation.
use crate::Result;
use passgo_core::{config::ServerConfig, server::Server};
use std::{path::PathBuf, time::Duration};

pub(crate) const SERVER_STARTUP_HINTS: [&str; 7] = [
    "核心启动失败，TCP 或 UDP 监听端口已被占用。请到“配置 → 常用参数”修改端口并同步客户端，或处理占用后再启动。",
    "核心启动失败，文件或监听权限不足。请到“服务与诊断 → 日志”核对服务账户权限和低端口绑定权限。",
    "核心启动失败，监听地址不可用。请到“配置 → 常用参数”核对本机监听地址。",
    "核心启动失败，所需文件不存在。请到“配置 → 检查配置”核对配置、证书、私钥和规则库。",
    "核心启动失败，配置无效。请到“配置 → 检查配置”定位字段，修改后保存。",
    "核心启动失败，规则库加载失败。请查看日志并到“程序与规则 → 更新规则库”处理。",
    "核心启动失败，证书或私钥校验失败。请到“证书 → 申请或更换证书”检查并保存。",
];
#[derive(Debug)]
struct StartupFailure {
    hint: &'static str,
    cause: passgo_core::Error,
}
impl std::fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}",
            self.hint,
            crate::log_store::lifecycle_detail(&self.cause)
        )
    }
}
impl std::error::Error for StartupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}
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
        Box::new(StartupFailure {
            hint: SERVER_STARTUP_HINTS[hint],
            cause: error,
        })
    } else {
        error.into()
    }
}
#[cfg(test)]
pub(super) async fn start_server(
    config: ServerConfig,
) -> Result<passgo_core::server::RunningServer> {
    Server::start(config).await.map_err(server_startup_error)
}
pub async fn server(path: PathBuf, reload: bool, log: &crate::log_store::Lifecycle) -> Result<()> {
    log.stage("config-load");
    let config = ServerConfig::load(&path).map_err(server_startup_error)?;
    log.stage("server-bind");
    let mut server = Server::start(config).await.map_err(server_startup_error)?;
    log.stage("runtime");
    log.emit(
        "info",
        "DAEMON_READY role=server listeners=tcp-udp-bound".into(),
    );
    let events = server.server.subscribe_event_log();
    let owner = server.server.clone();
    let log_stop = tokio_util::sync::CancellationToken::new();
    let mut logger = tokio::spawn(super::event_log::run_events(
        events,
        move || owner.take_event_log_dropped(),
        log.writer(),
        log_stop.clone(),
    ));
    for address in &server.addresses {
        println!("TLS H2/TCP + H3/UDP {address}");
    }
    let mut changed = std::fs::metadata(&path)?.modified()?;
    log.maintenance(true).await;
    let mut poll = tokio::time::interval(Duration::from_secs(1));
    let result = loop {
        tokio::select! {
            _=super::shutdown_signal()=>break Ok(()),
            failure=server.failure()=>break failure.map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>),
            _=poll.tick(),if reload=>{
                if let Ok(modified)=std::fs::metadata(&path).and_then(|m|m.modified()) && modified!=changed {
                    changed=modified;
                    let owned=server.server.clone(); let source=path.clone();
                    match tokio::task::spawn_blocking(move || ServerConfig::load(&source).and_then(|config|owned.reload(config))).await {
                        Ok(Ok(()))=>eprintln!("configuration reloaded"),
                        Ok(Err(error))=>eprintln!("reload rejected: {error}"),
                        Err(_)=>eprintln!("reload preparation interrupted"),
                    }
                }
            }
        }
    };
    log.maintenance(false).await;
    server.shutdown().await;
    log_stop.cancel();
    if tokio::time::timeout(Duration::from_secs(3), &mut logger)
        .await
        .is_err()
    {
        logger.abort();
    }
    result
}
