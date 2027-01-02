//! Product-owned runtime logs, bounded by time, bytes, segments and response size.
mod clock;
mod disk;
mod lifecycle;
mod writer;
use clock::{Clock, Stamp};
pub(crate) use lifecycle::Lifecycle;
pub(crate) use lifecycle::detail as lifecycle_detail;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
pub(crate) use writer::Writer;
pub(super) const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
pub(super) const SEGMENT_BYTES: usize = 256 * 1024;
pub(super) const MAX_MESSAGE: usize = 1024;

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Role {
    Client,
    Server,
}
impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
        }
    }
    fn capacity(self) -> usize {
        match self {
            Self::Client => 4 * 1024 * 1024,
            Self::Server => 32 * 1024 * 1024,
        }
    }
}
#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Action {
    Read,
    Prune,
}
#[derive(Default, Clone, Copy, clap::ValueEnum, PartialEq, Eq)]
enum Level {
    #[default]
    All,
    Issues,
    Warning,
    Error,
    Info,
}
impl Level {
    fn accepts(self, value: &str) -> bool {
        match self {
            Self::All => true,
            Self::Issues => value != "info",
            Self::Warning => value == "warning",
            Self::Error => value == "error",
            Self::Info => value == "info",
        }
    }
}
#[derive(Default, clap::Args)]
pub(crate) struct Filter {
    /// Filter before applying the response size and row limits.
    #[arg(long, value_enum, default_value = "all")]
    level: Level,
    /// Restrict to a live process on this boot. Check start_confirmed in the reply.
    #[arg(long)]
    pid: Option<u32>,
    /// Opaque cursor from the previous log page.
    #[arg(long)]
    before: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    utc: Option<u64>,
    boot: String,
    uptime_ms: u64,
    level: String,
    message: String,
    pid: u32,
}
impl Record {
    fn new(stamp: Stamp, level: &str, message: String) -> Self {
        Self {
            utc: stamp.utc,
            boot: stamp.boot.to_string(),
            uptime_ms: stamp.uptime_ms,
            level: level.into(),
            message,
            pid: std::process::id(),
        }
    }
    fn age(&self, now: &Stamp) -> Option<u64> {
        if self.boot == now.boot.as_ref() {
            now.uptime_ms.checked_sub(self.uptime_ms)
        } else {
            now.utc?
                .checked_sub(self.utc?)
                .map(|secs| secs.saturating_mul(1000))
        }
    }
    fn valid(&self) -> bool {
        self.message.len() <= MAX_MESSAGE
            && !self.message.chars().any(char::is_control)
            && self.boot.len() <= 48
            && matches!(self.level.as_str(), "info" | "warning" | "error")
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct CleanupError {
    utc: Option<u64>,
    kind: CleanupKind,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CleanupKind {
    Permission,
    InvalidStore,
    Busy,
    NoSpace,
    Io,
}
impl From<std::io::ErrorKind> for CleanupKind {
    fn from(kind: std::io::ErrorKind) -> Self {
        use std::io::ErrorKind;
        match kind {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => Self::Permission,
            ErrorKind::InvalidData | ErrorKind::UnexpectedEof => Self::InvalidStore,
            ErrorKind::WouldBlock | ErrorKind::ResourceBusy => Self::Busy,
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Self::NoSpace,
            _ => Self::Io,
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Status {
    pub expired: u64,
    pub evicted: u64,
    pub invalid: u64,
    pub dropped: u64,
    pub write_failed: u64,
    pub last_cleanup: Option<u64>,
    #[serde(default)]
    pub cleanup_failed: u64,
    last_cleanup_error: Option<CleanupError>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    ranges: String,
}
pub(crate) fn directory(role: Role, directory: Option<PathBuf>) -> PathBuf {
    let base = directory
        .or_else(|| std::env::var_os("PASSGO_LOG_DIRECTORY").map(PathBuf::from))
        .unwrap_or_else(|| {
            #[cfg(target_os = "linux")]
            {
                if std::path::Path::new("/etc/openwrt_release").exists() {
                    "/var/run/passgo-logs".into()
                } else if matches!(role, Role::Server) {
                    "/var/lib/passgo-server/logs".into()
                } else {
                    std::env::var_os("XDG_STATE_HOME")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .or_else(|| {
                            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state"))
                        })
                        .unwrap_or_else(std::env::temp_dir)
                        .join("passgo/logs")
                }
            }
            #[cfg(target_os = "macos")]
            {
                std::env::var_os("HOME")
                    .map(|p| PathBuf::from(p).join("Library/Application Support/PassGo/logs"))
                    .unwrap_or_else(|| std::env::temp_dir().join("PassGo/logs"))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                std::env::var_os("LOCALAPPDATA")
                    .map(|p| PathBuf::from(p).join("PassGo/logs"))
                    .unwrap_or_else(|| std::env::temp_dir().join("PassGo/logs"))
            }
        });
    if base.is_absolute() {
        base.join(role.name())
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(base)
            .join(role.name())
    }
}
#[cfg(target_os = "linux")]
pub(crate) fn server_read(
    base: PathBuf,
    issues: bool,
    pid: Option<u32>,
) -> std::io::Result<serde_json::Value> {
    disk::Store::new(directory(Role::Server, Some(base)), Role::Server).query(
        &Clock::new().now(),
        &Filter {
            level: if issues { Level::Issues } else { Level::All },
            pid,
            before: None,
        },
    )
}
#[cfg(target_os = "linux")]
pub(crate) fn server_prune(base: PathBuf) -> std::io::Result<()> {
    disk::Store::new(directory(Role::Server, Some(base)), Role::Server)
        .prune(&Clock::new().now(), None)
}
pub(crate) fn run(
    role: Role,
    base: Option<PathBuf>,
    action: Action,
    filter: Filter,
) -> crate::Result<()> {
    let mut store = disk::Store::new(directory(role, base), role);
    let now = Clock::new().now();
    match action {
        Action::Read => println!("{}", store.query(&now, &filter)?),
        Action::Prune => {
            if filter.level != Level::All || filter.pid.is_some() || filter.before.is_some() {
                return Err("log filters only apply to read".into());
            }
            store.prune(&now, None)?;
            println!("{{\"ok\":true}}");
        }
    }
    Ok(())
}
