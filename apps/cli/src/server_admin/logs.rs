//! Product-owned maintenance follows the forwarding service lifecycle.
use super::{files, manager::Manager};
use crate::Result;
use sha2::{Digest, Sha256};
use std::{fs, process::Command};
const SCRIPT: &[u8] = include_bytes!("../../../../scripts/vps/log-prune.sh");
const SERVICE: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo expired log removal\n[Service]\nType=oneshot\nUser=passgo-server\nGroup=passgo-server\nExecStart=/opt/passgo-vps/log-prune\nUMask=0077\nTimeoutStartSec=30\nNoNewPrivileges=true\nProtectSystem=strict\nProtectHome=true\nPrivateTmp=true\nReadWritePaths=/var/lib/passgo-server\n";
const TIMER: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo minute log maintenance\nBindsTo=passgo-server.service\nAfter=passgo-server.service\nPartOf=passgo-server.service\nRefuseManualStart=yes\n[Timer]\nOnActiveSec=60\nOnUnitActiveSec=60\nAccuracySec=1\n[Install]\nWantedBy=passgo-server.service\n";
// Exact pre-lifecycle assets only; modified deployment settings stay unowned.
const LEGACY_SHA256: [&str; 3] = [
    "cced25b629cde211518f22773e318e7d9a8479ddaabd1ddf44f0212cdfcd9dee",
    "2b8d2a61cefc87da61fc44ca88669bbedb72aaf62a498f468f8fad0e01438a15",
    "b3a4858f9bc0bbffcb5647f1219c9f5285824eaa7e73accc0227d7d6e7545b4a",
];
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
    for (index, (path, body)) in paths(manager).into_iter().enumerate() {
        if path.try_exists()? {
            let existing = files::read(&path, 8192)?;
            if existing != body && hex::encode(Sha256::digest(&existing)) != LEGACY_SHA256[index] {
                return Err("existing log maintenance is not owned by PassGo".into());
            }
        }
    }
    Ok(())
}
pub(super) fn install(manager: &Manager) -> Result<()> {
    validate(manager)?;
    // Remove the old timers.target link and stop only future timer firings.
    // An already running oneshot owns its atomic cleanup through completion.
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
    for (index, (path, body)) in paths(manager).into_iter().enumerate() {
        files::atomic(&path, body, if index == 0 { 0o755 } else { 0o644 })?;
    }
    manager
        .platform
        .checked(Command::new("systemctl").arg("daemon-reload"), 30)?;
    manager.platform.checked(
        Command::new("systemctl").args(["enable", "passgo-log-prune.timer"]),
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
