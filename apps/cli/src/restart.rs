//! Daemon-owned listener restart; UI never kills processes or modifies network state.
use passgo_control::{Command, Response};
use passgo_core::client::Client;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
type Replacement = (PathBuf, Arc<Client>);
pub async fn command(
    client: Arc<Client>,
    command: Command,
    tx: tokio::sync::mpsc::Sender<Replacement>,
    pending: Arc<AtomicBool>,
) -> Response {
    if matches!(command, Command::RestartFile { .. }) {
        // Once admitted, IPC cancellation must not strand the daemon in a pending/stopped state.
        tokio::spawn(execute(client, command, tx, pending))
            .await
            .unwrap_or_else(|_| Response::error("RESTART_FAILED"))
    } else {
        execute(client, command, tx, pending).await
    }
}
async fn execute(
    client: Arc<Client>,
    command: Command,
    tx: tokio::sync::mpsc::Sender<Replacement>,
    pending: Arc<AtomicBool>,
) -> Response {
    if pending.load(Ordering::Acquire)
        && !matches!(
            command,
            Command::Health | Command::Snapshot | Command::Watch { .. }
        )
    {
        return Response::error("RESTART_PENDING");
    }
    let Command::RestartFile {
        expected_instance,
        expected_generation,
        path,
    } = command
    else {
        return client.command(command).await;
    };
    let state = client.snapshot();
    if state.instance != expected_instance {
        return Response::error("INSTANCE_CONFLICT");
    }
    if state.generation != expected_generation {
        return Response::error("CONFLICT");
    }
    if passgo_socket::managed() || client.config().tun.is_some() {
        return Response::error("RESTART_VIA_NETWORK_OWNER");
    }
    if pending.swap(true, Ordering::AcqRel) {
        return Response::error("RESTART_PENDING");
    }
    let result = prepare(&client, PathBuf::from(path)).await;
    let (path, next) = match result {
        Ok(value) => value,
        Err(code) => {
            pending.store(false, Ordering::Release);
            return Response::error(code);
        }
    };
    let stopped = client
        .command(Command::Stop {
            expected_instance,
            expected_generation,
        })
        .await;
    if stopped.error.is_some() {
        pending.store(false, Ordering::Release);
        return stopped;
    }
    // A lost response is reconciled by reading the daemon instance, never by replay.
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let _ = tx.send((path, next)).await;
    });
    let mut snapshot = client.snapshot();
    snapshot.status = "正在重启，等待新实例确认".into();
    snapshot.reason = "RESTART_REQUESTED".into();
    Response::ok(snapshot)
}
async fn prepare(client: &Arc<Client>, path: PathBuf) -> Result<Replacement, &'static str> {
    let old = client.config();
    let previous = client.clone();
    tokio::task::spawn_blocking(move || {
        let path = path.canonicalize().map_err(|_| "INVALID_CONFIG_FILE")?;
        let next = previous
            .replacement_from_file(&path)
            .map_err(|_| "INVALID_OR_OWNED_CONFIG")?;
        let config = next.config();
        if config.tun.is_some() {
            return Err("RESTART_VIA_NETWORK_OWNER");
        }
        if config.control != old.control {
            return Err("CONTROL_ENDPOINT_RESTART_UNSUPPORTED");
        }
        Ok((path, next))
    })
    .await
    .map_err(|_| "RESTART_FAILED")?
}
