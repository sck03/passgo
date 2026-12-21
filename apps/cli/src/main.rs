mod daemon;
#[cfg(feature = "client")]
mod explain;
#[cfg(feature = "client")]
mod health;
#[cfg(feature = "client")]
mod openwrt;
#[cfg(feature = "client")]
mod profile;
#[cfg(feature = "client")]
mod restart;
#[cfg(feature = "client")]
mod router;
mod rules;
#[cfg(target_os = "linux")]
mod server_admin;
#[cfg(feature = "client")]
mod soak;
#[cfg(feature = "client")]
mod system_proxy;
mod tools;
use clap::{Parser, Subcommand, ValueEnum};
#[cfg(feature = "client")]
use passgo_control::{Command as ControlCommand, Request, Strategy, VERSION, ipc};
use std::{path::PathBuf, process::ExitCode};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[cfg(feature = "client")]
const STRATEGY_HELP: &str = "Selector (pin a member, alias: manual), Fallback (configured order), URLTest (lowest latency to [url_test].url), or Auto (observed traffic).";
const BUILD_LABEL: &str = match option_env!("PASSGO_LABEL") {
    Some(label) => label,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

#[derive(Parser)]
#[command(version = BUILD_LABEL, about = "PassGo shared Rust proxy core")]
struct Args {
    #[command(subcommand)]
    command: Command,
}
#[derive(Clone, Copy, ValueEnum)]
enum Role {
    #[cfg(feature = "client")]
    Client,
    Server,
}
#[derive(Subcommand)]
enum Command {
    /// Manage the owned Linux VPS service; no action opens the numeric menu.
    #[cfg(target_os = "linux")]
    ServerAdmin {
        #[command(subcommand)]
        action: Option<server_admin::Action>,
    },
    /// Restore an abandoned per-user system-proxy lease without enabling it.
    #[cfg(feature = "client")]
    ProxyRecover,
    /// Read-only OpenWrt host monitoring and LuCI status adaptation.
    #[cfg(feature = "client")]
    Openwrt {
        #[command(subcommand)]
        action: openwrt::Action,
    },
    #[command(hide = true)]
    #[cfg(feature = "client")]
    ProxyOwner { port: u16 },
    /// Explain an offline routing/DNS decision without resolving or connecting.
    #[cfg(feature = "client")]
    Explain {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long)]
        host: String,
        #[arg(long, default_value_t = 443)]
        port: u16,
        #[arg(long, value_parser = ["tcp", "udp"], default_value = "tcp")]
        network: String,
        /// Evaluate DNS instead; A, AAAA, CNAME, MX, TXT, SRV, PTR, NS, SOA, SVCB or HTTPS.
        #[arg(long)]
        dns_type: Option<String>,
    },
    /// Sustained mixed TCP/UDP echo validation using one client, runtime and budget.
    #[cfg(feature = "client")]
    Soak {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        tcp_target: String,
        #[arg(long)]
        udp_target: String,
        #[arg(long, default_value_t = 86400)]
        seconds: u64,
        #[arg(long, default_value_t = 65536)]
        bytes: usize,
        #[arg(long)]
        output: PathBuf,
    },
    /// Validate OpenWrt UCI data and render bounded, owned nftables rules. No OS changes.
    #[cfg(feature = "client")]
    RouterPlan {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        settings: PathBuf,
        #[arg(long)]
        owner: String,
    },
    /// Emit validated, non-secret settings for an explicitly enabled host supervisor.
    #[cfg(feature = "client")]
    NetworkPlan {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long, value_enum, hide = true)]
        gateway_dns: Option<router::GatewayDns>,
    },
    /// Stage an HTTPS subscription in a NEW local YAML/TOML file. Read the URL from stdin.
    #[cfg(feature = "client")]
    FetchProfile {
        #[arg(long)]
        output: PathBuf,
    },
    /// Download and stage a full HTTPS profile for explicit import confirmation. URL on stdin.
    #[cfg(feature = "client")]
    FetchProfileImport {
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Read/edit a local profile through the versioned, bounded editor API on stdin.
    #[cfg(feature = "client")]
    EditProfile {
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Preview a complete profile from stdin, or commit its exact digest and revision.
    #[cfg(feature = "client")]
    ImportProfile {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long, requires = "candidate")]
        revision: Option<String>,
        #[arg(long, requires = "revision")]
        candidate: Option<String>,
    },
    Rules {
        #[command(subcommand)]
        action: rules::Rules,
    },
    /// Run the independent background core; Ctrl+C cleanly closes its listeners.
    #[cfg(feature = "client")]
    Client {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long)]
        reload: bool,
        #[arg(long, value_enum, hide = true)]
        gateway_dns: Option<router::GatewayDns>,
    },
    Server {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long)]
        reload: bool,
    },
    /// Validate configuration, TLS and credentials without connecting.
    Check {
        #[arg(value_enum)]
        role: Role,
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Create a random device credential and its server-side verifier.
    Keygen {
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Create a local test certificate; clients must explicitly trust its public certificate.
    DevCert {
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long, default_value = "localhost")]
        name: Vec<String>,
    },
    #[cfg(feature = "client")]
    Control {
        #[arg(long)]
        endpoint: String,
        /// Use the exact instance and generation displayed by a management frontend.
        #[arg(long, requires = "expected_generation")]
        expected_instance: Option<String>,
        #[arg(long, requires = "expected_instance")]
        expected_generation: Option<u64>,
        #[command(subcommand)]
        action: Control,
    },
    /// Echo benchmark. The explicitly selected target must run a TCP/UDP echo service.
    #[cfg(feature = "client")]
    Bench {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(long)]
        target: String,
        #[arg(long, default_value = "anchor")]
        protocol: String,
        #[arg(long, default_value = "h2")]
        carrier: String,
        #[arg(long, default_value_t = 1048576)]
        bytes: usize,
        #[arg(long, default_value_t = 1)]
        parallel: usize,
        #[arg(long)]
        udp: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}
