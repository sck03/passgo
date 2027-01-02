//! Retire only known PassGo systemd jobs. Expiry now belongs to the running core.
use super::{files, manager::Manager};
use crate::Result;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

const TIMER: &str = "passgo-log-prune.timer";
const SERVICE: &str = "passgo-log-prune.service";
const SCRIPT_HASHES: &[&str] = &[
    "cced25b629cde211518f22773e318e7d9a8479ddaabd1ddf44f0212cdfcd9dee",
    "b0412a36af70698e616527af659cc579b1a548dc29c9d12aabf8a8637142d0bd",
];
const SERVICE_HASHES: &[&str] =
    &["2b8d2a61cefc87da61fc44ca88669bbedb72aaf62a498f468f8fad0e01438a15"];
const TIMER_HASHES: &[&str] = &[
    "b3a4858f9bc0bbffcb5647f1219c9f5285824eaa7e73accc0227d7d6e7545b4a",
    "7360d3f861b20c2b88e04fce7504694237268409a10cf4bfab95b5ed0c165b00",
];

fn assets(manager: &Manager) -> [(PathBuf, &'static [&'static str]); 3] {
    [
        (manager.base.join("log-prune"), SCRIPT_HASHES),
        (manager.unit.with_file_name(SERVICE), SERVICE_HASHES),
        (manager.unit.with_file_name(TIMER), TIMER_HASHES),
    ]
}

pub(super) fn validate(manager: &Manager) -> Result<()> {
    for (path, known) in assets(manager) {
        if path.is_symlink()
            || (path.try_exists()?
                && !known
                    .contains(&hex::encode(Sha256::digest(files::read(&path, 8192)?)).as_str()))
        {
            return Err("existing log maintenance is not owned by PassGo".into());
        }
    }
    for name in [TIMER, SERVICE] {
        let overrides = manager.unit.with_file_name(format!("{name}.d"));
        if overrides.is_symlink() || overrides.try_exists()? {
            return Err("log maintenance has deployment overrides".into());
        }
    }
    Ok(())
}

pub(super) fn remove(manager: &Manager) -> Result<()> {
    validate(manager)?;
    if manager.unit.with_file_name(TIMER).try_exists()? {
        manager.platform.checked(
            Command::new("systemctl").args(["disable", "--now", TIMER]),
            30,
        )?;
        // Never remove files changed by a concurrent deployment.
        validate(manager)?;
    }
    let mut changed = false;
    for (path, _) in assets(manager) {
        if path.try_exists()? {
            fs::remove_file(path)?;
            changed = true;
        }
    }
    if changed {
        manager
            .platform
            .checked(Command::new("systemctl").arg("daemon-reload"), 30)?;
    }
    Ok(())
}
