//! Product-owned maintenance continues after the forwarding service stops.
use super::{files, manager::Manager};
use crate::Result;
use std::{fs, process::Command};
const SCRIPT: &[u8] = include_bytes!("../../../../scripts/vps/log-prune.sh");
const SERVICE: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo expired log removal\n[Service]\nType=oneshot\nUser=passgo-server\nGroup=passgo-server\nExecStart=/opt/passgo-vps/log-prune\nUMask=0077\nTimeoutStartSec=30\nNoNewPrivileges=true\nProtectSystem=strict\nProtectHome=true\nPrivateTmp=true\nReadWritePaths=/var/lib/passgo-server\n";
const TIMER: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo minute log maintenance\n[Timer]\nOnBootSec=60\nOnUnitActiveSec=60\nAccuracySec=1\n[Install]\nWantedBy=timers.target\n";
fn paths(manager: &Manager) -> [(std::path::PathBuf, &[u8]); 3] {
    [
        (manager.base.join("log-prune"), SCRIPT),
        (
            manager.unit.with_file_name("passgo-log-prune.service"),
            SERVICE.as_bytes(),
        ),
        (
            manager.unit.with_file_name("passgo-log-prune.timer"),
            TIMER.as_bytes(),
        ),
    ]
}
pub(super) fn validate(manager: &Manager) -> Result<()> {
    for (path, body) in paths(manager) {
        if path.try_exists()? && files::read(&path, 8192)? != body {
            return Err("existing log maintenance is not owned by PassGo".into());
        }
    }
    Ok(())
}
pub(super) fn install(manager: &Manager) -> Result<()> {
    validate(manager)?;
    for (index, (path, body)) in paths(manager).into_iter().enumerate() {
        files::atomic(&path, body, if index == 0 { 0o755 } else { 0o644 })?;
    }
    manager
        .platform
        .checked(Command::new("systemctl").arg("daemon-reload"), 30)?;
    manager.platform.checked(
        Command::new("systemctl").args(["enable", "--now", "passgo-log-prune.timer"]),
        30,
    )
}
pub(super) fn remove(manager: &Manager) -> Result<()> {
    validate(manager)?;
    if manager
        .unit
        .with_file_name("passgo-log-prune.timer")
        .try_exists()?
    {
        manager.platform.checked(
            Command::new("systemctl").args(["disable", "--now", "passgo-log-prune.timer"]),
            30,
        )?;
    }
    for (path, _) in paths(manager) {
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