#[cfg(feature = "client")]
#[derive(Subcommand)]
enum Control {
    /// Fail if the daemon is stopped or unreachable, without creating a full snapshot.
    Health,
    /// Keep one local monitor process; exit on failed health or a changed daemon instance.
    Monitor,
    /// Enable or restore the daemon-owned Windows system HTTP/HTTPS proxy.
    SystemProxy {
        enabled: bool,
    },
    /// Default route for new requests; explicit rules retain priority.
    Mode {
        mode: String,
    },
    /// Measure one node and protocol through the configured URLTest endpoint.
    TestNode {
        name: String,
        protocol: String,
    },
    UpdateRules,
    /// Refresh only subscribed nodes, preserving local policy and credentials.
    UpdateSubscription,
    /// Release reconstructible caches without stopping active flows.
    ReleaseMemory,
    Routing {
        profile: String,
    },
    Status,
    Start,
    Stop,
    Watch,
    /// Invalidate observations and pending opens after an actual network change.
    NetworkChanged,
    /// Enable/disable opt-in bulk backoff from transport write backpressure.
    Adaptive {
        #[arg(action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Cancel one live flow without stopping the shared core.
    CloseFlow {
        flow_id: u64,
    },
    Family {
        family: String,
    },
    SelectGroup {
        group: String,
        member: String,
    },
    SelectNode {
        name: String,
        #[arg(long, default_value = "Selector", help = STRATEGY_HELP)]
        strategy: Strategy,
    },
    /// Set the shared upload ceiling in encoded bytes per second.
    Limit {
        bytes_per_second: u64,
    },
    Select {
        protocol: String,
        #[arg(long, default_value = "Selector", help = STRATEGY_HELP)]
        strategy: Strategy,
    },
    Apply {
        config: PathBuf,
    },
    /// Restart an unmanaged daemon using a validated new configuration; rollback on failure.
    Restart {
        config: PathBuf,
    },
}
fn main() -> ExitCode {
    let args = Args::parse();
    #[cfg(feature = "client")]
    let lightweight = matches!(
        &args.command,
        Command::Openwrt { .. }
            | Command::Control {
                action: Control::Health | Control::Monitor,
                ..
            }
    );
    #[cfg(not(feature = "client"))]
    let lightweight = false;
    let mut builder = if lightweight {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    let runtime = match builder.enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("runtime startup failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("passgo: {e}");
            ExitCode::FAILURE
        }
    }
}
async fn run(args: Args) -> Result<()> {
    passgo_socket::configure_from_env()?;
    match args.command {
        #[cfg(feature = "client")]
        Command::ProxyRecover => Ok(passgo_system_proxy::run_owner(0)?),
        #[cfg(feature = "client")]
        Command::ProxyOwner { port } => Ok(passgo_system_proxy::run_owner(port)?),
        #[cfg(feature = "client")]
        Command::Explain {
            config,
            host,
            port,
            network,
            dns_type,
        } => explain::run(&config, host, port, &network, dns_type),
        #[cfg(feature = "client")]
        Command::Soak {
            config,
            tcp_target,
            udp_target,
            seconds,
            bytes,
            output,
        } => soak::run(config, tcp_target, udp_target, seconds, bytes, output).await,
        #[cfg(feature = "client")]
        Command::Openwrt { action } => openwrt::run(action).await,
        #[cfg(feature = "client")]
        Command::RouterPlan {
            network,
            settings,
            owner,
        } => router::run(&network, &settings, &owner),
        #[cfg(feature = "client")]
        Command::NetworkPlan {
            config,
            gateway_dns,
        } => {
            let config = passgo_core::config::ClientConfig::load(&config)?;
            config.validate_runtime(true)?;
            let tun = config.tun.as_ref().ok_or("TUN configuration required")?;
            let ipv6 = tun
                .ipv6
                .ok_or("managed capture requires IPv6 configuration")?;
            let intercept = gateway_dns.is_none_or(router::GatewayDns::intercept);
            if intercept && (!tun.dns_hijack || config.dns.is_none()) {
                return Err(
                    "managed capture requires DNS interception and usable dual-stack peers".into(),
                );
            }
            let (peer4, peer6) = tun.dns_peers()?;
            println!(
                "{}",
                serde_json::json!({"version":1, "name":tun.name, "mtu":tun.mtu,
                "ipv4":tun.ipv4.to_string(), "ipv6":ipv6.to_string(),
                "dns4":peer4.to_string(), "dns6":peer6.to_string(), "control":config.control,"tun_dns_hijack":intercept,
                "nodes":config.nodes.iter().map(|node|node.host.clone()).collect::<Vec<_>>(),
                "bootstrap_resolvers":config.nodes.iter().map(|node|node.bootstrap_resolver.map(|p|p.ip().to_string())).collect::<Vec<_>>(),
                "direct_resolver":config.dns.as_ref().map(|dns|dns.direct_resolver.ip().to_string())})
            );
            Ok(())
        }
        #[cfg(feature = "client")]
        Command::FetchProfile { output } => profile::fetch(&output).await,
        #[cfg(feature = "client")]
        Command::FetchProfileImport { config } => profile::fetch_import(&config).await,
        #[cfg(feature = "client")]
        Command::EditProfile { config } => {
            use std::io::{Read, Write};
            let mut request = Vec::new();
            std::io::stdin().take(65537).read_to_end(&mut request)?;
            let response = passgo_core::config::editor::request(&config, &request);
            std::io::stdout().write_all(&response)?;
            Ok(())
        }
        #[cfg(feature = "client")]
        Command::ImportProfile {
            config,
            revision,
            candidate,
        } => {
            use std::io::Read;
            let mut bytes = Vec::new();
            std::io::stdin().take(1048577).read_to_end(&mut bytes)?;
            let result = match (revision, candidate) {
                (Some(revision), Some(candidate)) => {
                    passgo_core::config::import::commit(&config, &bytes, &revision, &candidate)
                }
                _ => passgo_core::config::import::preview(&config, &bytes),
            };
            let response = match result {
                Ok(value) => value,
                Err(error) => {
                    serde_json::json!({"error": match error {passgo_core::Error::Config(code)=>code,_=>"PROFILE_IMPORT_FAILED"}})
                }
            };
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        Command::Rules { action } => rules::run(action).await,
        #[cfg(target_os = "linux")]
        Command::ServerAdmin { action } => server_admin::run(action).await,
        #[cfg(feature = "client")]
        Command::Client {
            config,
            reload,
            gateway_dns,
        } => daemon::client(config, reload, gateway_dns).await,
        Command::Server { config, reload } => daemon::server(config, reload).await,
        Command::Check { role, config } => {
            match role {
                #[cfg(feature = "client")]
                Role::Client => {
                    passgo_core::client::Client::new(passgo_core::config::ClientConfig::load(
                        &config,
                    )?)?;
                }
                Role::Server => {
                    let c = passgo_core::config::ServerConfig::load(&config)?;
                    passgo_core::policy::Policy::new(c.egress)?;
                    passgo_transport::tls::server(
                        &std::fs::read(c.certificate)?,
                        &std::fs::read(c.private_key)?,
                        b"h2",
                    )?;
                }
            }
            println!("configuration validated");
            Ok(())
        }
        Command::Keygen { out_dir } => tools::keygen(&out_dir),
        Command::DevCert { out_dir, name } => tools::certificate(&out_dir, name),
        #[cfg(feature = "client")]
        Command::Control {
            endpoint,
            action,
            expected_instance,
            expected_generation,
        } => control(&endpoint, action, expected_instance, expected_generation).await,
        #[cfg(feature = "client")]
        Command::Bench {
            config,
            target,
            protocol,
            carrier,
            bytes,
            parallel,
            udp,
            output,
        } => {
            tools::bench(tools::Bench {
                config,
                target,
                protocol,
                carrier,
                bytes,
                parallel,
                udp,
                output,
            })
            .await
        }
    }
}
#[cfg(feature = "client")]
async fn request(endpoint: &str, command: ControlCommand) -> Result<passgo_control::Snapshot> {
    let response = ipc::request(
        endpoint,
        Request {
            version: VERSION,
            command,
        },
    )
    .await?;
    response.snapshot.ok_or_else(|| {
        response
            .error
            .unwrap_or_else(|| "missing snapshot".into())
            .into()
    })
}
#[cfg(feature = "client")]
async fn control(
    endpoint: &str,
    action: Control,
    expected_instance: Option<String>,
    expected_generation: Option<u64>,
) -> Result<()> {
    match action {
        Control::Health | Control::Monitor => {
            return health::monitor(endpoint, matches!(action, Control::Monitor)).await;
        }
        Control::Status | Control::Watch => {
            let mut snapshot = request(endpoint, ControlCommand::Snapshot).await?;
            if matches!(action, Control::Status) {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
                return Ok(());
            }
            loop {
                println!("{}", serde_json::to_string(&snapshot)?);
                let watch = ControlCommand::Watch {
                    after_instance: snapshot.instance,
                    after_sequence: snapshot.sequence,
                };
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => return Ok(()),
                    result = request(endpoint, watch) => snapshot = result?,
                }
            }
        }
        _ => {}
    }
    let (expected_instance, expected_generation) = match (expected_instance, expected_generation) {
        (Some(instance), Some(generation)) => (instance, generation),
        (instance, generation) => {
            let health = ipc::request(
                endpoint,
                Request {
                    version: VERSION,
                    command: ControlCommand::Health,
                },
            )
            .await?
            .health
            .ok_or("missing health")?;
            (
                instance.unwrap_or(health.instance),
                generation.unwrap_or(health.generation),
            )
        }
    };
    let command = match action {
        Control::Health | Control::Monitor | Control::Status | Control::Watch => {
            unreachable!("read-only commands handled above")
        }
        Control::SelectGroup { group, member } => ControlCommand::SelectGroup {
            expected_instance,
            expected_generation,
            group,
            member,
        },
        Control::Mode { mode } => ControlCommand::OutboundMode {
            expected_instance,
            expected_generation,
            mode,
        },
        Control::TestNode { name, protocol } => {
            let response = ipc::request(
                endpoint,
                Request {
                    version: VERSION,
                    command: ControlCommand::TestNode {
                        expected_instance,
                        expected_generation,
                        name,
                        protocol,
                    },
                },
            )
            .await?;
            if response.probe.is_none() || response.snapshot.is_none() {
                return Err(response
                    .error
                    .unwrap_or_else(|| "missing scoped measurement".into())
                    .into());
            }
            println!("{}", serde_json::to_string_pretty(&response)?);
            return Ok(());
        }
        Control::Adaptive { enabled } => ControlCommand::AdaptiveUpload {
            expected_instance,
            expected_generation,
            enabled,
        },
        Control::CloseFlow { flow_id } => ControlCommand::CloseFlow {
            expected_instance,
            expected_generation,
            flow_id,
        },
        Control::NetworkChanged => ControlCommand::NetworkChanged {
            expected_instance,
            expected_generation,
        },
        Control::Family { family } => ControlCommand::Family {
            expected_instance,
            expected_generation,
            family,
        },
        Control::SelectNode { name, strategy } => ControlCommand::SelectNode {
            expected_instance,
            expected_generation,
            name,
            strategy: strategy.key().into(),
        },
        Control::Limit { bytes_per_second } => ControlCommand::UploadLimit {
            expected_instance,
            expected_generation,
            bytes_per_second,
        },
        Control::UpdateRules => ControlCommand::UpdateRules {
            expected_instance,
            expected_generation,
        },
        Control::ReleaseMemory => ControlCommand::ReleaseMemory {
            expected_instance,
            expected_generation,
        },
        Control::UpdateSubscription => ControlCommand::UpdateSubscription {
            expected_instance,
            expected_generation,
        },
        Control::Routing { profile } => ControlCommand::Routing {
            expected_instance,
            expected_generation,
            profile,
        },
        Control::Start => ControlCommand::Start {
            expected_instance,
            expected_generation,
        },
        Control::SystemProxy { enabled } => ControlCommand::SystemProxy {
            expected_instance,
            expected_generation,
            enabled,
        },
        Control::Stop => ControlCommand::Stop {
            expected_instance,
            expected_generation,
        },
        Control::Select { protocol, strategy } => ControlCommand::Select {
            expected_instance,
            expected_generation,
            protocol,
            strategy: strategy.key().into(),
        },
        Control::Restart { config } => ControlCommand::RestartFile {
            expected_instance,
            expected_generation,
            path: config.canonicalize()?.to_string_lossy().into_owned(),
        },
        Control::Apply { config } => ControlCommand::ApplyFile {
            expected_instance,
            expected_generation,
            path: config.canonicalize()?.to_string_lossy().into_owned(),
        },
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&request(endpoint, command).await?)?
    );
    Ok(())
}

