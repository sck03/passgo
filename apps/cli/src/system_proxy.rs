//! Daemon owns the helper pipe; GUI exit cannot restore or terminate its proxy.
use passgo_control::{Command, Response};
use passgo_core::client::Client;
use std::{sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, sync::Mutex};
struct Owner {
    child: tokio::process::Child,
    pipe: Option<tokio::process::ChildStdin>,
}
async fn retire(owner: &mut Option<Owner>) -> bool {
    if let Some(active) = owner.as_mut() {
        active.pipe.take();
        match tokio::time::timeout(Duration::from_secs(5), active.child.wait()).await {
            Ok(Ok(status)) if status.success() => {
                *owner = None;
                return true;
            }
            Ok(Ok(_)) => {}
            _ => return false,
        }
    } else if !passgo_system_proxy::recovery_pending() {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = tokio::process::Command::new(exe);
    command
        .arg("proxy-recover")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let Ok(child) = command.spawn() else {
        return false;
    };
    *owner = Some(Owner { child, pipe: None });
    let Some(active) = owner.as_mut() else {
        return false;
    };
    if matches!(tokio::time::timeout(Duration::from_secs(5), active.child.wait()).await,
        Ok(Ok(status)) if status.success())
    {
        *owner = None;
        return true;
    }
    false
}
#[derive(Default)]
pub struct Manager {
    owner: Mutex<Option<Owner>>,
}
impl Manager {
    pub fn annotate(&self, response: &mut Response) {
        if !cfg!(windows) {
            return;
        }
        if let Some(snapshot) = &mut response.snapshot {
            snapshot.system_proxy = self.owner.try_lock().ok().and_then(|mut owner| {
                if let Some(active) = owner.as_mut() {
                    match active.child.try_wait() {
                        Ok(Some(status)) if status.success() => *owner = None,
                        Ok(None) => {}
                        _ => return None,
                    }
                }
                if owner.is_none() && passgo_system_proxy::recovery_pending() {
                    None
                } else {
                    owner
                        .as_ref()
                        .map_or(Some(false), |o| o.pipe.as_ref().map(|_| true))
                }
            });
        }
    }
    pub async fn stop(&self) -> bool {
        let mut owner = self.owner.lock().await;
        // Stopping an unrelated daemon must not claim a stale per-user journal.
        if owner.is_none() {
            return true;
        }
        retire(&mut owner).await
    }
    pub async fn command(&self, client: Arc<Client>, command: &Command) -> Option<Response> {
        let Command::SystemProxy {
            expected_instance,
            expected_generation,
            enabled,
        } = command
        else {
            return None;
        };
        let execute = async {
            if !cfg!(windows) {
                return Response::error("SYSTEM_PROXY_UNSUPPORTED");
            }
            let mut owner = self.owner.lock().await;
            let state = client.snapshot();
            if &state.instance != expected_instance {
                return Response::error("INSTANCE_CONFLICT");
            }
            if state.generation != *expected_generation {
                return Response::error("CONFLICT");
            }
            if *enabled && (!state.running || state.egress_managed || state.tun_configured) {
                return Response::error("SYSTEM_PROXY_REQUIRES_LOCAL_INGRESS");
            }
            if *enabled {
                if owner
                    .as_mut()
                    .is_some_and(|o| o.pipe.is_some() && matches!(o.child.try_wait(), Ok(None)))
                {
                    return Response::ok(state);
                }
                if !retire(&mut owner).await {
                    return Response::error("SYSTEM_PROXY_RESTORE_UNCONFIRMED");
                }
                let config = client.config();
                let Some(address) = config
                    .listen
                    .iter()
                    .find(|a| a.ip() == std::net::Ipv4Addr::LOCALHOST && a.port() != 0)
                else {
                    return Response::error("SYSTEM_PROXY_REQUIRES_FIXED_LOOPBACK");
                };
                let Ok(exe) = std::env::current_exe() else {
                    return Response::error("SYSTEM_PROXY_FAILED");
                };
                let mut process = tokio::process::Command::new(exe);
                process
                    .arg("proxy-owner")
                    .arg(address.port().to_string())
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null());
                #[cfg(windows)]
                process.creation_flags(0x08000000);
                let Ok(mut child) = process.spawn() else {
                    return Response::error("SYSTEM_PROXY_FAILED");
                };
                let pipe = child.stdin.take();
                let Some(mut output) = child.stdout.take() else {
                    return Response::error("SYSTEM_PROXY_FAILED");
                };
                let mut ready = [0; 6];
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(8), output.read_exact(&mut ready))
                        .await,
                    Ok(Ok(_))
                ) || ready != *b"READY\n"
                {
                    drop(pipe);
                    // Retain the process until its recovery is confirmed. A timeout
                    // is not evidence that the helper made no operating-system change.
                    *owner = Some(Owner { child, pipe: None });
                    return Response::error("SYSTEM_PROXY_FAILED");
                }
                *owner = Some(Owner { child, pipe });
            } else if !retire(&mut owner).await {
                return Response::error("SYSTEM_PROXY_RESTORE_UNCONFIRMED");
            }
            drop(owner);
            let response = client
                .confirm_platform_change(expected_instance, *expected_generation)
                .await;
            if response.error.is_some() {
                self.stop().await;
            }
            response
        };
        Some(execute.await)
    }
}
