use super::super::Result;
use passgo_control::{Command, Request, VERSION, ipc};
use serde_json::json;
use std::{path::Path, time::Duration};
fn remaining(deadline: &str, boot: &str, uptime: &str) -> Result<u64> {
    let fields: Vec<_> = deadline.split_whitespace().collect();
    if fields.len() != 2 || fields[0] != boot.trim() || fields[1].len() > 10 {
        return Err("invalid confirmation deadline".into());
    }
    let deadline: u64 = fields[1].parse()?;
    let now: u64 = uptime
        .split_whitespace()
        .next()
        .ok_or("missing monotonic time")?
        .split('.')
        .next()
        .ok_or("missing monotonic seconds")?
        .parse()?;
    let left = deadline.saturating_sub(now);
    if left > 90 {
        return Err("confirmation deadline out of range".into());
    }
    Ok(left)
}
fn file_state(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}

fn confirmation(
    phase: &str,
    marker: Option<bool>,
    deadline: impl FnOnce() -> Result<u64>,
) -> (&'static str, Option<u64>) {
    match (phase, marker) {
        ("active", Some(true)) => ("confirmed", Some(0)),
        ("active", Some(false)) => match deadline() {
            Ok(0) => ("expired", Some(0)),
            Ok(left) => ("pending", Some(left)),
            Err(_) => ("pending_unknown", None),
        },
        ("uninitialized" | "stopped" | "blocked", _) => ("none", Some(0)),
        _ => ("unknown", None),
    }
}
async fn read_core(endpoint: &str, command: Command) -> Option<passgo_control::Response> {
    tokio::time::timeout(
        Duration::from_secs(3),
        ipc::request(
            endpoint,
            Request {
                version: VERSION,
                command,
            },
        ),
    )
    .await
    .ok()
    .and_then(std::result::Result::ok)
    .filter(|r| r.error.is_none())
}
pub(super) async fn file_check(endpoint: &str) -> Result<()> {
    let health = read_core(endpoint, Command::VerifySavedConfig)
        .await
        .and_then(|r| r.health);
    let state = Path::new("/var/run/passgo-owned");
    let counters = match super::network::Network::load(state, Path::new("/sys/class/net")) {
        Ok(mut network) => network.direct_stats().await,
        Err(_) => None,
    };
    println!("{}", json!({"file_check":health,"kernel_direct":counters}));
    Ok(())
}
fn activation(state: &Path) -> Option<String> {
    let id = super::read(&state.join("activation"), 33).ok()?;
    let id = id.trim_end();
    (id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then(|| id.to_owned())
}
pub(super) async fn collect(endpoint: &str, state: &Path, summary: bool) -> serde_json::Value {
    let before = activation(state);
    let core = if summary {
        json!(
            read_core(endpoint, Command::Health)
                .await
                .and_then(|r| r.health)
        )
    } else {
        json!(
            read_core(endpoint, Command::Snapshot)
                .await
                .and_then(|r| r.snapshot)
        )
    };
    let phase = super::read(&state.join("phase"), 32).unwrap_or_default();
    let activating = file_state(Path::new("/etc/passgo/activation.pending"));
    let restoring = file_state(Path::new("/etc/passgo/restore.pending"));
    let preparing = file_state(&state.join("preparing"));
    let waiting = preparing == Some(true)
        && super::read(&state.join("preparing"), 16).is_ok_and(|marker| marker.trim() == "ingress");
    let fail_closed = phase.trim() == "blocked";
    let phase = match phase.trim() {
        _ if restoring == Some(true) => "recovering",
        _ if restoring.is_none() || preparing.is_none() || activating.is_none() => "unknown",
        phase if preparing == Some(true) && phase != "starting" => "preparing",
        phase if activating == Some(true) && !matches!(phase, "active" | "starting") => {
            "recovering"
        }
        "" if core.is_null()
            && file_state(Path::new(endpoint)) == Some(false)
            && ["phase", "owner", "child", "activation", "confirmed"]
                .iter()
                .all(|name| file_state(&state.join(name)) == Some(false)) =>
        {
            "uninitialized"
        }
        "active" => "active",
        "blocked" => "blocked",
        "starting" => "starting",
        "stopped" => "stopped",
        _ => "unknown",
    };
    let (confirmation, pending) = confirmation(phase, file_state(&state.join("confirmed")), || {
        remaining(
            &super::read(&state.join("deadline"), 128)?,
            &super::read(Path::new("/proc/sys/kernel/random/boot_id"), 128)?,
            &super::read(Path::new("/proc/uptime"), 128)?,
        )
    });
    let activation =
        before.filter(|id| phase == "active" && activation(state).as_ref() == Some(id));
    let gateway = json!({"version":crate::BUILD_LABEL,"phase":phase,"activation":activation,"confirmation":confirmation,"pending":pending,
        "interface_waiting": waiting && phase=="preparing", "failure_blocked":fail_closed,
        "configured":file_state(Path::new("/etc/passgo/client.toml")),"credentials":file_state(Path::new("/etc/passgo/environment"))});
    json!({"core":core,"gateway":gateway})
}
pub(super) async fn print(endpoint: &str, state: &Path, summary: bool) -> Result<()> {
    println!("{}", collect(endpoint, state, summary).await);
    Ok(())
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn pending_is_not_cleared_by_expiry_or_read_failure() {
        for (marker, left, expected) in [
            (Some(false), Some(9), ("pending", Some(9))),
            (Some(false), Some(0), ("expired", Some(0))),
            (Some(false), None, ("pending_unknown", None)),
            (None, None, ("unknown", None)),
            (Some(true), None, ("confirmed", Some(0))),
        ] {
            assert_eq!(
                confirmation("active", marker, || left.ok_or_else(|| "unreadable".into())),
                expected
            );
        }
        assert_eq!(
            confirmation("unknown", Some(false), || unreachable!()),
            ("unknown", None)
        );
    }
    #[test]
    fn deadline_uses_monotonic_time_and_never_accepts_another_boot() {
        assert_eq!(
            remaining("boot 1090", "boot\n", "1000.77 200.00").unwrap(),
            90
        );
        assert_eq!(remaining("boot 1090", "boot", "1091.00 0.0").unwrap(), 0);
        for (deadline, boot, uptime) in [
            ("other 1090", "boot", "1000.0"),
            ("boot 1091", "boot", "1000.0"),
            ("boot 1090 extra", "boot", "1000.0"),
            ("boot 1090", "boot", "invalid"),
        ] {
            assert!(remaining(deadline, boot, uptime).is_err());
        }
    }
}
