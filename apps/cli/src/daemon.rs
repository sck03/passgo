#[cfg(feature = "client")]
mod client_runtime;
#[cfg(feature = "client")]
pub use client_runtime::client;
#[cfg(test)]
use passgo_core::config::ServerConfig;
pub(crate) mod event_log;
mod server_runtime;
#[cfg(any(target_os = "linux", test))]
pub(crate) use server_runtime::SERVER_STARTUP_HINTS;
pub use server_runtime::server;
#[derive(Debug)]
pub(crate) struct TaskFailure {
    pub stage: &'static str,
    pub cause: Box<dyn std::error::Error + Send + Sync>,
}
impl std::fmt::Display for TaskFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "daemon task failed: {} {}",
            self.stage,
            crate::log_store::lifecycle_detail(self.cause.as_ref())
        )
    }
}
impl std::error::Error for TaskFailure {}
#[cfg(feature = "client")]
fn task_failure(
    stage: &'static str,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(TaskFailure {
        stage,
        cause: error.into(),
    })
}
#[cfg(test)]
use server_runtime::start_server;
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
        let directory = crate::scratch::Scratch::new();
        crate::tools::certificate(directory.path(), vec!["localhost".into()]).expect("certificate");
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
                protocol_ports: Default::default(),
                resources: Default::default(),
                udp_idle_secs: 120,
                listen: vec![address],
                certificate: directory.path().join("server.pem"),
                private_key: directory.path().join("server-key.pem"),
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
            assert!(error.to_string().starts_with(SERVER_STARTUP_HINTS[0]));
            assert!(error.to_string().contains("kind=AddrInUse"));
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
