//! Bounded host observations for an automatic deployment budget; never wire policy.
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::io::Read;

pub fn budget(server: bool) -> usize {
    let fallback = if server { 64 } else { 32 } * 1024 * 1024;
    available().map_or(fallback, |bytes| {
        (bytes / if server { 8 } else { 16 })
            .max(4 * 1024 * 1024)
            .min((usize::MAX / 16) as u64) as usize
    })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn available() -> Option<u64> {
    let mut text = String::new();
    std::fs::File::open("/proc/meminfo")
        .ok()?
        .take(16 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    let available = text.lines().find_map(|line| {
        let value = line
            .strip_prefix("MemAvailable:")?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        value.checked_mul(1024)
    })?;
    let limit = number("/sys/fs/cgroup/memory.max");
    let used = number("/sys/fs/cgroup/memory.current");
    Some(match (limit, used) {
        (Some(limit), Some(used)) => available.min(limit.saturating_sub(used)),
        _ => available,
    })
}
#[cfg(any(target_os = "linux", target_os = "android"))]
fn number(path: &str) -> Option<u64> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(64)
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok()
}
#[cfg(windows)]
#[allow(unsafe_code)]
fn available() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullAvailPhys)
}
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
fn available() -> Option<u64> {
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"os_proc_available_memory".as_ptr()) };
    if address.is_null() {
        return None;
    }
    // libSystem declares size_t os_proc_available_memory(void). Resolve it
    // optionally so older supported hosts retain the documented fallback.
    let query: unsafe extern "C" fn() -> usize = unsafe { std::mem::transmute(address) };
    Some(unsafe { query() } as u64)
}
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
fn available() -> Option<u64> {
    None
}
