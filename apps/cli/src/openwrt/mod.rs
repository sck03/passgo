//! OpenWrt host adaptation. Only reads owned state; procd/supervisor own recovery.
mod configuration;
pub(crate) mod interfaces;
mod kernel;
mod network;
mod read_cache;
mod status;
use clap::Subcommand;
use std::{path::PathBuf, time::Duration};
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
#[derive(Subcommand)]
pub(super) enum Action {
    /// Compose the existing core snapshot and bounded gateway status in one process.
    Status,
    /// Poll health without serializing flow, event or path details.
    Summary,
    /// Read display metadata without preparing routing datasets or checking startup.
    Configuration,
    /// Bounded LAN network and device choices for the gateway editor.
    Interfaces,
    /// Check the active selectors against netifd and the recorded link identities.
    CheckInterfaces {
        #[arg(long, hide = true, default_value = "/var/run/passgo-owned")]
        state: PathBuf,
    },
    /// Serve bounded configuration reads with a content-revision cache.
    Profile,
    /// Read saved configuration and credential readiness without starting networking.
    Preflight,
    /// Merge private node credentials from bounded JSON on stdin.
    SaveCredentials,
    /// Compare the saved profile to the running daemon, only on explicit request.
    FileStatus,
    /// Monitor core health and owned networking without starting another proxy runtime.
    Monitor {
        #[arg(long, hide = true, default_value = "/var/run/passgo-owned")]
        state: PathBuf,
        #[arg(long, hide = true, default_value = "/usr/libexec/passgo-network")]
        collector: PathBuf,
        #[arg(long, hide = true, default_value = "/usr/bin/passgo")]
        core: PathBuf,
        #[arg(long, hide = true, default_value = "/var/run/passgo/control.sock")]
        endpoint: String,
    },
    /// Verify the exact owned IPv4/IPv6 policy rules without changing networking.
    Policy,
    /// Read-only check of the active gateway, using the monitor's exact verifier.
    Verify {
        #[arg(long, hide = true, default_value = "/var/run/passgo-owned")]
        state: PathBuf,
        #[arg(long, hide = true, default_value = "/usr/libexec/passgo-network")]
        collector: PathBuf,
    },
    /// Compile the trusted install input into a bounded expected kernel record.
    Specification {
        #[arg(long, hide = true, default_value = "/var/run/passgo-owned")]
        state: PathBuf,
        #[arg(long, hide = true, default_value = "/usr/libexec/passgo-nft-trace.so")]
        compiler_library: PathBuf,
    },
}
pub(super) async fn run(action: Action) -> super::Result<()> {
    let state = PathBuf::from("/var/run/passgo-owned");
    let endpoint = "/var/run/passgo/control.sock";
    match action {
        Action::Preflight => configuration::print(),
        Action::Configuration => configuration::info(),
        Action::Interfaces => interfaces::print().await,
        Action::CheckInterfaces { state } => interfaces::check(&state).await,
        Action::Profile => read_cache::print(),
        Action::SaveCredentials => configuration::save(),
        Action::Status | Action::Summary => {
            status::print(endpoint, &state, matches!(action, Action::Summary)).await
        }
        Action::FileStatus => status::file_check(endpoint).await,
        Action::Policy => network::policy().await,
        Action::Verify { state, collector } => {
            let mut network = network::Network::load(&state, "/sys/class/net".as_ref())?;
            network.collector(collector);
            tokio::time::timeout(CHECK_TIMEOUT, network.check()).await?
        }
        Action::Monitor {
            state,
            collector,
            core,
            endpoint,
        } => {
            let mut network = network::Network::load(&state, "/sys/class/net".as_ref())?;
            network.collector(collector);
            tokio::time::timeout(CHECK_TIMEOUT, network.connect()).await??;
            let mut instance = None;
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {_ = tick.tick()=>{},event=network.changed()=>{event?;}}
                let result = tokio::time::timeout(CHECK_TIMEOUT, async {
                    tokio::try_join!(
                        super::health::check_owned(&endpoint, &state, &core, &mut instance),
                        network.check()
                    )?;
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
                })
                .await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        network.record_failure(&error.to_string());
                        return Err(error);
                    }
                    Err(_) => {
                        network.record_failure("OWNERSHIP_CHECK_TIMEOUT");
                        return Err("OpenWrt ownership check timed out".into());
                    }
                }
            }
        }
        Action::Specification {
            state,
            compiler_library,
        } => {
            tokio::time::timeout(
                Duration::from_secs(10),
                kernel::prepare(&state, &compiler_library),
            )
            .await?
        }
    }
}
pub(super) fn read(path: &std::path::Path, limit: u64) -> super::Result<String> {
    use std::io::Read;
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err("non-regular OpenWrt state".into());
    }
    let mut bytes = Vec::new();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err("non-regular OpenWrt state".into());
    }
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("OpenWrt state exceeds limit".into());
    }
    Ok(String::from_utf8(bytes)?)
}
