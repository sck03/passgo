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
pub(super) async fn print(endpoint: &str, state: &Path) -> Result<()> {
    let core = tokio::time::timeout(
        Duration::from_secs(3),
        ipc::request(
            endpoint,
            Request {
                version: VERSION,
                command: Command::Snapshot,
            },
        ),
    )
    .await;
    let core = core
        .ok()
        .and_then(std::result::Result::ok)
        .filter(|r| r.error.is_none())
        .and_then(|r| r.snapshot);
    let phase = super::read(&state.join("phase"), 32).unwrap_or_else(|_| "stopped".into());
    let phase = match phase.trim() {
        "active" => "active",
        "blocked" => "blocked",
        "starting" => "starting",
        _ => "stopped",
    };
    let pending = if phase == "active" && !state.join("confirmed").exists() {
        let read = || -> Result<u64> {
            remaining(
                &super::read(&state.join("deadline"), 128)?,
                &super::read(Path::new("/proc/sys/kernel/random/boot_id"), 128)?,
                &super::read(Path::new("/proc/uptime"), 128)?,
            )
        };
        read().unwrap_or(0)
    } else {
        0
    };
    println!(
        "{}",
        json!({"core":core,"gateway":{"phase":phase,"pending":pending,"configured":Path::new("/etc/passgo/client.toml").is_file(),"credentials":Path::new("/etc/passgo/environment").is_file()}})
    );
    Ok(())
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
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
