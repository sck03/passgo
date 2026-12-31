//! An explicit process observation; never substitutes for the controlled byte pool.
/// Cumulative kernel and user CPU time of all threads, for explicit diagnostics.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn process_cpu_micros() -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [started, ended, kernel, user] = &mut times;
    // Each FILETIME is writable and the pseudo-handle requires no cleanup.
    if unsafe { GetProcessTimes(GetCurrentProcess(), started, ended, kernel, user) } == 0 {
        return None;
    }
    let ticks = |t: &FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some((ticks(kernel) + ticks(user)) / 10)
}
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn process_cpu_micros() -> Option<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, time.as_mut_ptr()) } != 0 {
        return None;
    }
    // A successful clock_gettime has initialized both fields.
    let time = unsafe { time.assume_init() };
    Some(time.tv_sec as u64 * 1_000_000 + time.tv_nsec as u64 / 1000)
}
#[cfg(not(any(unix, windows)))]
pub fn process_cpu_micros() -> Option<u64> {
    None
}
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
        let first = super::process_cpu_micros().expect("CPU time");
        assert!(super::process_cpu_micros().is_some_and(|later| later >= first));
    }
}
