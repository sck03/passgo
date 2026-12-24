//! Persist monotonic boot-relative age; UTC is only the cross-boot fallback.
#[cfg(target_os = "linux")]
use std::io::Read;
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
#[derive(Clone)]
pub(super) struct Clock {
    boot: Arc<str>,
    base: u64,
    started: Instant,
}
#[derive(Clone)]
pub(super) struct Stamp {
    pub utc: Option<u64>,
    pub boot: Arc<str>,
    pub uptime_ms: u64,
}
impl Clock {
    pub(super) fn new() -> Self {
        #[cfg(target_os = "linux")]
        let boot = read("/proc/sys/kernel/random/boot_id")
            .filter(|s| s.trim().len() == 36)
            .map(|s| s.trim().to_owned());
        #[cfg(not(target_os = "linux"))]
        let boot: Option<String> = None;
        #[cfg(target_os = "linux")]
        let uptime = read("/proc/uptime")
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0 && *n < 1e12)
            .map(|n| (n * 1000.0) as u64);
        #[cfg(not(target_os = "linux"))]
        let uptime: Option<u64> = None;
        let (boot, base) = match (boot, uptime) {
            (Some(boot), Some(base)) => (boot, base),
            _ => (format!("process-{:032x}", rand::random::<u128>()), 0),
        };
        Self {
            boot: boot.into(),
            base,
            started: Instant::now(),
        }
    }
    pub(super) fn now(&self) -> Stamp {
        Stamp {
            utc: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs()),
            boot: self.boot.clone(),
            uptime_ms: self
                .base
                .saturating_add(self.started.elapsed().as_millis() as u64),
        }
    }
}
#[cfg(target_os = "linux")]
fn read(path: &str) -> Option<String> {
    let mut s = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(128)
        .read_to_string(&mut s)
        .ok()?;
    Some(s)
}
