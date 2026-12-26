//! An explicit process observation; never substitutes for the controlled byte pool.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn resident_bytes() -> Option<u64> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut info: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as u32;
    info.cb = size;
    (unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut info, size) } != 0)
        .then_some(info.WorkingSetSize as u64)
}
#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
pub fn resident_bytes() -> Option<u64> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open("/proc/self/statm")
        .ok()?
        .take(256)
        .read_to_string(&mut text)
        .ok()?;
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size <= 0 {
        return None;
    }
    pages.checked_mul(size as u64)
}
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub fn resident_bytes() -> Option<u64> {
    let mut info: libc::mach_task_basic_info = unsafe { std::mem::zeroed() };
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    let status = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            (&mut info as *mut libc::mach_task_basic_info).cast(),
            &mut count,
        )
    };
    (status == libc::KERN_SUCCESS).then_some(info.resident_size)
}
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
pub fn resident_bytes() -> Option<u64> {
    None
}

#[cfg(all(test, any(windows, target_os = "linux", target_vendor = "apple")))]
mod tests {
    #[test]
    fn explicit_resident_observation_reads_the_current_process() {
        assert!(super::resident_bytes().is_some_and(|n| n > 0));
    }
}