#[cfg(all(test, feature = "client"))]
mod tests {
    use super::*;
    #[test]
    fn both_select_commands_accept_group_labels_and_legacy_keys() {
        for (action, member) in [("select", "anchor"), ("select-node", "Primary")] {
            let base = ["passgo", "control", "--endpoint", "fixture", action, member];
            for (arg, expected) in [
                (None, Strategy::Manual),
                (Some("manual"), Strategy::Manual),
                (Some("Selector"), Strategy::Manual),
                (Some("Fallback"), Strategy::Fallback),
                (Some("URLTest"), Strategy::UrlTest),
                (Some("url-test"), Strategy::UrlTest),
                (Some("Auto"), Strategy::Auto),
            ] {
                let args = base
                    .into_iter()
                    .chain(arg.into_iter().flat_map(|s| ["--strategy", s]));
                let Command::Control {
                    action: Control::Select { strategy, .. } | Control::SelectNode { strategy, .. },
                    ..
                } = Args::try_parse_from(args).expect("group selection").command
                else {
                    panic!("wrong action")
                };
                assert_eq!(strategy, expected);
            }
            assert!(
                Args::try_parse_from(base.into_iter().chain(["--strategy", "unknown"])).is_err()
            );
        }
    }

    #[test]
    fn adaptive_control_accepts_explicit_true_and_false() {
        for (text, expected) in [("true", true), ("false", false)] {
            let args = Args::try_parse_from([
                "passgo",
                "control",
                "--endpoint",
                "fixture",
                "adaptive",
                text,
            ])
            .expect("explicit boolean");
            assert!(
                matches!(args.command,Command::Control {action:Control::Adaptive {enabled},..} if enabled==expected)
            );
        }
        assert!(
            Args::try_parse_from([
                "passgo",
                "control",
                "--endpoint",
                "fixture",
                "adaptive",
                "invalid"
            ])
            .is_err()
        );
    }
}
