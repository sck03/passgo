//! Synchronous management does not allocate a proxy runtime or worker pool.
use super::{Command, Result, Role};
use std::io::Read;
#[cfg(feature = "client")]
use std::io::Write;
#[cfg(feature = "client")]
mod profile_session;

pub(super) fn run(command: Command) -> Result<Option<Command>> {
    match command {
        Command::Keygen { out_dir } => super::tools::keygen(&out_dir)?,
        Command::DevCert { out_dir, name } => super::tools::certificate(&out_dir, name)?,
        Command::Check { role, config } => {
            match role {
                #[cfg(feature = "client")]
                Role::Client => {
                    if let Some(owner) = passgo_core::client::Client::check_file(&config)? {
                        // An occupied journal needs just one bounded, read-only IPC exchange.
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?;
                        let confirmed = runtime.block_on(async {
                            tokio::time::timeout(
                                std::time::Duration::from_secs(3),
                                super::request(&owner.endpoint, super::ControlCommand::Snapshot),
                            )
                            .await
                            .is_ok_and(|response| response.is_ok_and(|s| owner.confirmed_by(&s)))
                        });
                        if !confirmed {
                            return Err(
                                "FAKE_IP_STORE_BUSY: active journal owner or profile not confirmed"
                                    .into(),
                            );
                        }
                    }
                }
                Role::Server => {
                    let config = passgo_core::config::ServerConfig::load(&config)?;
                    passgo_core::policy::Policy::new(config.egress)?;
                    let read = |path: &std::path::Path, limit: u64| -> Result<Vec<u8>> {
                        let mut bytes = Vec::new();
                        std::fs::File::open(path)?
                            .take(limit + 1)
                            .read_to_end(&mut bytes)?;
                        if bytes.len() as u64 > limit {
                            return Err("TLS file exceeds limit".into());
                        }
                        Ok(bytes)
                    };
                    passgo_transport::tls::server(
                        &read(&config.certificate, 65536)?,
                        &read(&config.private_key, 16384)?,
                        b"h2",
                    )?;
                }
            }
            println!("configuration validated");
        }
        #[cfg(feature = "client")]
        Command::EditProfile { config, session } => {
            if session {
                profile_session::run(
                    &config,
                    &mut std::io::stdin().lock(),
                    &mut std::io::stdout().lock(),
                )?;
            } else {
                let mut request = Vec::new();
                std::io::stdin().take(65537).read_to_end(&mut request)?;
                std::io::stdout()
                    .write_all(&passgo_core::config::editor::request(&config, &request))?;
            }
        }
        #[cfg(feature = "client")]
        Command::ImportProfile {
            config,
            revision,
            candidate,
        } => {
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
                    serde_json::json!({"error":match error {passgo_core::Error::Config(code)=>code,_=>"PROFILE_IMPORT_FAILED"}})
                }
            };
            println!("{}", serde_json::to_string(&response)?);
        }
        command => return Ok(Some(command)),
    }
    Ok(None)
}
