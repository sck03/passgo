//! Per-user system proxy ownership. No routing, proxy runtime or credentials.
#[cfg(any(windows, test))]
use serde::{Deserialize, Serialize};
use std::io;
#[cfg(windows)]
mod windows;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(any(windows, test))]
struct Settings {
    flags: u32,
    server: String,
    bypass: String,
    pac: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(any(windows, test))]
struct Lease {
    original: Settings,
    installed: Settings,
}
#[cfg(any(windows, test))]
impl Lease {
    fn validate(&self) -> io::Result<()> {
        for settings in [&self.original, &self.installed] {
            if settings.flags & !15 != 0
                || [&settings.server, &settings.bypass, &settings.pac]
                    .iter()
                    .any(|s| s.len() > 65536 || s.contains('\0'))
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }
    fn restore(&self, current: &Settings) -> Option<&Settings> {
        (current == &self.installed).then_some(&self.original)
    }
}

/// Private child mode: stdin EOF on daemon death restores only owned settings.
pub fn run_owner(port: u16) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::run(port)
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Read-only ownership hint; a nonempty or unreadable journal is unconfirmed.
pub fn recovery_pending() -> bool {
    #[cfg(windows)]
    {
        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return true;
        };
        let path = std::path::PathBuf::from(base).join("PassGo/system-proxy.json");
        match std::fs::symlink_metadata(path) {
            Ok(metadata) => !metadata.is_file() || metadata.len() != 0,
            Err(error) => error.kind() != io::ErrorKind::NotFound,
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rollback_preserves_external_changes_and_restores_pac_and_detection_flags() {
        let original = Settings {
            flags: 13,
            server: "previous".into(),
            bypass: "local".into(),
            pac: "https://config.invalid/proxy.pac".into(),
        };
        let installed = Settings {
            flags: 3,
            server: "http=127.0.0.1:1080;https=127.0.0.1:1080".into(),
            bypass: String::new(),
            pac: String::new(),
        };
        let lease = Lease {
            original: original.clone(),
            installed: installed.clone(),
        };
        assert!(lease.validate().is_ok());
        assert_eq!(lease.restore(&installed), Some(&original));
        let mut changed = installed.clone();
        changed.flags = 1;
        assert!(lease.restore(&changed).is_none());
        changed = installed;
        changed.pac = "https://other.invalid/pac".into();
        assert!(lease.restore(&changed).is_none());
    }
}
